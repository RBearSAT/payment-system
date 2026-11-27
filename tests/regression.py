"""End-to-end regression test for the whole payment system.

    python tests/regression.py            # build, run, clean up
    python tests/regression.py --keep     # keep the logs, keys and outbox files afterwards
    python tests/regression.py --no-build # use the debug binaries already built

It starts a throwaway stack: its own Postgres (a Docker container), the Broker, the
Payment, Transfer, Account, Settlement and Money apps, and fresh keys. Nothing touches
Compose or the Kubernetes cluster. It then exercises every account kind, every rail, the
instruction and account lifecycles, the Settlement API and files, the web pages, who may
call what (tokens, sign-in, cross-site forms), TLS (app -> Broker over HTTPS, Broker ->
Postgres with verify-full, Postgres refusing plain connections), and checks that full
account numbers never appear outside the transaction files.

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
import socket
import ssl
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
DB_URL = ""  # set in boot(): the Broker's own role (broker), TLS verified against our CA
ADMIN_URL = ""  # set in main(): the database admin (a superuser), for `broker migrate` only
BROKER_DB_PASSWORD = ""
# The same Postgres image Compose and Kubernetes run (pinned by digest in k8s/db.yaml).
PG_IMAGE = "postgres:17@sha256:223efeb196329b55b3b9a13db144956411dbc18e727e59f681c3e0aede6475cf"
CERTS = ""   # certgen output, set in main()
# Card expiry dates are relative to today (the Broker checks against the UTC date).
TODAY = datetime.datetime.now(datetime.timezone.utc).date()
FAR = TODAY.year + 4
LAST_MONTH = (TODAY.year, TODAY.month - 1) if TODAY.month > 1 else (TODAY.year - 1, 12)
P = dict(broker=18181, money=13100, payments=13101, transfers=13102, accounts=13103,
         settlement=13104, wrongkey=13105, othercak=13106, tlsapp=13107, tlshub=13108)
# Served over HTTPS (our CA), like every hop in Kubernetes: the Broker, and one web app.
TLS_PORTS = (P["broker"], P["tlsapp"])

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

WEB_AUTH = None  # "Basic …" for the web apps, set in boot()


def req(port, method, path, body=None, headers=None, form=None, raw=None, anon=False):
    """One HTTP request. Web apps get the sign-in unless `anon` or `headers` has its own."""
    h = dict(headers or {})
    if port != P["broker"] and not anon and "authorization" not in h:
        h["authorization"] = WEB_AUTH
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
    if port in TLS_PORTS:
        ctx = ssl.create_default_context(cafile=os.path.join(CERTS, "ca.crt"))
        c = http.client.HTTPSConnection("127.0.0.1", port, timeout=30, context=ctx)
    else:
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


TOKEN = None      # SETTLEMENT_TOKEN
APP_TOKEN = None  # the web apps' token


def broker(method, path, body=None, raw=None, auth=False, token=None, anon=False):
    """A Broker call with the web apps' token; `auth` = the Settlement token instead,
    `token` = that exact token, `anon` = none."""
    h = {}
    if not anon:
        h["authorization"] = f"Bearer {token or (TOKEN if auth else APP_TOKEN)}"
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
    """Cancel as a web app; record a bank result (completed / failed) as the Settlement app."""
    return broker("PATCH", f"/instructions/{iid}", {"status": status},
                  auth=status in ("completed", "failed"))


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

def certgen(folder):
    out = subprocess.run([os.path.join(BIN, "settlement-app" + EXE), "certgen", folder],
                         capture_output=True, text=True)
    if out.returncode != 0:
        raise RuntimeError(out.stderr)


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


def broker_migrate(password, url=None):
    e = dict(os.environ, DATABASE_URL=url or ADMIN_URL, BROKER_DB_PASSWORD=password, RUST_LOG="info")
    return subprocess.run([os.path.join(BIN, "broker" + EXE), "migrate"], env=e, capture_output=True,
                          text=True, encoding="utf-8", timeout=120)


def boot():
    global TOKEN, APP_TOKEN, WEB_AUTH, DB_URL, BROKER_DB_PASSWORD
    keys, other = keygen(), keygen()
    BROKER_DB_PASSWORD = keys["BROKER_DB_PASSWORD"]
    out = broker_migrate(BROKER_DB_PASSWORD)
    check("`broker migrate` (as the admin) applies the migrations and sets up the broker role",
          out.returncode == 0 and "role broker created" in out.stdout + out.stderr,
          (out.stdout + out.stderr)[-300:])
    DB_URL = ADMIN_URL.replace("postgres://payments:regress@", f"postgres://broker:{BROKER_DB_PASSWORD}@")
    TOKEN = keys["SETTLEMENT_TOKEN"]
    APP_TOKEN = keys["APP_TOKEN"]
    WEB_AUTH = "Basic " + base64.b64encode(f"admin:{keys['WEB_PASSWORD']}".encode()).decode()
    web = dict(WEB_PASSWORD=keys["WEB_PASSWORD"])
    outbox = os.path.join(WORK, "outbox")
    os.makedirs(outbox, exist_ok=True)
    os.makedirs(os.path.join(WORK, "outbox-wrong"), exist_ok=True)
    tls = dict(TLS_CERT=os.path.join(CERTS, "broker.crt"), TLS_KEY=os.path.join(CERTS, "broker.key"))
    ca = dict(BROKER_CA=os.path.join(CERTS, "ca.crt"))
    launch("broker", "broker", dict(DATABASE_URL=DB_URL, PORT=str(P["broker"]), **tls,
                                    SEAL_PUBLIC_KEY=keys["SEAL_PUBLIC_KEY"],
                                    FINGERPRINT_KEY=keys["FINGERPRINT_KEY"], SETTLEMENT_TOKEN=TOKEN,
                                    APP_TOKEN=APP_TOKEN))
    check("Broker starts as the broker role", wait_up(P["broker"]))
    burl = f"https://127.0.0.1:{P['broker']}"
    launch("settlement", "settlement-app", dict(BROKER_URL=burl, PORT=str(P["settlement"]),
                                                SEAL_PRIVATE_KEY=keys["SEAL_PRIVATE_KEY"],
                                                SETTLEMENT_TOKEN=TOKEN, OUTBOX_DIR=outbox, **web, **ca))
    launch("wrongkey", "settlement-app", dict(BROKER_URL=burl, PORT=str(P["wrongkey"]),
                                              SEAL_PRIVATE_KEY=other["SEAL_PRIVATE_KEY"],
                                              SETTLEMENT_TOKEN=TOKEN,
                                              OUTBOX_DIR=os.path.join(WORK, "outbox-wrong"), **web, **ca))
    for app in ("accounts", "payments", "transfers"):
        exe = {"accounts": "account-app", "payments": "payment-app", "transfers": "transfer-app"}[app]
        launch(app, exe, dict(BROKER_URL=burl, PORT=str(P[app]), APP_TOKEN=APP_TOKEN, **web, **ca))
    launch("money", "money-app", dict(
        BROKER_URL=burl, PORT=str(P["money"]), APP_TOKEN=APP_TOKEN, **web, **ca,
        PAYMENTS_INTERNAL_URL=f"http://127.0.0.1:{P['payments']}",
        TRANSFERS_INTERNAL_URL=f"http://127.0.0.1:{P['transfers']}",
        ACCOUNTS_INTERNAL_URL=f"http://127.0.0.1:{P['accounts']}",
        SETTLEMENT_INTERNAL_URL=f"http://127.0.0.1:{P['settlement']}"))
    launch("othercak", "payment-app", dict(BROKER_URL=burl, PORT=str(P["othercak"]), APP_TOKEN=APP_TOKEN,
                                           BROKER_CA=os.path.join(WORK, "other-certs", "ca.crt"), **web))
    # As in Kubernetes: an app serving HTTPS with its own certificate, and a Money hub that
    # checks it over HTTPS (all four cards point at it).
    launch("tlsapp", "payment-app", dict(BROKER_URL=burl, PORT=str(P["tlsapp"]), APP_TOKEN=APP_TOKEN, **web, **ca,
                                         TLS_CERT=os.path.join(CERTS, "payment-app.crt"),
                                         TLS_KEY=os.path.join(CERTS, "payment-app.key")))
    tls_app = f"https://127.0.0.1:{P['tlsapp']}"
    launch("tlshub", "money-app", dict(
        BROKER_URL=burl, PORT=str(P["tlshub"]), APP_TOKEN=APP_TOKEN, **web, **ca,
        **{f"{c}_INTERNAL_URL": tls_app for c in ("PAYMENTS", "TRANSFERS", "ACCOUNTS", "SETTLEMENT")}))
    for app in ("settlement", "wrongkey", "accounts", "payments", "transfers", "money", "othercak",
                "tlsapp", "tlshub"):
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
    s, _, _, _ = broker("GET", "/settlement", anon=True)
    check("no token (401)", s == 401)
    s, _, text, _ = broker("GET", "/settlement")
    check("the web apps' token isn't enough (403)", s == 403 and "Settlement app" in text, f"{s} {text[:120]}")
    s, _, _, _ = broker("GET", "/settlement", token="wrong-token-wrong-token-wrong-token")
    check("wrong token (401)", s == 401)
    s, _, _, _ = req(P["broker"], "GET", "/settlement", headers={"authorization": TOKEN})
    check("token without 'Bearer' (401)", s == 401)
    s, _, _, _ = broker("POST", "/settlement/batches", {"rail": "ach"}, anon=True)
    check("claim without token (401)", s == 401)
    s, _, _, _ = broker("POST", "/settlement/batches", {"rail": "ach"})
    check("claim with the web apps' token (403)", s == 403)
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
    s, _, text, _ = broker("PATCH", f"/instructions/{claimed_id}", {"status": "completed"})
    check("a web app can't record a bank result (403)", s == 403 and "Settlement app" in text, f"{s} {text[:120]}")
    s, _, _, _ = broker("PATCH", f"/instructions/{claimed_id}", {"status": "completed"}, anon=True)
    check("nor can a caller without a token (401)", s == 401)
    s, js, _, _ = set_status(claimed_id, "completed")
    check("complete once written (Settlement token)", s == 200 and js["status"] == "completed")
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

    # The less obvious ways in: a leading tab, leading spaces, a full-width "=".
    def neutral(cell):
        return cell.startswith("'") or not (cell[:1].isspace() or cell.lstrip()[:1] in "=+-@＝＋－＠")
    s, sly, _, _ = open_acct("\t=1+1", {"kind": "card", "card_number": "5200828282828210",
                                        "exp_month": 1, "exp_year": FAR}, "USD")
    PLAIN.add("5200828282828210")
    if check("an account named with a leading tab opens", s == 201, f"{s} {sly}"):
        for ref in ("  @SUM(A1)", "＝SUM(A1)"):
            instr("payment", 51, "USD", sly["account_ref"], R["Jane Doe"], ref)
        s, q = write_file("card")
        path, text = outbox_file(outbox, "card", int(q["written"]))
        rows = list(csv.DictReader(io.StringIO(text)))
        check("leading tabs, spaces and full-width signs are neutralised too",
              len(rows) == 2 and all(neutral(r["debtor_name"]) and neutral(r["reference"]) for r in rows),
              str([(r["debtor_name"], r["reference"]) for r in rows]))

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


def access_tests(R):
    start("Broker: who may call what")
    for path in ("/instructions", "/instructions/1", "/accounts", "/accounts/1", "/summary"):
        s, _, _, _ = broker("GET", path, anon=True)
        check(f"GET {path} without a token (401)", s == 401, str(s))
    s, _, _, _ = broker("GET", "/instructions", token="x" * 44)
    check("an unknown token (401)", s == 401)
    s, _, _, _ = req(P["broker"], "GET", "/instructions", headers={"authorization": f"Bearer{APP_TOKEN}"})
    check("'Bearer' without a space (401)", s == 401)
    for path in ("/health", "/health/db"):
        check(f"{path} stays open", broker("GET", path, anon=True)[0] == 200)
    s, js, _, _ = broker("GET", "/status", anon=True)
    check("/status without a token (401)", s == 401, str(s))
    check("... and says nothing about the Broker", "hostname" not in str(js) and "database" not in str(js), str(js))
    s, js, _, _ = broker("GET", "/status")
    check("/status with APP_TOKEN", s == 200 and js["database"]["connected"], str(s))
    s, js, _, _ = broker("GET", "/status", auth=True)
    check("/status with SETTLEMENT_TOKEN", s == 200 and js["database"]["connected"], str(s))
    s, js, _, _ = req(P["settlement"], "GET", "/status")
    check("the Settlement app's connectivity check reaches the Broker",
          s == 200 and js["broker"]["reachable"] and js["broker"]["status"]["database"]["connected"], str(js)[:200])
    s, _, _, _ = broker("POST", "/accounts", {"name": "Nobody", "details": {"kind": "us_bank"}}, anon=True)
    check("opening an account without a token (401)", s == 401)
    s, _, _, _ = broker("GET", "/accounts", auth=True)
    check("the Settlement token can't list accounts (403)", s == 403)
    s, _, _, _ = broker("GET", "/summary", auth=True)
    check("the Settlement token can't read the summary (403)", s == 403)
    s, _, _, _ = broker("POST", "/instructions", {"kind": "payment", "amount_minor": 5, "currency": "USD",
                                                   "debtor_account": R["Jane Doe"],
                                                   "creditor_account": R["Acme Supplies"],
                                                   "reference": "as-settlement"}, auth=True)
    check("the Settlement token can't create instructions (403)", s == 403)
    s, pend, _, _ = instr("payment", 77, "USD", R["Jane Doe"], R["Acme Supplies"], "access-cancel")
    s, _, _, _ = broker("PATCH", f"/instructions/{pend['id']}", {"status": "cancelled"}, auth=True)
    check("the Settlement token can't cancel (403)", s == 403)
    s, js, _, _ = broker("GET", f"/instructions/{pend['id']}", auth=True)
    check("but can read instructions", s == 200 and js["status"] == "pending")
    s, _, _, _ = broker("PATCH", f"/instructions/{pend['id']}", {"status": "cancelled"}, anon=True)
    check("cancel without a token (401)", s == 401)
    check("cancel with the web apps' token", set_status(pend["id"], "cancelled")[0] == 200)

    start("Web apps: sign-in")
    for app in ("money", "payments", "transfers", "accounts", "settlement"):
        s, _, _, _ = req(P[app], "GET", "/", anon=True)
        check(f"{app}: a page without signing in (401)", s == 401, str(s))
    c = http.client.HTTPConnection("127.0.0.1", P["payments"], timeout=30)
    c.request("GET", "/")
    r = c.getresponse()
    r.read()
    challenge = r.getheader("www-authenticate") or ""
    c.close()
    check("401 asks the browser to sign in", challenge.startswith("Basic realm="), challenge)
    wrong = "Basic " + base64.b64encode(b"admin:not-the-password-at-all").decode()
    check("wrong password (401)", req(P["payments"], "GET", "/", headers={"authorization": wrong})[0] == 401)
    wrong_user = "Basic " + base64.b64encode(f"root:{WEB_AUTH}".encode()).decode()
    check("wrong name (401)", req(P["payments"], "GET", "/", headers={"authorization": wrong_user})[0] == 401)
    for path in ("/connectivity", "/status", "/no-such-page"):
        s, _, _, _ = req(P["accounts"], "GET", path, anon=True)
        check(f"{path} needs signing in too (401)", s == 401, str(s))
    check("/health stays open (probes, the Money hub)", req(P["accounts"], "GET", "/health", anon=True)[0] == 200)
    check("the stylesheet stays open", req(P["accounts"], "GET", "/static/style.css", anon=True)[0] == 200)
    s, _, _, loc = req(P["payments"], "POST", "/payments", anon=True,
                       form={"amount": "1.00", "currency": "USD", "debtor_account": R["Jane Doe"],
                             "creditor_account": R["Acme Supplies"], "reference": "anon"})
    check("creating a payment without signing in (401)", s == 401, f"{s} {loc}")
    s, _, _, _ = req(P["settlement"], "POST", "/files", form={"rail": "card"}, anon=True)
    check("writing a file without signing in (401)", s == 401)

    start("Web apps: cross-site forms")
    pay = {"amount": "1.00", "currency": "USD", "debtor_account": R["Jane Doe"],
           "creditor_account": R["Acme Supplies"], "reference": "csrf"}
    before = len(broker("GET", "/instructions?status=pending&limit=200")[1])
    for label, h in [("Sec-Fetch-Site: cross-site", {"sec-fetch-site": "cross-site"}),
                     ("Sec-Fetch-Site: same-site (another app)", {"sec-fetch-site": "same-site"}),
                     ("Origin of another site", {"origin": "http://evil.example"}),
                     ("Origin of another app", {"origin": f"http://127.0.0.1:{P['transfers']}"}),
                     ("Origin: null", {"origin": "null"})]:
        h = dict(h, authorization=WEB_AUTH)
        s, _, _, _ = req(P["payments"], "POST", "/payments", form=pay, headers=h)
        check(f"{label}: refused (403)", s == 403, str(s))
    s, _, _, _ = req(P["settlement"], "POST", "/files", form={"rail": "card"},
                     headers={"sec-fetch-site": "cross-site", "authorization": WEB_AUTH})
    check("a cross-site 'write file' is refused (403)", s == 403)
    after = len(broker("GET", "/instructions?status=pending&limit=200")[1])
    check("nothing was created by the refused forms", before == after, f"{before} -> {after}")
    s, _, _, loc = req(P["payments"], "POST", "/payments", form=dict(pay, reference="same-origin"),
                       headers={"sec-fetch-site": "same-origin", "authorization": WEB_AUTH})
    check("the app's own form (Sec-Fetch-Site: same-origin) works", s == 303 and "created=" in loc, f"{s} {loc}")
    set_status(int(loc.split("created=")[1]), "cancelled")
    s, _, _, loc = req(P["payments"], "POST", "/payments", form=dict(pay, reference="same-origin-2"),
                       headers={"origin": f"http://127.0.0.1:{P['payments']}", "authorization": WEB_AUTH})
    check("the app's own form (matching Origin) works", s == 303 and "created=" in loc, f"{s} {loc}")
    set_status(int(loc.split("created=")[1]), "cancelled")
    s, _, page, _ = req(P["payments"], "GET", "/", headers={"sec-fetch-site": "cross-site",
                                                             "authorization": WEB_AUTH})
    check("following a link from another site still opens the page", s == 200)

    start("Bank results in the Settlement app")
    s, a, _, _ = instr("payment", 333, "USD", R["Amy Amex"], R["Jane Doe"], "bank-result")
    s, q = write_file("card")
    check("card file written for the bank-result check", "written" in q, str(q))
    s, _, page, _ = req(P["payments"], "GET", "/?status=submitted")
    check("Payments shows a submitted payment as awaiting the bank, without Complete / Fail",
          s == 200 and "Awaiting the bank" in page and 'value="completed"' not in page
          and 'value="failed"' not in page)
    s, _, _, _ = req(P["payments"], "POST", f"/payments/{a['id']}/status", form={"status": "completed"})
    check("Payments can't record a bank result (400), and it isn't recorded",
          s == 400 and broker("GET", f"/instructions/{a['id']}")[1]["status"] == "submitted", str(s))
    s, _, page, _ = req(P["settlement"], "GET", "/")
    check("Settlement lists it with Complete / Fail",
          s == 200 and f'action="/results/{a["id"]}"' in page and 'value="completed"' in page)
    s, _, _, loc = req(P["settlement"], "POST", f"/results/{a['id']}", form={"status": "cancelled"})
    check("a bank result can't be 'cancelled' (400)", s == 400, f"{s} {loc}")
    s, _, _, loc = req(P["settlement"], "POST", f"/results/{a['id']}", form={"status": "completed"},
                       headers={"sec-fetch-site": "cross-site", "authorization": WEB_AUTH})
    check("a cross-site bank result is refused (403)", s == 403)
    s, _, _, loc = req(P["settlement"], "POST", f"/results/{a['id']}", form={"status": "completed"})
    check("record Complete via the Settlement page", s == 303 and f"recorded={a['id']}" in loc, f"{s} {loc}")
    check("it's completed", broker("GET", f"/instructions/{a['id']}")[1]["status"] == "completed")
    s, _, page, _ = req(P["settlement"], "GET", loc)
    check("the page confirms it", f"Instruction #{a['id']} recorded as completed." in page)
    s, _, page, _ = req(P["settlement"], "POST", f"/results/{a['id']}", form={"status": "failed"})
    check("recording it again shows why it can't change", s == 200 and "already completed" in page, page[-300:])


def tls_tests():
    start("TLS")
    # The Broker only speaks HTTPS.
    try:
        c = http.client.HTTPConnection("127.0.0.1", P["broker"], timeout=10)
        c.request("GET", "/health")
        plain = c.getresponse().status
    except (OSError, http.client.HTTPException) as e:
        plain = type(e).__name__
    check("plain HTTP to the Broker gets no answer", plain != 200, str(plain))
    # Its certificate is only trusted through our CA.
    try:
        c = http.client.HTTPSConnection("127.0.0.1", P["broker"], timeout=10,
                                        context=ssl.create_default_context())
        c.request("GET", "/health")
        public = c.getresponse().status
    except ssl.SSLCertVerificationError:
        public = "verify failed"
    check("the Broker's certificate isn't trusted without our CA", public == "verify failed", str(public))
    ours = ssl.create_default_context(cafile=os.path.join(CERTS, "ca.crt"))
    try:
        with socket.create_connection(("127.0.0.1", P["broker"]), timeout=10) as raw:
            with ours.wrap_socket(raw, server_hostname="evil.example"):
                wrong_name = "connected"
    except ssl.SSLCertVerificationError:
        wrong_name = "verify failed"
    check("nor under a name it doesn't carry", wrong_name == "verify failed", wrong_name)
    s, js, _, _ = req(P["othercak"], "GET", "/status")
    check("an app that trusts another CA can't reach the Broker",
          s == 200 and js["broker"]["reachable"] is False and "certificate" in (js["broker"]["error"] or "").lower(),
          str(js and js["broker"]))
    s, js, _, _ = req(P["payments"], "GET", "/status")
    check("the apps reach it over HTTPS", s == 200 and js["broker"]["reachable"]
          and js["broker"]["url"].startswith("https://"), str(js and js["broker"]))
    # Postgres: the Broker's connections are TLS, and plain ones are refused.
    rows = psql("SELECT s.ssl FROM pg_stat_ssl s JOIN pg_stat_activity a USING (pid) "
                "WHERE a.client_addr IS NOT NULL AND a.datname = 'payments'").split()
    check("every Broker connection to Postgres uses TLS", rows and all(r == "t" for r in rows), str(rows))
    out = subprocess.run(["docker", "exec", "-e", "PGPASSWORD=regress", DB_CONTAINER, "psql",
                          "host=127.0.0.1 user=payments dbname=payments sslmode=disable", "-tAc", "SELECT 1"],
                         capture_output=True, text=True, encoding="utf-8")
    check("Postgres refuses a connection without TLS", out.returncode != 0 and "no encryption" in out.stderr,
          out.stderr.strip()[:160])
    out = subprocess.run(["docker", "exec", "-e", "PGPASSWORD=regress", DB_CONTAINER, "psql",
                          "host=127.0.0.1 user=payments dbname=payments sslmode=require", "-tAc",
                          "SELECT version FROM pg_stat_ssl WHERE pid = pg_backend_pid()"],
                         capture_output=True, text=True, encoding="utf-8")
    check("and takes one with TLS 1.2 or newer", out.returncode == 0 and out.stdout.strip() in ("TLSv1.2", "TLSv1.3"),
          out.stdout.strip() or out.stderr.strip()[:160])
    # The web apps' own HTTPS (Kubernetes: Traefik and the Money hub connect to them).
    try:
        c = http.client.HTTPConnection("127.0.0.1", P["tlsapp"], timeout=10)
        c.request("GET", "/health")
        plain = c.getresponse().status
    except (OSError, http.client.HTTPException) as e:
        plain = type(e).__name__
    check("an app with TLS_CERT gets no answer over plain HTTP", plain != 200, str(plain))
    s, _, page, _ = req(P["tlsapp"], "GET", "/")
    check("... and serves its pages over HTTPS, trusted through our CA", s == 200 and "<html" in page, str(s))
    names = {}
    for name in ("payment-app", "payment-app.payment-system.svc", "transfer-app"):
        try:
            with socket.create_connection(("127.0.0.1", P["tlsapp"]), timeout=10) as raw:
                with ours.wrap_socket(raw, server_hostname=name):
                    names[name] = "ok"
        except ssl.SSLCertVerificationError:
            names[name] = "verify failed"
    check("each app's certificate carries its own name, not another app's",
          names == {"payment-app": "ok", "payment-app.payment-system.svc": "ok", "transfer-app": "verify failed"},
          str(names))
    s, _, page, _ = req(P["tlshub"], "GET", "/")
    check("the Money hub checks the apps' /health over HTTPS",
          s == 200 and page.count("Up ·") == 4 and "Not responding" not in page,
          f"{page.count('Up ·')} up")
    hub_env = dict(os.environ, BROKER_URL=f"https://127.0.0.1:{P['broker']}", PORT="13198", APP_TOKEN=APP_TOKEN,
                   WEB_PASSWORD="x" * 20, BROKER_CA=os.path.join(CERTS, "ca.crt"),
                   PAYMENTS_INTERNAL_URL=f"https://127.0.0.1:{P['tlsapp']}",
                   TRANSFERS_INTERNAL_URL=f"http://127.0.0.1:{P['transfers']}",
                   ACCOUNTS_INTERNAL_URL=f"http://127.0.0.1:{P['accounts']}",
                   SETTLEMENT_INTERNAL_URL=f"http://127.0.0.1:{P['settlement']}")
    out = subprocess.run([os.path.join(BIN, "money-app" + EXE)], env=hub_env, capture_output=True, text=True,
                         timeout=30)
    check("a hub with some https and some http app URLs refuses to start",
          out.returncode != 0 and "INTERNAL_URL" in (out.stdout + out.stderr), (out.stdout + out.stderr)[-200:])

    # A client that never finishes its request headers ("slowloris") is cut off after the
    # header timeout (10 s), on plain HTTP and on HTTPS. Both run at once.
    def slow_client(port, tls, out):
        started = time.monotonic()
        try:
            raw = socket.create_connection(("127.0.0.1", port), timeout=25)
            s = ours.wrap_socket(raw, server_hostname="127.0.0.1") if tls else raw
            s.sendall(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Slow: ")
            reply = s.recv(64)
            out[port] = ("closed" if reply == b"" or reply.startswith(b"HTTP/1.1 408") else repr(reply[:20]),
                         time.monotonic() - started)
        except socket.timeout:
            out[port] = ("still open after 25 s", time.monotonic() - started)
        except OSError as e:
            out[port] = (f"closed ({type(e).__name__})", time.monotonic() - started)
    slow = {}
    threads = [threading.Thread(target=slow_client, args=(P["accounts"], False, slow)),
               threading.Thread(target=slow_client, args=(P["broker"], True, slow))]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    for port, label in ((P["accounts"], "a web app"), (P["broker"], "the Broker (HTTPS)")):
        what, secs = slow[port]
        check(f"{label} drops a client that never finishes its headers (~10 s)",
              what.startswith("closed") and 8 <= secs <= 20, f"{what} after {secs:.1f} s")
    c = http.client.HTTPConnection("127.0.0.1", P["accounts"], timeout=10)
    c.request("GET", "/health")
    hsts = c.getresponse().getheader("strict-transport-security") or ""
    check("the web apps tell browsers to use only HTTPS (HSTS)", hsts.startswith("max-age="), repr(hsts))

    # A web app told to use HTTPS without a CA won't start.
    e = dict(os.environ, BROKER_URL=f"https://127.0.0.1:{P['broker']}", PORT="13199", APP_TOKEN=APP_TOKEN,
             WEB_PASSWORD="x" * 20)
    e.pop("BROKER_CA", None)
    out = subprocess.run([os.path.join(BIN, "payment-app" + EXE)], env=e, capture_output=True, text=True, timeout=30)
    check("an app with an https Broker URL but no BROKER_CA refuses to start",
          out.returncode != 0 and "BROKER_CA" in (out.stdout + out.stderr), (out.stdout + out.stderr)[-200:])


def database_tests(keys):
    start("Database privileges")
    out = broker_migrate(BROKER_DB_PASSWORD)
    check("`broker migrate` can run again (the role is updated, nothing re-applied)",
          out.returncode == 0 and "role broker updated" in out.stdout + out.stderr, (out.stdout + out.stderr)[-200:])
    users = set(psql("SELECT DISTINCT usename FROM pg_stat_activity "
                     "WHERE client_addr IS NOT NULL AND datname = 'payments'").split())
    check("all the Broker's connections are the broker role", users == {"broker"}, str(users))

    def as_broker(sql):
        return subprocess.run(["docker", "exec", "-e", f"PGPASSWORD={BROKER_DB_PASSWORD}", DB_CONTAINER, "psql",
                               "host=127.0.0.1 user=broker dbname=payments sslmode=require",
                               "-v", "ON_ERROR_STOP=1", "-tAc", sql],
                              capture_output=True, text=True, encoding="utf-8")
    out = as_broker("SELECT rolsuper, rolcreaterole, rolcreatedb FROM pg_roles WHERE rolname = current_user")
    check("the broker role has no admin attributes", out.returncode == 0 and out.stdout.strip() == "f|f|f",
          out.stdout.strip() or out.stderr.strip())
    out = as_broker("SELECT count(*) FROM accounts")
    check("... and can read its tables", out.returncode == 0 and out.stdout.strip().isdigit(), out.stderr.strip())
    for label, sql in (
            ("delete rows", "DELETE FROM accounts WHERE false"),
            ("create a table", "CREATE TABLE intruder (i int)"),
            ("change a table", "ALTER TABLE accounts ADD COLUMN intruder int"),
            ("drop a table", "DROP TABLE settlement_batches"),
            ("rewrite the migration history", "UPDATE _sqlx_migrations SET success = success WHERE false"),
            ("run a program on the server (COPY ... PROGRAM)", "COPY (SELECT 1) TO PROGRAM 'true'"),
            ("read a server file", "SELECT pg_read_file('/etc/passwd')"),
            ("read the password hashes", "SELECT rolpassword FROM pg_authid"),
            ("create a role", "CREATE ROLE intruder"),
            ("create a database", "CREATE DATABASE intruder")):
        out = as_broker(sql)
        check(f"the broker role can't {label}", out.returncode != 0 and (
            "permission denied" in out.stderr or "must be" in out.stderr), (out.stdout + out.stderr).strip()[:160])
    # The Broker won't run with more rights than it needs.
    e = dict(os.environ, DATABASE_URL=ADMIN_URL, PORT="13197", SEAL_PUBLIC_KEY=keys["SEAL_PUBLIC_KEY"],
             FINGERPRINT_KEY=keys["FINGERPRINT_KEY"], SETTLEMENT_TOKEN=TOKEN, APP_TOKEN=APP_TOKEN)
    out = subprocess.run([os.path.join(BIN, "broker" + EXE)], env=e, capture_output=True, text=True,
                         encoding="utf-8", timeout=60)
    check("the Broker refuses to start as the database admin",
          out.returncode != 0 and "administer" in out.stdout + out.stderr, (out.stdout + out.stderr)[-200:])
    out = broker_migrate("short/pass")
    check("`broker migrate` refuses an unsafe password",
          out.returncode != 0 and "BROKER_DB_PASSWORD" in out.stdout + out.stderr, (out.stdout + out.stderr)[-200:])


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
    # Postgres with TLS, started the way Compose and Kubernetes start it.
    pg = os.path.join(REPO, "k8s", "postgres")
    subprocess.run(["docker", "run", "-d", "--rm", "--name", DB_CONTAINER, "-e", "POSTGRES_USER=payments",
                    "-e", "POSTGRES_PASSWORD=regress", "-e", "POSTGRES_DB=payments",
                    "-v", f"{os.path.join(CERTS, 'db.crt')}:/certs/db.crt:ro",
                    "-v", f"{os.path.join(CERTS, 'db.key')}:/certs/db.key:ro",
                    "-v", f"{pg}:/etc/postgresql-custom:ro",
                    "--entrypoint", "sh",
                    "-p", f"{DB_PORT}:5432", PG_IMAGE, "/etc/postgresql-custom/start-postgres.sh"],
                   check=True, stdout=subprocess.DEVNULL)
    for _ in range(60):
        # Query over TCP (with TLS and the password: that's all pg_hba.conf allows): the
        # image restarts once during its first start, and only listens on TCP after that.
        if subprocess.run(["docker", "exec", "-e", "PGPASSWORD=regress", DB_CONTAINER, "psql",
                           "host=127.0.0.1 user=payments dbname=payments sslmode=require",
                           "-tAc", "SELECT 1"], capture_output=True).returncode == 0:
            return
        time.sleep(1)
    raise RuntimeError("Postgres didn't start")


def main():
    global WORK, CERTS, ADMIN_URL
    ap = argparse.ArgumentParser(description="End-to-end regression test for the payment system.")
    ap.add_argument("--keep", action="store_true", help="keep logs, keys and outbox files")
    ap.add_argument("--no-build", action="store_true", help="don't run cargo build first")
    args = ap.parse_args()
    if not args.no_build:
        print("building...", flush=True)
        subprocess.run(["cargo", "build", "--workspace", "--locked", "--quiet"], cwd=REPO, check=True)
    WORK = tempfile.mkdtemp(prefix="paysys-regression-")
    CERTS = os.path.join(WORK, "certs")
    certgen(CERTS)
    certgen(os.path.join(WORK, "other-certs"))  # a second CA, which must not be trusted
    ca_url = urllib.parse.quote(os.path.join(CERTS, "ca.crt").replace(os.sep, "/"), safe="/:")
    ADMIN_URL = (f"postgres://payments:regress@localhost:{DB_PORT}/payments"
                 f"?sslmode=verify-full&sslrootcert={ca_url}")
    print(f"starting Postgres ({DB_CONTAINER}) on port {DB_PORT}...", flush=True)
    start_db()
    try:
        outbox, keys = boot()
        A = accounts_tests()
        R, I = instruction_tests(A)
        settlement_file_tests(R, I, outbox)
        settlement_api_tests(R)
        access_tests(R)
        tls_tests()
        database_tests(keys)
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
