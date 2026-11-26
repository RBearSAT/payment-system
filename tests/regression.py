"""End-to-end regression test for the whole payment system.

    python tests/regression.py            # build, run, clean up
    python tests/regression.py --keep     # keep the logs, keys and outbox files afterwards
    python tests/regression.py --no-build # use the debug binaries already built

It starts a throwaway stack: its own Postgres (a Docker container), the Broker, the
Payment, Transfer, Account, Settlement and Money apps, and fresh keys. Nothing touches
Compose or the Kubernetes cluster. It then exercises the routing directory (with made-up
banks), every account kind, every rail, the instruction and account lifecycles, the
Settlement API and files, the web pages, and checks that full account numbers never appear
outside the transaction files.

Needs Python 3.9+ (standard library only), Docker and cargo. Exits 0 when every check
passes. Ports: Postgres on $REGRESSION_DB_PORT (55433), the services on 18181 and 13100-13105.
"""

import argparse
import base64
import csv
import datetime
import http.client
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import xml.etree.ElementTree as ET

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = os.path.join(REPO, "target", "debug")
EXE = ".exe" if os.name == "nt" else ""
WORK = ""  # a temporary directory, set in main()
DB_PORT = int(os.environ.get("REGRESSION_DB_PORT", "55433"))
DB_CONTAINER = f"paysys-regression-{os.getpid()}"
DB_URL = f"postgres://payments:regress@localhost:{DB_PORT}/payments"
# Card expiry dates are relative to today (the Broker checks against the UTC date).
TODAY = datetime.datetime.now(datetime.timezone.utc).date()
FAR = TODAY.year + 4
LAST_MONTH = (TODAY.year, TODAY.month - 1) if TODAY.month > 1 else (TODAY.year - 1, 12)
P = dict(broker=18181, money=13100, payments=13101, transfers=13102, accounts=13103,
         settlement=13104, wrongkey=13105)

results = []          # (section, name, ok, detail)
section = "setup"
bodies = []           # every response body, scanned for plain numbers at the end
procs = []


def check(name, ok, detail=""):
    results.append((section, name, bool(ok), detail))
    mark = "PASS" if ok else "FAIL"
    print(f"  [{mark}] {name}" + (f"  -- {detail}" if (detail and not ok) else ""), flush=True)
    return ok


def start(name):
    global section
    section = name
    print(f"\n== {name}", flush=True)


# ---------------------------------------------------------------- HTTP helpers

def req(port, method, path, body=None, headers=None, form=None, raw=None):
    h = dict(headers or {})
    data = None
    if form is not None:
        data = urllib.parse.urlencode(form, encoding="utf-8").encode()
        h["content-type"] = "application/x-www-form-urlencoded"
    elif raw is not None:
        data = raw
        h.setdefault("content-type", "application/json")
    elif body is not None:
        data = json.dumps(body).encode()
        h["content-type"] = "application/json"
    c = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
    c.request(method, path, body=data, headers=h)
    r = c.getresponse()
    text = r.read().decode("utf-8", "replace")
    bodies.append(re.sub(r'placeholder="[^"]*"', "", text))
    loc = r.getheader("location") or ""
    c.close()
    try:
        js = json.loads(text)
    except ValueError:
        js = None
    return r.status, js, text, loc


TOKEN = None


def broker(method, path, body=None, raw=None, auth=False, token=None):
    h = {}
    if auth or token:
        h["authorization"] = f"Bearer {token or TOKEN}"
    return req(P["broker"], method, path, body=body, raw=raw, headers=h)


def open_acct(name, details, currency=None):
    b = {"name": name, "details": details}
    if currency:
        b["currency"] = currency
    return broker("POST", "/accounts", b)


def instr(kind, amount, cur, d, c, ref="regression"):
    return broker("POST", "/instructions", {"kind": kind, "amount_minor": amount, "currency": cur,
                                             "debtor_account": d, "creditor_account": c,
                                             "reference": ref})


def set_status(iid, status):
    return broker("PATCH", f"/instructions/{iid}", {"status": status})


def acct_status(aid, status):
    return broker("PATCH", f"/accounts/{aid}", {"status": status})


def psql(sql):
    out = subprocess.run(["docker", "exec", DB_CONTAINER, "psql", "-U", "payments", "payments",
                          "-tAc", sql], capture_output=True, text=True, encoding="utf-8")
    if out.returncode != 0:
        raise RuntimeError(out.stderr)
    return out.stdout.strip()


def write_file(rail, port=None):
    s, _, _, loc = req(port or P["settlement"], "POST", "/files", form={"rail": rail})
    q = urllib.parse.parse_qs(urllib.parse.urlparse(loc).query)
    return s, {k: v[0] for k, v in q.items()}


def outbox_file(root, rail, batch_id):
    d = os.path.join(root, rail)
    for f in os.listdir(d):
        if f.startswith(f"{rail}-{batch_id:06d}-"):
            return os.path.join(d, f), open(os.path.join(d, f), encoding="utf-8").read()
    return None, None


# ---------------------------------------------------------------- stack

def keygen():
    out = subprocess.run([os.path.join(BIN, "settlement-app" + EXE), "keygen"], capture_output=True,
                         text=True).stdout
    kv = {}
    for line in out.splitlines():
        if "=" in line and not line.startswith("#"):
            k, v = line.strip().split("=", 1)
            kv[k] = v
    return kv


def launch(name, exe, env):
    e = dict(os.environ)
    e.update(env)
    e["RUST_LOG"] = "info"
    log = open(os.path.join(WORK, f"{name}.log"), "w", encoding="utf-8")
    p = subprocess.Popen([os.path.join(BIN, exe + EXE)], env=e, stdout=log, stderr=subprocess.STDOUT)
    procs.append((name, p, log))


def wait_up(port):
    for _ in range(90):
        try:
            if req(port, "GET", "/health")[0] == 200:
                return True
        except OSError:
            pass
        time.sleep(1)
    return False


def boot():
    global TOKEN
    keys, other = keygen(), keygen()
    TOKEN = keys["SETTLEMENT_TOKEN"]
    outbox = os.path.join(WORK, "outbox")
    os.makedirs(outbox, exist_ok=True)
    os.makedirs(os.path.join(WORK, "outbox-wrong"), exist_ok=True)
    launch("broker", "broker", dict(DATABASE_URL=DB_URL, PORT=str(P["broker"]),
                                    SEAL_PUBLIC_KEY=keys["SEAL_PUBLIC_KEY"],
                                    FINGERPRINT_KEY=keys["FINGERPRINT_KEY"], SETTLEMENT_TOKEN=TOKEN))
    check("Broker starts and applies migrations", wait_up(P["broker"]))
    burl = f"http://127.0.0.1:{P['broker']}"
    launch("settlement", "settlement-app", dict(BROKER_URL=burl, PORT=str(P["settlement"]),
                                                SEAL_PRIVATE_KEY=keys["SEAL_PRIVATE_KEY"],
                                                SETTLEMENT_TOKEN=TOKEN, OUTBOX_DIR=outbox))
    launch("wrongkey", "settlement-app", dict(BROKER_URL=burl, PORT=str(P["wrongkey"]),
                                              SEAL_PRIVATE_KEY=other["SEAL_PRIVATE_KEY"],
                                              SETTLEMENT_TOKEN=TOKEN,
                                              OUTBOX_DIR=os.path.join(WORK, "outbox-wrong")))
    for app in ("accounts", "payments", "transfers"):
        exe = {"accounts": "account-app", "payments": "payment-app", "transfers": "transfer-app"}[app]
        launch(app, exe, dict(BROKER_URL=burl, PORT=str(P[app])))
    launch("money", "money-app", dict(
        BROKER_URL=burl, PORT=str(P["money"]),
        PAYMENTS_INTERNAL_URL=f"http://127.0.0.1:{P['payments']}",
        TRANSFERS_INTERNAL_URL=f"http://127.0.0.1:{P['transfers']}",
        ACCOUNTS_INTERNAL_URL=f"http://127.0.0.1:{P['accounts']}",
        SETTLEMENT_INTERNAL_URL=f"http://127.0.0.1:{P['settlement']}"))
    for app in ("settlement", "wrongkey", "accounts", "payments", "transfers", "money"):
        check(f"{app} app starts", wait_up(P[app]))
    return outbox, keys


# ---------------------------------------------------------------- the tests

PLAIN = set()   # every full number we open; must never come back outside the files


def ok_open(label, name, details, currency=None, expect_mask=None):
    s, js, text, _ = open_acct(name, details, currency)
    good = s == 201 and js and re.fullmatch(r"ACC-\d{8}", js.get("account_ref", ""))
    if good and expect_mask is not None:
        good = js["details"]["number_masked"] == expect_mask
    check(f"open {label}", good, f"{s} {text[:160]}")
    return js if s == 201 else None


def refused(label, name, details, currency=None, status=400, contains=None, secret=None):
    s, js, text, _ = open_acct(name, details, currency)
    good = s == status
    if contains:
        good = good and contains.lower() in text.lower()
    if secret:
        good = good and secret not in text
    check(f"refuse {label} ({status})", good, f"{s} {text[:160]}")


def mask(n):
    n = n.replace(" ", "").upper()
    return "X" * len(n) if len(n) <= 4 else "X" * (len(n) - 4) + n[-4:]


# ---------------------------------------------------------------- routing directory

def with_check(eight):
    """A routing number: 8 digits plus the ABA check digit."""
    total = sum(int(d) * w for d, w in zip(eight, [3, 7, 1, 3, 7, 1, 3, 7]))
    return eight + str(-total % 10)


def fedach_line(rt, name, rtype="1", new="000000000", city="NEW YORK", state="NY"):
    """One record in the FedACH directory's fixed-width layout (155 characters)."""
    return (f"{rt:9}O011000015{rtype}112524{new:9}{name:36.36}{'1 MAIN STREET':36}"
            f"{city:20.20}{state:2}100010000212555019911     ")


# Made-up banks: test data, not the real directory. The routing numbers are the ones the
# rest of the suite opens accounts with.
REPLACED_RT = with_check("07100001")
UNLISTED_RT = with_check("07100002")
DIRECTORY = [("021000021", "REGRESSION FIRST BANK", "1", "000000000"),
             ("011000015", "REGRESSION RESERVE BANK", "0", "000000000"),
             ("026009593", "REGRESSION SECOND BANK", "1", "000000000"),
             ("111000025", "REGRESSION THIRD BANK", "1", "000000000"),
             (REPLACED_RT, "REGRESSION MERGED BANK", "2", "021000021")]


def directory_file(rows=DIRECTORY):
    return ("\r\n".join(fedach_line(rt, n, t, new) for rt, n, t, new in rows) + "\r\n").encode()


def put_directory(data):
    return broker("PUT", "/routing-directory", raw=data)


def multipart(field, filename, data):
    boundary = "----regression" + str(os.getpid())
    head = (f"--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; "
            f"filename=\"{filename}\"\r\nContent-Type: text/plain\r\n\r\n")
    body = head.encode() + data + f"\r\n--{boundary}--\r\n".encode()
    return body, {"content-type": f"multipart/form-data; boundary={boundary}"}


def routing_tests():
    start("Routing directory: before it's loaded")
    s, js, _, _ = broker("GET", "/routing-directory")
    check("starts empty", s == 200 and js["entries"] == 0 and js["loaded_at"] is None, str(js))
    s, js, _, _ = broker("GET", "/routing-directory/021000021")
    check("lookup while empty (404)", s == 404)
    early = ok_open("US account while the directory is empty (checksum only)", "Early Bird",
                    {"kind": "us_bank", "routing_number": "026009593", "account_number": "246813579",
                     "account_type": "checking"})
    PLAIN.add("246813579")
    check("no bank name without a directory", early and early["details"]["bank_name"] is None)
    unlisted = ok_open("US account with an unlisted routing number while empty", "Unlisted Una",
                       {"kind": "us_bank", "routing_number": UNLISTED_RT, "account_number": "135792468",
                        "account_type": "savings"})
    PLAIN.add("135792468")
    s, _, page, _ = req(P["accounts"], "GET", "/?new=us_bank")
    # (Literal template text: askama only escapes values, so the apostrophe is as typed.)
    check("US form says the directory isn't loaded", s == 200 and "isn't loaded" in page)

    start("Routing directory: loading")
    s, _, text, _ = put_directory(b"routing,name\n021000021,Some Bank\n")
    check("refuse a CSV file (400, line 1)", s == 400 and "line 1" in text, text[:160])
    s, _, text, _ = put_directory(b'{"fedACHParticipants": []}')
    check("refuse the JSON format (400)", s == 400 and "JSON" in text, text[:160])
    bad = directory_file(DIRECTORY[:2] + [("021000022", "BAD CHECK DIGIT", "1", "000000000")])
    s, _, text, _ = put_directory(bad)
    check("refuse a file with a bad check digit (400, names line 3)", s == 400 and "line 3" in text, text[:160])
    s, _, text, _ = put_directory(directory_file(DIRECTORY[:2] + DIRECTORY[:1]))
    check("refuse a file with a routing number twice (400)", s == 400 and "already on line 1" in text,
          text[:160])
    s, _, text, _ = put_directory(b"")
    check("refuse an empty file (400)", s == 400, text[:160])
    s, js, _, _ = broker("GET", "/routing-directory")
    check("a refused file changes nothing", js["entries"] == 0)

    s, js, text, _ = put_directory(directory_file())
    check("load the directory", s == 200 and js["entries"] == len(DIRECTORY), text[:160])
    check("loading fills in the bank of the account opened earlier", js and js["accounts_updated"] == 1,
          text[:160])
    s, js, _, _ = broker("GET", "/routing-directory")
    check("status counts the entries", js["entries"] == len(DIRECTORY) and js["loaded_at"]
          and js["latest_change"] == "2024-11-25", str(js))
    s, js, _, _ = broker("GET", f"/accounts/{early['id']}")
    check("the earlier account now shows its bank", js["details"]["bank_name"] == "REGRESSION SECOND BANK")
    s, js, _, _ = broker("GET", f"/accounts/{unlisted['id']}")
    check("an account whose routing number isn't listed keeps no bank (and stays open)",
          js["details"]["bank_name"] is None and js["status"] == "active")

    start("Routing directory: lookups and checks")
    s, js, _, _ = broker("GET", "/routing-directory/021000021")
    check("look up a routing number", s == 200 and js["bank_name"] == "REGRESSION FIRST BANK"
          and js["record_type"] == "active" and js["city"] == "NEW YORK" and js["state"] == "NY"
          and js["phone"] == "212-555-0199" and js["main_office"] is True, str(js))
    s, js, _, _ = broker("GET", f"/routing-directory/{REPLACED_RT}")
    check("a replaced one names its successor", s == 200 and js["record_type"] == "replaced"
          and js["new_routing_number"] == "021000021", str(js))
    s, _, _, _ = broker("GET", f"/routing-directory/{UNLISTED_RT}")
    check("unlisted routing number (404)", s == 404)
    s, _, _, _ = broker("GET", "/routing-directory/021000022")
    check("lookup with a bad check digit (400)", s == 400)
    s, _, _, _ = broker("GET", "/routing-directory/12345")
    check("lookup of 5 digits (400)", s == 400)
    refused("unlisted routing number once the directory is loaded", "X",
            {"kind": "us_bank", "routing_number": UNLISTED_RT, "account_number": "975318642",
             "account_type": "checking"}, contains="routing directory", secret="975318642")
    refused("replaced routing number, naming its successor", "X",
            {"kind": "us_bank", "routing_number": REPLACED_RT, "account_number": "975318642",
             "account_type": "checking"}, contains="replaced by 021000021", secret="975318642")
    fed = ok_open("US account at a Federal Reserve Bank entry (record type 0)", "Fed Customer",
                  {"kind": "us_bank", "routing_number": "011000015", "account_number": "864297531",
                   "account_type": "checking"})
    PLAIN.add("864297531")
    check("it shows that bank", fed and fed["details"]["bank_name"] == "REGRESSION RESERVE BANK")

    renamed = [(rt, "REGRESSION SECOND BANK NA" if rt == "026009593" else n, t, new)
               for rt, n, t, new in DIRECTORY]
    s, js, text, _ = put_directory(directory_file(renamed))
    check("reloading renames the bank on its accounts", s == 200 and js["accounts_updated"] == 1, text[:160])
    check("the account shows the new name",
          broker("GET", f"/accounts/{early['id']}")[1]["details"]["bank_name"] == "REGRESSION SECOND BANK NA")

    start("Routing directory: Accounts app")
    body, h = multipart("file", "FedACHdir.txt", b"not a directory\n")
    s, _, page, _ = req(P["accounts"], "POST", "/routing/directory", raw=body, headers=h)
    check("upload of a bad file is refused on the page", s == 400 and "the directory is unchanged" in page,
          f"{s} {page[:200]}")
    check("... and nothing changed",
          broker("GET", f"/accounts/{early['id']}")[1]["details"]["bank_name"] == "REGRESSION SECOND BANK NA")
    body, h = multipart("file", "FedACHdir.txt", directory_file())
    s, _, _, loc = req(P["accounts"], "POST", "/routing/directory", raw=body, headers=h)
    check("upload the directory through the page", s == 303 and f"loaded={len(DIRECTORY)}" in loc
          and "updated=1" in loc, f"{s} {loc}")
    s, _, page, _ = req(P["accounts"], "GET", loc or "/routing")
    check("routing page shows the load notice and the count",
          s == 200 and f"Loaded {len(DIRECTORY)} routing numbers" in page
          and f"<dd>{len(DIRECTORY)}</dd>" in page, page[:300])
    s, _, page, _ = req(P["accounts"], "GET", "/routing?number=021000021")
    check("look up on the page", s == 200 and "REGRESSION FIRST BANK" in page)
    s, _, page, _ = req(P["accounts"], "GET", f"/routing?number={REPLACED_RT}")
    check("page shows a replaced number's successor", s == 200 and "Replaced: payments go to" in page
          and "021000021" in page)
    s, _, page, _ = req(P["accounts"], "GET", f"/routing?number={UNLISTED_RT}")
    check("page says when a number isn't listed", s == 200 and "in the routing directory." in page, page[:200])
    s, _, page, _ = req(P["accounts"], "GET", "/routing?number=12ab")
    check("page explains a malformed number", s == 200 and "9 digits" in page)
    s, _, page, _ = req(P["accounts"], "GET", "/?new=us_bank")
    check("US form says the routing number must be listed", s == 200 and "must be in the Federal Reserve" in page)
    s, _, page, _ = req(P["accounts"], "GET", "/")
    check("account list shows the bank name (restored by the upload)",
          s == 200 and "REGRESSION SECOND BANK</span>" in page)
    s, _, _, loc = req(P["accounts"], "POST", "/accounts",
                       form={"kind": "us_bank", "name": "Web Routing", "currency": "USD",
                             "routing_number": "111000025", "account_number": "753186420",
                             "account_type": "savings"})
    PLAIN.add("753186420")
    _, _, page, _ = req(P["accounts"], "GET", loc or "/")
    check("opening via the form names the bank", s == 303 and "opened at REGRESSION THIRD BANK" in page,
          f"{s} {loc}")
    s, _, page, _ = req(P["accounts"], "POST", "/accounts",
                        form={"kind": "us_bank", "name": "Web Routing", "currency": "USD",
                              "routing_number": UNLISTED_RT, "account_number": "753186421",
                              "account_type": "savings"})
    check("form refuses an unlisted routing number, without echoing the account number",
          s == 400 and "routing directory" in page and "753186421" not in page, page[:200])


def accounts_tests():
    start("Accounts: opening every kind")
    A = {}
    us = [("Jane Doe", "021000021", "123456789", "checking"),
          ("Acme Supplies", "011000015", "5550001", "checking"),
          ("Sam Saver", "026009593", "00012345678901234", "savings"),
          ("Frozen Fred", "111000025", "4444333322", "checking")]
    for name, rt, num, typ in us:
        A[name] = ok_open(f"US {typ} ({len(num)}-digit)", name,
                          {"kind": "us_bank", "routing_number": rt, "account_number": num,
                           "account_type": typ}, expect_mask=mask(num))
        PLAIN.add(num)
    a = A["Jane Doe"]
    check("US: routing number shown in full, account type kept",
          a["details"]["routing_number"] == "021000021" and a["details"]["account_type"] == "checking")
    check("US: currency fixed to USD", a["currency"] == "USD")
    check("US: bank name from the routing directory", a["details"]["bank_name"] == "REGRESSION FIRST BANK")
    for name, sc, num in [("Oliver Smith", "12-34-56", "31415926"), ("Thames Lettings", "200000", "55779911"),
                          ("Close Me UK", "40 47 84", "70123456")]:
        A[name] = ok_open(f"UK ({sc!r})", name, {"kind": "uk_bank", "sort_code": sc, "account_number": num},
                          expect_mask=mask(num))
        PLAIN.add(num)
    check("UK: sort code stored without separators", A["Oliver Smith"]["details"]["sort_code"] == "123456")
    check("UK: currency fixed to GBP", A["Oliver Smith"]["currency"] == "GBP")
    ibans = [("Jürgen Müller", "DE89 3704 0044 0532 0130 00", "COBADEFFXXX", "DE"),
             ("Café Lumière", "FR1420041010050500013M02606", None, "FR"),
             ("Nederland BV", "nl91abna0417164300", "ABNANL2A", "NL"),
             ("España SL", "ES9121000418450200051332", None, "ES"),
             ("Italia SpA", "IT60X0542811101000000123456", None, "IT"),
             ("Belgique SA", "BE68539007547034", None, "BE")]
    for name, iban, bic, country in ibans:
        d = {"kind": "eu_bank", "iban": iban}
        if bic:
            d["bic"] = bic
        A[name] = ok_open(f"EU {country}" + (" with BIC" if bic else " without BIC"), name, d,
                          expect_mask=mask(iban))
        PLAIN.add(iban.replace(" ", "").upper())
        if A[name]:
            check(f"EU {country}: country detected", A[name]["details"]["country"] == country)
    check("EU: name with accents kept exactly", A["Jürgen Müller"] and A["Jürgen Müller"]["name"] == "Jürgen Müller")
    check("EU: BIC shown in full", A["Jürgen Müller"]["details"]["bic"] == "COBADEFFXXX")
    check("EU: currency fixed to EUR", A["Café Lumière"]["currency"] == "EUR")
    cards = [("Maria Visa", "4242 4242 4242 4242", 12, FAR, "USD", "visa"),
             ("Wei Mastercard", "5555555555554444", 6, FAR, "EUR", "mastercard"),
             ("Amy Amex", "378282246310005", 1, FAR, "USD", "amex"),
             ("Dan Discover", "6011111111111117", TODAY.month, TODAY.year, "USD", "discover"),
             ("Mia Mc2", "2223003122003222", 3, FAR, "GBP", "mastercard")]
    for name, num, m, y, cur, brand in cards:
        A[name] = ok_open(f"card {brand} {len(num.replace(' ', ''))}-digit exp {m:02d}/{y}", name,
                          {"kind": "card", "card_number": num, "exp_month": m, "exp_year": y}, cur,
                          expect_mask=mask(num))
        PLAIN.add(num.replace(" ", ""))
        if A[name]:
            check(f"card {name}: brand {brand}", A[name]["details"]["card_brand"] == brand)
    check("card expiring this month is accepted", A["Dan Discover"] is not None)
    refs = [a["account_ref"] for a in A.values() if a]
    check("references are unique and ACC-########", len(set(refs)) == len(refs))

    start("Accounts: refusals")
    refused("bad routing checksum", "X", {"kind": "us_bank", "routing_number": "021000022",
                                          "account_number": "123456700", "account_type": "checking"})
    refused("routing number of 8 digits", "X", {"kind": "us_bank", "routing_number": "02100002",
                                                "account_number": "123456700", "account_type": "checking"})
    refused("US account of 3 digits", "X", {"kind": "us_bank", "routing_number": "021000021",
                                            "account_number": "123", "account_type": "checking"}, secret="123")
    refused("US account of 18 digits", "X", {"kind": "us_bank", "routing_number": "021000021",
                                             "account_number": "123456789012345678", "account_type": "checking"},
            secret="123456789012345678")
    refused("US account with letters", "X", {"kind": "us_bank", "routing_number": "021000021",
                                             "account_number": "12345ABC9", "account_type": "checking"},
            secret="12345ABC9")
    refused("US account type 'business'", "X", {"kind": "us_bank", "routing_number": "021000021",
                                                "account_number": "123456700", "account_type": "business"})
    refused("US account in EUR", "X", {"kind": "us_bank", "routing_number": "021000021",
                                       "account_number": "123456700", "account_type": "checking"}, "EUR")
    refused("sort code of 5 digits", "X", {"kind": "uk_bank", "sort_code": "12-34-5", "account_number": "12345678"})
    refused("UK account of 7 digits", "X", {"kind": "uk_bank", "sort_code": "123456", "account_number": "1234567"},
            secret="1234567")
    refused("UK account in EUR", "X", {"kind": "uk_bank", "sort_code": "123456", "account_number": "12345678"},
            "EUR", contains="GBP")
    refused("IBAN with a bad checksum", "X", {"kind": "eu_bank", "iban": "DE89370400440532013001"},
            secret="DE89370400440532013001")
    refused("IBAN of the wrong length", "X", {"kind": "eu_bank", "iban": "DE8937040044053201300"})
    refused("UK IBAN as an EU account", "X", {"kind": "eu_bank", "iban": "GB29NWBK60161331926819"})
    refused("US-style IBAN country", "X", {"kind": "eu_bank", "iban": "US12345678901234567890"})
    refused("BIC of 7 characters", "X", {"kind": "eu_bank", "iban": "DE02120300000000202051", "bic": "COBADEF"})
    refused("EU account in USD", "X", {"kind": "eu_bank", "iban": "DE02120300000000202051"}, "USD")
    refused("valid card not on the test list", "X", {"kind": "card", "card_number": "4000000000000077",
                                                     "exp_month": 12, "exp_year": FAR}, "USD",
            contains="test card", secret="4000000000000077")
    refused("card failing Luhn", "X", {"kind": "card", "card_number": "4242424242424241", "exp_month": 12,
                                       "exp_year": FAR}, "USD", secret="4242424242424241")
    refused("card expired last month", "X", {"kind": "card", "card_number": "4111111111111111",
                                             "exp_month": LAST_MONTH[1], "exp_year": LAST_MONTH[0]}, "USD",
            contains="expired")
    refused("card expiry month 13", "X", {"kind": "card", "card_number": "4111111111111111", "exp_month": 13,
                                          "exp_year": FAR}, "USD")
    refused("card expiry year of 2 digits", "X", {"kind": "card", "card_number": "4111111111111111",
                                                  "exp_month": 1, "exp_year": 30}, "USD")
    refused("card without a currency", "X", {"kind": "card", "card_number": "4111111111111111",
                                             "exp_month": 1, "exp_year": FAR})
    s, js, _, _ = open_acct("Lower Case", {"kind": "card", "card_number": "4012888888881881", "exp_month": 1,
                                           "exp_year": FAR}, " usd ")
    check("lowercase currency is normalised to USD", s == 201 and js["currency"] == "USD")
    PLAIN.add("4012888888881881")
    refused("currency of 4 letters", "X", {"kind": "card", "card_number": "6011000990139424", "exp_month": 1,
                                           "exp_year": FAR}, "USDX")
    refused("unknown kind", "X", {"kind": "crypto", "wallet": "abc"})
    refused("empty holder name", "", {"kind": "uk_bank", "sort_code": "123456", "account_number": "12345678"})
    refused("blank holder name", "   ", {"kind": "uk_bank", "sort_code": "123456", "account_number": "12345678"})
    s, _, text, _ = broker("POST", "/accounts", raw=('{"name":"X","currency":"USD","details":{"kind":"card",'
                                                     '"card_number":4111111111111111,"exp_month":1,'
                                                     f'"exp_year":{FAR}}}}}').encode())
    check("refuse card number sent as a JSON number, without echoing it (400)",
          s == 400 and "4111111111111111" not in text, text[:160])
    s, _, text, _ = broker("POST", "/accounts", raw=b'{not json')
    check("refuse malformed JSON (400)", s == 400, text[:120])
    s, _, text, _ = broker("POST", "/accounts", raw='{"name":"Zo\\u00eb","details":{"kind":"uk_bank",'
                                                    '"sort_code":"309634","account_number":"12121212"}}'.encode())
    check("accept a JSON \\u escape in the name", s == 201 and json.loads(text)["name"] == "Zoë", text[:120])
    A["Zoe"] = json.loads(text) if s == 201 else None
    PLAIN.add("12121212")

    start("Accounts: duplicates")
    s, _, text, _ = open_acct("Someone else", {"kind": "us_bank", "routing_number": "021000021",
                                               "account_number": "123456789", "account_type": "savings"})
    check("same US routing + number refused (409, names the open account)",
          s == 409 and A["Jane Doe"]["account_ref"] in text and "123456789" not in text, text[:160])
    s, js, _, _ = open_acct("Same number other bank", {"kind": "us_bank", "routing_number": "011000015",
                                                       "account_number": "123456789", "account_type": "checking"})
    check("same US number at a different bank is allowed", s == 201)
    s, _, text, _ = open_acct("Dup IBAN", {"kind": "eu_bank", "iban": "de89370400440532013000"})
    check("same IBAN in lowercase without spaces refused (409)", s == 409, text[:120])
    s, _, text, _ = open_acct("Dup card", {"kind": "card", "card_number": "4242-4242-4242-4242",
                                           "exp_month": 1, "exp_year": FAR + 1}, "EUR")
    check("same card with dashes and another expiry refused (409)", s == 409, text[:120])
    s, _, text, _ = open_acct("Dup UK", {"kind": "uk_bank", "sort_code": "123456", "account_number": "31415926"})
    check("same UK sort code + number refused (409)", s == 409, text[:120])

    start("Accounts: lifecycle")
    cm = A["Close Me UK"]
    cid = cm["id"]
    s, js, _, _ = acct_status(cid, "frozen")
    check("active -> frozen", s == 200 and js["status"] == "frozen")
    s, _, _, _ = acct_status(cid, "frozen")
    check("frozen -> frozen refused (409)", s == 409)
    s, js, _, _ = acct_status(cid, "active")
    check("frozen -> active", s == 200 and js["status"] == "active")
    s, _, _, _ = acct_status(cid, "active")
    check("active -> active refused (409)", s == 409)
    s, js, _, _ = acct_status(cid, "closed")
    check("active -> closed", s == 200 and js["status"] == "closed")
    for st in ("active", "frozen", "closed"):
        s, _, _, _ = acct_status(cid, st)
        check(f"closed -> {st} refused (409)", s == 409)
    s, _, _, _ = acct_status(cid, "deleted")
    check("unknown status refused (400)", s == 400)
    s, _, _, _ = acct_status(999999, "frozen")
    check("unknown account id (404)", s == 404)
    s, js, _, _ = open_acct("Reopened UK", {"kind": "uk_bank", "sort_code": "404784", "account_number": "70123456"})
    check("a closed account's number can be opened again, with a new reference",
          s == 201 and js["account_ref"] != cm["account_ref"])
    A["Reopened UK"] = js
    s, js, _, _ = acct_status(A["Frozen Fred"]["id"], "frozen")
    fz = A["Frozen Fred"]["id"]
    s, js, _, _ = broker("GET", f"/accounts/{A['Jane Doe']['id']}")
    check("fetch one account", s == 200 and js["account_ref"] == A["Jane Doe"]["account_ref"])
    s, js, _, _ = broker("GET", "/accounts?status=frozen")
    check("list filtered by status", s == 200 and [a["id"] for a in js] == [fz])
    s, js, _, _ = broker("GET", "/accounts?status=closed")
    check("closed list", s == 200 and [a["id"] for a in js] == [cid])
    s, _, _, _ = broker("GET", "/accounts?status=weird")
    check("list with a bad filter (400)", s == 400)
    s, js, text, _ = broker("GET", "/accounts")
    check("list responses carry no full numbers", not any(p in text for p in PLAIN))
    return A


def instruction_tests(A):
    R = {k: v["account_ref"] for k, v in A.items() if v}
    start("Instructions: rails")
    I = {}
    cases = [
        ("ach", "payment", 12550, "USD", "Jane Doe", "Acme Supplies"),
        ("ach", "transfer", 9_999_999_999, "USD", "Acme Supplies", "Sam Saver"),
        ("bacs", "payment", 250000, "GBP", "Oliver Smith", "Thames Lettings"),
        ("bacs", "disbursement", 2_000_000_000, "GBP", "Thames Lettings", "Oliver Smith"),
        ("sepa", "transfer", 123456, "EUR", "Jürgen Müller", "Café Lumière"),
        ("sepa", "payment", 99_999_999_999, "EUR", "Nederland BV", "España SL"),
        ("sepa", "payment", 777, "EUR", "Italia SpA", "Belgique SA"),
        ("card", "payment", 4999, "USD", "Maria Visa", "Acme Supplies"),
        ("card", "disbursement", 1000, "EUR", "Jürgen Müller", "Wei Mastercard"),
        ("card", "payment", 2500, "GBP", "Mia Mc2", "Amy Amex"),
        ("card", "payment", 900, "GBP", "Amy Amex", "Oliver Smith"),
    ]
    for rail, kind, amt, cur, d, c in cases:
        s, js, text, _ = instr(kind, amt, cur, R[d], R[c], f"{rail} {kind} {d}")
        good = s == 201 and js["rail"] == rail and js["status"] == "pending" and js["batch_id"] is None
        check(f"{rail.upper()}: {kind} {amt} {cur} {d} -> {c}", good, f"{s} {text[:160]}")
        if s == 201:
            I.setdefault(rail, []).append(js)

    start("Instructions: refusals")

    def bad(label, kind, amt, cur, d, c, contains=None, ref="x"):
        s, _, text, _ = instr(kind, amt, cur, d, c, ref)
        check(f"refuse {label} (400)", s == 400 and (not contains or contains.lower() in text.lower()), text[:160])

    bad("US -> UK (cross-border)", "payment", 100, "USD", R["Jane Doe"], R["Oliver Smith"])
    bad("UK -> EU (cross-border)", "payment", 100, "GBP", R["Oliver Smith"], R["Café Lumière"])
    bad("EU -> US (cross-border)", "payment", 100, "EUR", R["Café Lumière"], R["Jane Doe"])
    bad("currency the bank doesn't hold", "payment", 100, "EUR", R["Maria Visa"], R["Jane Doe"], "USD")
    bad("ACH over its limit", "payment", 10_000_000_000, "USD", R["Jane Doe"], R["Acme Supplies"], "ACH")
    bad("Bacs over its limit", "payment", 2_000_000_001, "GBP", R["Oliver Smith"], R["Thames Lettings"], "Bacs")
    bad("SEPA over its limit", "payment", 100_000_000_000, "EUR", R["Café Lumière"], R["Belgique SA"], "SEPA")
    bad("card over the system limit", "payment", 1_000_000_000_000, "USD", R["Maria Visa"], R["Acme Supplies"])
    bad("zero amount", "payment", 0, "USD", R["Jane Doe"], R["Acme Supplies"], "greater than zero")
    bad("negative amount", "payment", -5, "USD", R["Jane Doe"], R["Acme Supplies"])
    bad("same account both sides", "payment", 100, "USD", R["Jane Doe"], R["Jane Doe"], "different")
    bad("unknown account", "payment", 100, "USD", R["Jane Doe"], "ACC-99999999", "doesn't exist")
    bad("frozen debtor", "payment", 100, "USD", R["Frozen Fred"], R["Jane Doe"], "frozen")
    bad("frozen creditor", "payment", 100, "USD", R["Jane Doe"], R["Frozen Fred"], "frozen")
    bad("closed creditor", "payment", 100, "GBP", R["Oliver Smith"], R["Close Me UK"], "closed")
    bad("reference over 140 characters", "payment", 100, "USD", R["Jane Doe"], R["Acme Supplies"], ref="r" * 141)
    bad("currency with a digit", "payment", 100, "US1", R["Jane Doe"], R["Acme Supplies"])
    s, _, text, _ = broker("POST", "/instructions", {"kind": "refund", "amount_minor": 1, "currency": "USD",
                                                     "debtor_account": R["Jane Doe"],
                                                     "creditor_account": R["Acme Supplies"]})
    check("refuse unknown kind (400)", s == 400, text[:120])

    start("Instructions: lifecycle before settlement")
    iid = I["ach"][0]["id"]
    s, _, text, _ = set_status(iid, "completed")
    check("pending -> completed refused (409)", s == 409 and "pending" in text, text[:160])
    s, _, text, _ = set_status(iid, "failed")
    check("pending -> failed refused (409)", s == 409, text[:120])
    s, _, text, _ = set_status(iid, "submitted")
    check("pending -> submitted refused for callers (400)", s == 400, text[:120])
    s, _, text, _ = set_status(iid, "pending")
    check("pending -> pending refused (400)", s == 400, text[:120])
    s, js, _, _ = instr("payment", 333, "USD", R["Jane Doe"], R["Acme Supplies"], "to cancel")
    s2, js2, _, _ = set_status(js["id"], "cancelled")
    check("pending -> cancelled", s2 == 200 and js2["status"] == "cancelled")
    s3, _, _, _ = set_status(js["id"], "completed")
    check("cancelled -> completed refused (409)", s3 == 409)
    s3, _, _, _ = set_status(js["id"], "cancelled")
    check("cancelled -> cancelled refused (409)", s3 == 409)
    s, _, _, _ = set_status(999999, "cancelled")
    check("unknown instruction (404)", s == 404)
    s, js, _, _ = broker("GET", "/instructions?kind=payment&status=cancelled")
    check("list filtered by kind and status", s == 200 and len(js) == 1 and js[0]["reference"] == "to cancel")
    s, js, _, _ = broker("GET", "/instructions?limit=2")
    check("list limit", s == 200 and len(js) == 2)
    s, _, _, _ = broker("GET", "/instructions?limit=0")
    check("list limit 0 refused (400)", s == 400)
    return R, I


def settlement_api_tests(R):
    start("Settlement API: authentication")
    s, _, _, _ = broker("GET", "/settlement")
    check("no token (401)", s == 401)
    s, _, _, _ = broker("GET", "/settlement", token="wrong-token-wrong-token-wrong-token")
    check("wrong token (401)", s == 401)
    s, _, _, _ = req(P["broker"], "GET", "/settlement", headers={"authorization": TOKEN})
    check("token without 'Bearer' (401)", s == 401)
    s, _, _, _ = broker("POST", "/settlement/batches", {"rail": "ach"})
    check("claim without token (401)", s == 401)
    instr("payment", 55, "USD", R["Amy Amex"], R["Jane Doe"], "pending-count")
    s, js, text, _ = broker("GET", "/settlement", auth=True)
    check("right token (200), with key id and pending counts",
          s == 200 and re.fullmatch(r"[0-9a-f]{16}", js["seal_key_id"])
          and {"rail": "card", "count": 1} in js["pending"], text[:200])
    set_status([i for i in broker("GET", "/instructions?status=pending")[1] if i["reference"] == "pending-count"][0]["id"],
               "cancelled")

    start("Settlement API: batch rules")
    # Isolated card instructions, claimed directly through the API.
    s, a, _, _ = instr("payment", 101, "USD", R["Amy Amex"], R["Jane Doe"], "api-1")
    s, b, _, _ = instr("payment", 102, "USD", R["Amy Amex"], R["Sam Saver"], "api-2")
    s, js, text, _ = broker("POST", "/settlement/batches", {"rail": "card", "limit": 1}, auth=True)
    batch = js["batch"]
    check("claim with limit 1 takes one instruction (the oldest), 201", s == 201 and batch["instruction_count"] == 1
          and len(js["items"]) == 1 and js["items"][0]["instruction"]["id"] == a["id"],
          f"{s} count={batch and batch['instruction_count']} items={len(js['items'])} first={js['items'][0]['instruction']['id'] if js['items'] else None} a={a['id']}")
    item = js["items"][0]
    check("claim carries sealed numbers only (no plain text)",
          not any(p in text for p in PLAIN) and len(base64.b64decode(item["debtor"]["number_sealed"])) > 41)
    claimed_id = item["instruction"]["id"]
    s, ins, _, _ = broker("GET", f"/instructions/{claimed_id}")
    check("claimed instruction is submitted, in the batch",
          ins["status"] == "submitted" and ins["batch_id"] == batch["id"])
    s, _, text, _ = set_status(claimed_id, "completed")
    check("complete while the batch is only claimed refused (409)", s == 409, text[:160])
    s, _, text, _ = set_status(claimed_id, "cancelled")
    check("cancel a submitted instruction refused (409)", s == 409, text[:160])
    bid = batch["id"]
    s, _, text, _ = broker("POST", f"/settlement/batches/{bid}/written",
                           {"file_name": "card-x.csv", "file_sha256": "nothex"}, auth=True)
    check("written with a bad hash refused (400)", s == 400, text[:120])
    s, _, text, _ = broker("POST", f"/settlement/batches/{bid}/written",
                           {"file_name": "../etc/passwd", "file_sha256": "a" * 64}, auth=True)
    check("written with a path in the file name refused (400)", s == 400, text[:120])
    s, js, text, _ = broker("POST", f"/settlement/batches/{bid}/written",
                            {"file_name": "card-api.csv", "file_sha256": "a" * 64}, auth=True)
    check("written", s == 200 and js["status"] == "written", text[:120])
    s, _, _, _ = broker("POST", f"/settlement/batches/{bid}/written",
                        {"file_name": "card-api.csv", "file_sha256": "a" * 64}, auth=True)
    check("written twice refused (409)", s == 409)
    s, _, _, _ = broker("POST", f"/settlement/batches/{bid}/release", {"error": "late"}, auth=True)
    check("release after written refused (409)", s == 409)
    s, js, _, _ = set_status(claimed_id, "completed")
    check("complete once written", s == 200 and js["status"] == "completed")
    s, _, _, _ = set_status(claimed_id, "failed")
    check("completed -> failed refused (409)", s == 409)
    # The other one: claim and release.
    s, js, _, _ = broker("POST", "/settlement/batches", {"rail": "card", "limit": 1}, auth=True)
    other = js["items"][0]["instruction"]["id"]
    bid2 = js["batch"]["id"]
    s, js, _, _ = broker("POST", f"/settlement/batches/{bid2}/release", {"error": "test release"}, auth=True)
    check("release", s == 200 and js["status"] == "released")
    s, ins, _, _ = broker("GET", f"/instructions/{other}")
    check("released instruction is pending again, out of the batch",
          ins["status"] == "pending" and ins["batch_id"] is None)
    s, _, _, _ = broker("POST", f"/settlement/batches/{bid2}/written",
                        {"file_name": "x.csv", "file_sha256": "a" * 64}, auth=True)
    check("written after release refused (409)", s == 409)
    s, _, _, _ = broker("POST", "/settlement/batches/999999/release", {"error": "x"}, auth=True)
    check("unknown batch (404)", s == 404)
    s, _, _, _ = broker("POST", "/settlement/batches", {"rail": "swift"}, auth=True)
    check("unknown rail (400)", s == 400)
    s, _, _, _ = set_status(other, "cancelled")
    check("released instruction can be cancelled", s == 200)

    start("Settlement API: concurrent claims")
    for n in range(6):
        instr("payment", 200 + n, "EUR", R["Italia SpA"], R["Belgique SA"], f"race-{n}")
    out = []

    def go():
        out.append(broker("POST", "/settlement/batches", {"rail": "sepa"}, auth=True)[1])
    ts = [threading.Thread(target=go) for _ in range(4)]
    [t.start() for t in ts]
    [t.join() for t in ts]
    ids = [it["instruction"]["id"] for c in out for it in c["items"]]
    check("4 simultaneous claims never share an instruction", len(ids) == len(set(ids)) and ids,
          str([len(c["items"]) for c in out]))
    for c in out:
        if c["batch"]:
            broker("POST", f"/settlement/batches/{c['batch']['id']}/release", {"error": "race test"}, auth=True)
    s, js, _, _ = broker("GET", "/instructions?status=submitted")
    check("after releasing, nothing is left submitted", s == 200 and js == [])
    race = [i for i in broker("GET", "/instructions?status=pending&limit=200")[1] if i["reference"].startswith("race-")]
    for i in race:
        set_status(i["id"], "cancelled")


def verify_nacha(text, entries):
    lines = text.split("\n")
    if lines and lines[-1] == "":
        lines.pop()
    problems = []
    if any(len(l) != 94 for l in lines):
        problems.append("a record isn't 94 characters")
    if len(lines) % 10:
        problems.append("not a multiple of 10 records")
    det = [l for l in lines if l[0] == "6"]
    if len(det) != 2 * entries:
        problems.append(f"{len(det)} entries for {entries} instructions")
    h = sum(int(l[3:11]) for l in det) % 10**10
    fc = [l for l in lines if l[0] == "9" and not set(l) == {"9"}][0]
    debit = sum(int(l[29:39]) for l in det if l[1:3] in ("27", "37"))
    credit = sum(int(l[29:39]) for l in det if l[1:3] in ("22", "32"))
    if int(fc[21:31]) != h:
        problems.append("entry hash wrong")
    if int(fc[31:43]) != debit or int(fc[43:55]) != credit:
        problems.append("file totals wrong")
    if int(fc[13:21]) != len(det):
        problems.append("entry count wrong")
    if int(fc[7:13]) != len(lines) // 10:
        problems.append("block count wrong")
    if debit != credit:
        problems.append("debits don't equal credits")
    for l in det:
        if (sum(int(c) * w for c, w in zip(l[3:11], [3, 7, 1] * 3)) + int(l[11])) % 10:
            problems.append("bad routing check digit in an entry")
    bh = [l for l in lines if l[0] == "5"]
    bc = [l for l in lines if l[0] == "8"]
    if len(bh) != 1 or len(bc) != 1:
        problems.append("expected one batch")
    return problems, debit


def settlement_file_tests(R, I, outbox):
    start("Settlement app: skipped accounts")
    # A US instruction whose debtor is frozen after creation, and a card that "expires".
    s, sally, _, _ = open_acct("Skip Sally", {"kind": "us_bank", "routing_number": "021000021",
                                              "account_number": "8642097531", "account_type": "checking"})
    PLAIN.add("8642097531")
    s, sk, _, _ = instr("transfer", 700, "USD", sally["account_ref"], R["Jane Doe"], "skip-frozen")
    sam = sally["id"]
    acct_status(sam, "frozen")
    s, q = write_file("ach")
    check("ACH file written, frozen-account instruction left out",
          "written" in q and q.get("skipped") == "1", str(q))
    ach_batch = int(q["written"])
    s, ins, _, _ = broker("GET", f"/instructions/{sk['id']}")
    check("left-out instruction is still pending", ins["status"] == "pending" and ins["batch_id"] is None)
    acct_status(sam, "active")
    s, q = write_file("ach")
    check("after unfreezing, it goes in the next file", "written" in q and q.get("skipped") == "0", str(q))
    ach_batch2 = int(q["written"])
    s, q = write_file("ach")
    check("nothing left: empty ACH redirect", q.get("empty") == "ach", str(q))

    start("Settlement app: every rail's file")
    path, text = outbox_file(outbox, "ach", ach_batch)
    probs, debit = verify_nacha(text, len(I["ach"]))
    check("NACHA: structure, counts, entry hash, totals, check digits", not probs, "; ".join(probs))
    check("NACHA: holds the edge amount $99,999,999.99", "9999999999" in text)
    check("NACHA: debtor and creditor numbers decrypted into the file",
          "123456789" in text and "5550001" in text and "00012345678901234" in text)
    check("NACHA: savings account uses codes 32/37", any(l[1:3] in ("32", "37") for l in text.split("\n") if l[:1] == "6"))
    path2, text2 = outbox_file(outbox, "ach", ach_batch2)
    check("NACHA: second file has the skipped one", text2 and verify_nacha(text2, 1)[0] == [] and "8642097531" in text2)
    if os.name != "nt":
        check("outbox file is owner-only", (os.stat(path).st_mode & 0o777) == 0o600)

    s, q = write_file("bacs")
    path, text = outbox_file(outbox, "bacs", int(q["written"]))
    lines = text.rstrip("\n").split("\n")
    data = [l for l in lines if len(l) == 100]
    labels = [l for l in lines if len(l) == 80]
    check("Bacs: 100-character data records and 80-character labels", len(data) + len(labels) == len(lines)
          and len(data) >= 4, f"{len(data)} data, {len(labels)} labels, {len(lines)} lines")
    check("Bacs: sort codes and decrypted account numbers present",
          "12345631415926" in text and "20000055779911" in text)
    check("Bacs: holds the edge amount £20m", "02000000000" in text)

    s, q = write_file("sepa")
    sepa_batch = int(q["written"])
    path, text = outbox_file(outbox, "sepa", sepa_batch)
    try:
        root = ET.fromstring(text)
        ns = {"p": root.tag.split("}")[0][1:]}
        nb = int(root.find("p:CstmrCdtTrfInitn/p:GrpHdr/p:NbOfTxs", ns).text)
        cs = root.find("p:CstmrCdtTrfInitn/p:GrpHdr/p:CtrlSum", ns).text
        amts = [e.text for e in root.iter(f"{{{ns['p']}}}InstdAmt")]
        total = sum(int(a.replace(".", "")) for a in amts)
        check("SEPA: pain.001.001.09, parses as XML", ns["p"].endswith("pain.001.001.09"))
        check("SEPA: NbOfTxs and CtrlSum match the transfers",
              nb == len(I["sepa"]) == len(amts) and int(cs.replace(".", "")) == total, f"{nb} {cs} {amts}")
        check("SEPA: edge amount 999999999.99", "999999999.99" in amts)
        ibans = {e.text for e in root.iter(f"{{{ns['p']}}}IBAN")}
        check("SEPA: decrypted IBANs present", {"DE89370400440532013000", "NL91ABNA0417164300"} <= ibans)
        names = [e.text for e in root.iter(f"{{{ns['p']}}}Nm")]
        check("SEPA: names transliterated to the SEPA character set",
              "Jurgen Muller" in names and "Cafe Lumiere" in names, str(names))
        check("SEPA: NOTPROVIDED used where there's no BIC", "NOTPROVIDED" in text)
    except ET.ParseError as e:
        check("SEPA: parses as XML", False, str(e))

    s, q = write_file("card")
    path, text = outbox_file(outbox, "card", int(q["written"]))
    rows = list(csv.DictReader(io.StringIO(text)))
    check("Card: one CSV row per instruction", len(rows) == len(I["card"]), f"{len(rows)} rows")
    acts = {(r["debtor_type"], r["debtor_action"], r["creditor_type"], r["creditor_action"]) for r in rows}
    check("Card: actions for card->bank, bank->card and card->card",
          {("card", "charge", "us_bank", "credit"), ("eu_bank", "debit", "card", "credit"),
           ("card", "charge", "card", "credit")} <= acts, str(acts))
    check("Card: decrypted card numbers and expiries present",
          any(r["debtor_card_number"] == "4242424242424242" and r["debtor_card_expiry"] == f"12/{FAR}" for r in rows))

    start("Settlement app: CSV formula injection")
    s, evil, _, _ = open_acct("=HYPERLINK(\"http://x\")", {"kind": "card", "card_number": "4000056655665556",
                                                            "exp_month": 1, "exp_year": FAR}, "USD")
    PLAIN.add("4000056655665556")
    s, js, _, _ = instr("payment", 50, "USD", evil["account_ref"], R["Jane Doe"], "+cmd|' /C calc'!A0")
    s, q = write_file("card")
    path, text = outbox_file(outbox, "card", int(q["written"]))
    row = list(csv.DictReader(io.StringIO(text)))[0]
    check("cells starting with = or + are neutralised",
          not row["debtor_name"].startswith("=") and not row["reference"].startswith("+"),
          f"{row['debtor_name']!r} {row['reference']!r}")

    start("Settlement app: tampered and mismatched keys")
    # Copy one account's sealed number onto another: it must not open (bound to the ref).
    s, t1, _, _ = open_acct("Tamper Target", {"kind": "card", "card_number": "5105105105105100",
                                              "exp_month": 1, "exp_year": FAR}, "USD")
    PLAIN.add("5105105105105100")
    psql(f"UPDATE accounts SET number_sealed=(SELECT number_sealed FROM accounts WHERE account_ref='{R['Maria Visa']}') "
         f"WHERE account_ref='{t1['account_ref']}'")
    s, tj, _, _ = instr("payment", 60, "USD", t1["account_ref"], R["Jane Doe"], "tampered")
    s, q = write_file("card")
    check("a sealed number moved to another account doesn't open: batch released",
          "failed" in q, str(q))
    if "failed" in q:
        s, ov, _, _ = broker("GET", "/settlement", auth=True)
        b = [x for x in ov["batches"] if x["id"] == int(q["failed"])][0]
        check("release reason names the account, not the number",
              b["status"] == "released" and t1["account_ref"] in (b["error"] or "")
              and not any(p in (b["error"] or "") for p in PLAIN), b["error"])
        check("no file left in the outbox for it", outbox_file(outbox, "card", b["id"])[0] is None)
    s, ins, _, _ = broker("GET", f"/instructions/{tj['id']}")
    check("its instruction is pending again", ins["status"] == "pending")
    s, _, page, _ = req(P["wrongkey"], "GET", "/")
    check("app with the wrong private key warns on its page",
          "seals account numbers with key" in page and "disabled" in page)
    s, q = write_file("card", port=P["wrongkey"])
    check("wrong-key app can't write a file", "written" not in q, str(q))
    s, ins, _, _ = broker("GET", f"/instructions/{tj['id']}")
    check("instruction still pending after the wrong-key attempt", ins["status"] == "pending")
    check("wrong-key outbox stays empty", not any(files for _, _, files in os.walk(os.path.join(WORK, "outbox-wrong"))))
    set_status(tj["id"], "cancelled")

    start("Instructions: lifecycle after settlement")
    sub = broker("GET", "/instructions?status=submitted&limit=200")[1]
    check("everything settled is submitted", len(sub) >= 12, str(len(sub)))
    for n, i in enumerate(sub):
        want = "failed" if n % 3 == 0 else "completed"
        s, js, _, _ = set_status(i["id"], want)
        if s != 200:
            check(f"submitted -> {want} (#{i['id']})", False, str(s))
            break
    else:
        check("submitted -> completed / failed for every settled instruction", True)
    s, _, _, _ = set_status(sub[0]["id"], "completed")
    check("failed -> completed refused (409)", s == 409)
    s, _, _, _ = set_status(sub[1]["id"], "cancelled")
    check("completed -> cancelled refused (409)", s == 409)


def web_tests(R):
    start("Web apps")
    s, _, page, _ = req(P["accounts"], "GET", "/")
    page = re.sub(r'placeholder="[^"]*"', "", page)
    check("Accounts page lists accounts with masked numbers only",
          s == 200 and "XXXXX6789" in page and not any(p in page for p in PLAIN), str([p for p in PLAIN if p in page]))
    for kind in ("us_bank", "uk_bank", "eu_bank", "card"):
        s, _, page, _ = req(P["accounts"], "GET", f"/?new={kind}")
        check(f"Accounts form for {kind}", s == 200 and f'value="{kind}"' in page)
    s, _, page, _ = req(P["accounts"], "POST", "/accounts",
                        form={"kind": "card", "name": "Web Tester", "currency": "USD",
                              "card_number": "4000000000000077", "exp_month": "12", "exp_year": str(FAR)})
    check("rejected form doesn't echo the card number, keeps other fields",
          "4000000000000077" not in page and 'value="Web Tester"' in page and "form-error" in page)
    s, _, page, _ = req(P["accounts"], "POST", "/accounts",
                        form={"kind": "us_bank", "name": "Web Tester", "currency": "USD",
                              "routing_number": "021000022", "account_number": "987654321",
                              "account_type": "checking"})
    check("rejected US form doesn't echo the account number", "987654321" not in page and "form-error" in page)
    s, _, _, loc = req(P["accounts"], "POST", "/accounts",
                       form={"kind": "eu_bank", "name": "Ångström AB", "currency": "EUR",
                             "iban": "FI2112345600000785"})
    check("open via the form (UTF-8 name)", s == 303 and "opened=" in loc, f"{s} {loc}")
    PLAIN.add("FI2112345600000785")
    newid = int(loc.split("opened=")[1])
    s, js, _, _ = broker("GET", f"/accounts/{newid}")
    check("form-opened name stored exactly", js["name"] == "Ångström AB")
    s, _, _, loc = req(P["accounts"], "POST", f"/accounts/{newid}/status", form={"status": "frozen"})
    check("freeze via the page", s == 303 and broker("GET", f"/accounts/{newid}")[1]["status"] == "frozen")
    s, _, _, loc = req(P["accounts"], "POST", f"/accounts/{newid}/status", form={"status": "active"})

    s, _, page, _ = req(P["payments"], "GET", "/")
    opts = re.findall(r'<option value="(ACC-\d{8})"', page)
    check("Payments: account pickers list active accounts only",
          R["Jane Doe"] in opts and R["Frozen Fred"] not in opts and R["Close Me UK"] not in opts)
    check("Payments page has no full numbers", not any(p in page for p in PLAIN))
    s, _, _, loc = req(P["payments"], "POST", "/payments",
                       form={"amount": "12.34", "currency": "USD", "debtor_account": R["Jane Doe"],
                             "creditor_account": R["Acme Supplies"], "reference": "web"})
    check("create a payment via the page", s == 303 and "created=" in loc, loc)
    pid = int(loc.split("created=")[1])
    js = broker("GET", f"/instructions/{pid}")[1]
    check("page amount 12.34 stored as 1234 minor units", js["amount_minor"] == 1234 and js["kind"] == "payment")
    s, _, page, _ = req(P["payments"], "GET", "/?status=pending")
    check("pending row offers Cancel, not Complete", 'value="cancelled"' in page and 'value="completed"' not in page)
    s, _, page, _ = req(P["transfers"], "GET", "/")
    check("Transfers page doesn't show payments", "web" not in re.findall(r"<td[^>]*>([^<]*)</td>", page))
    s, _, _, loc = req(P["transfers"], "POST", f"/transfers/{pid}/status", form={"status": "cancelled"})
    check("Transfers app can't change a payment", broker("GET", f"/instructions/{pid}")[1]["status"] == "pending",
          f"{s} {loc}")
    s, _, _, loc = req(P["payments"], "POST", "/payments",
                       form={"amount": "1.00", "currency": "USD", "debtor_account": R["Jane Doe"],
                             "creditor_account": R["Oliver Smith"], "reference": "web"})
    check("page refuses a cross-border payment", s != 303 or "created=" not in loc)
    req(P["payments"], "POST", f"/payments/{pid}/status", form={"status": "cancelled"})
    check("cancel via the page", broker("GET", f"/instructions/{pid}")[1]["status"] == "cancelled")
    s, _, page, _ = req(P["settlement"], "GET", "/")
    check("Settlement page lists batches without numbers",
          s == 200 and "released" in page and not any(p in page for p in PLAIN))

    start("Money hub")
    s, summ, _, _ = broker("GET", "/summary")
    s2, _, hub, _ = req(P["money"], "GET", "/")
    written = summ["files_written"]
    check("hub loads, all four apps up", s2 == 200 and hub.count("hub-health ok") >= 4)
    check("hub shows files written from the Broker", re.search(rf"Files written</dt>\s*<dd>{written}<", hub) is not None,
          str(written))
    comp = sum(c["count"] for c in summ["instructions"] if c["kind"] == "payment" and c["status"] == "completed")
    m = re.search(r"<h2>Payments</h2>.*?Completed</dt>\s*<dd>(\d+)", hub, re.S)
    check("hub payment counts match the Broker", m and int(m.group(1)) == comp, f"{m and m.group(1)} vs {comp}")


def leak_tests(outbox):
    start("No plain numbers outside the files")
    dump = subprocess.run(["docker", "exec", DB_CONTAINER, "pg_dump", "-U", "payments", "payments"],
                          capture_output=True, text=True, encoding="utf-8").stdout
    check("database dump has none", dump and not [p for p in PLAIN if p in dump],
          str([p for p in PLAIN if p in dump]))
    leaked = [p for p in PLAIN if any(p in b for b in bodies)]
    check(f"none of {len(bodies)} HTTP responses has one", not leaked, str(leaked))
    for _, _, log in procs:
        log.flush()
    logs = "".join(open(os.path.join(WORK, f"{n}.log"), encoding="utf-8", errors="replace").read()
                   for n, _, _ in procs)
    check("no service log has one", not [p for p in PLAIN if p in logs], str([p for p in PLAIN if p in logs]))
    files = "".join(open(os.path.join(r, f), encoding="utf-8").read()
                    for r, _, fs in os.walk(outbox) for f in fs)
    check("the outbox files do have them (the scan works)", "123456789" in files and "4242424242424242" in files)
    check("no temporary files left in the outbox", not any(f.endswith(".tmp") for _, _, fs in os.walk(outbox) for f in fs))


def start_db():
    subprocess.run(["docker", "run", "-d", "--rm", "--name", DB_CONTAINER, "-e", "POSTGRES_USER=payments",
                    "-e", "POSTGRES_PASSWORD=regress", "-e", "POSTGRES_DB=payments",
                    "-p", f"{DB_PORT}:5432", "postgres:16"], check=True, stdout=subprocess.DEVNULL)
    for _ in range(60):
        # Query over TCP: the image restarts once during its first start, and only
        # listens on TCP after that.
        if subprocess.run(["docker", "exec", DB_CONTAINER, "psql", "-U", "payments", "-h", "127.0.0.1",
                           "payments", "-tAc", "SELECT 1"], capture_output=True).returncode == 0:
            return
        time.sleep(1)
    raise RuntimeError("Postgres didn't start")


def main():
    global WORK
    ap = argparse.ArgumentParser(description="End-to-end regression test for the payment system.")
    ap.add_argument("--keep", action="store_true", help="keep logs, keys and outbox files")
    ap.add_argument("--no-build", action="store_true", help="don't run cargo build first")
    args = ap.parse_args()
    if not args.no_build:
        print("building...", flush=True)
        subprocess.run(["cargo", "build", "--workspace", "--locked", "--quiet"], cwd=REPO, check=True)
    WORK = tempfile.mkdtemp(prefix="paysys-regression-")
    print(f"starting Postgres ({DB_CONTAINER}) on port {DB_PORT}...", flush=True)
    start_db()
    try:
        outbox, _ = boot()
        routing_tests()
        A = accounts_tests()
        R, I = instruction_tests(A)
        settlement_file_tests(R, I, outbox)
        settlement_api_tests(R)
        web_tests(R)
        leak_tests(outbox)
    except Exception as e:  # report and stop, don't hang
        import traceback
        traceback.print_exc()
        check("suite ran to the end", False, repr(e))
    finally:
        for _, p, log in procs:
            p.kill()
            p.wait()
            log.close()
        subprocess.run(["docker", "stop", DB_CONTAINER], capture_output=True)
    total = len(results)
    failed = [r for r in results if not r[2]]
    print(f"\n{total - len(failed)}/{total} passed")
    by = {}
    for sec, _, ok, _ in results:
        by.setdefault(sec, [0, 0])
        by[sec][0 if ok else 1] += 1
    for sec, (p, f) in by.items():
        print(f"  {sec}: {p} passed" + (f", {f} FAILED" if f else ""))
    for sec, name, _, d in failed:
        print(f"FAILED [{sec}] {name}: {d}")
    if args.keep:
        with open(os.path.join(WORK, "results.json"), "w", encoding="utf-8") as f:
            json.dump(results, f, ensure_ascii=False, indent=1)
        print(f"logs, keys and outbox kept in {WORK}")
    else:
        shutil.rmtree(WORK, ignore_errors=True)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    main()
