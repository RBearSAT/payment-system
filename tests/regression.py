"""End-to-end regression test for the whole payment system.

    python tests/regression.py            # build, run, clean up
    python tests/regression.py --keep     # keep the logs, keys and outbox files afterwards
    python tests/regression.py --no-build # use the debug binaries already built
    python tests/regression.py --only billers,web  # just those areas (and what they need)

It starts a throwaway stack: its own Postgres (a Docker container), the Broker, Identity,
the Bank, the Payment, Transfer, Disbursement, Bill payment, Account, External account,
Settlement and Money apps, and fresh keys. Nothing touches Compose or the Kubernetes
cluster. It then exercises every account family (ACC-, EXT-, BIL-) and kind, every rail,
the instruction and account lifecycles, the Settlement API and files, the migration of
old accounts to EXT- (and their re-sealing), the web pages, who may call what (tokens,
sessions, cross-site forms), the Bank's routing, TLS
(app -> Broker over HTTPS, Broker -> Postgres with verify-full, Postgres refusing plain
connections), and checks that full account numbers never appear outside the transaction
files.

Needs Python 3.9+ (standard library only), Docker and cargo. Exits 0 when every check
passes. Ports: Postgres on $REGRESSION_DB_PORT (55433), the services on 18181-18182 and
13100-13116.
"""

import argparse
import base64
import secrets
import csv
import datetime
import hashlib
import hmac
import html
import http.client
import http.server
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
import tomllib
import urllib.parse
import uuid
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
# The same Postgres image Compose and Kubernetes run: read from k8s/db.yaml, so it can't
# drift (tests/check_image_pins.py checks the other copies agree with it).
PG_IMAGE = re.search(r"image:\s*(postgres:\S+@sha256:[0-9a-f]{64})",
                     open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "k8s", "db.yaml"),
                          encoding="utf-8").read()).group(1)
CERTS = ""   # certgen output, set in main()
# Card expiry dates are relative to today (the Broker checks against the UTC date).
TODAY = datetime.datetime.now(datetime.timezone.utc).date()
# The Bank's today when --today fixes it (PAYSYS_TODAY, honoured by debug builds only):
# payment dates and windows follow it; clocks (sessions, quotes, card expiry) don't.
FIXED_TODAY = None
FAR = TODAY.year + 4
P = dict(broker=18181, money=13100, instructions=13101, accounts=13103,
         settlement=13104, wrongkey=13105, othercak=13106, tlsapp=13107, tlshub=13108, bank=13109,
         identity=13110, identity2=13111, noident=13112, external=13113, disbursements=13114,
         billpay=13115, settlement2=13116, correspondent=13117, wrongbic=13118, broker2=18182,
         frontend=13119)
# Where each component lives on the Bank: tests give paths relative to it ("/transfers"),
# and req() puts them under it ("/money/transfers/transfers").
BASES = dict(money="/money", instructions="/money/transfers", accounts="/accounts",
             settlement="/money/settlement", wrongkey="/money/settlement", othercak="/money/transfers",
             tlsapp="/money/transfers", tlshub="/money", noident="/money/transfers", external="/accounts/external",
             disbursements="/money/disbursements", billpay="/money/bill-payments",
             settlement2="/money/settlement", wrongbic="/money/settlement")
BASE_OF = {P[k]: v for k, v in BASES.items()}
# Served over HTTPS (our CA), like every hop in Kubernetes: the Broker, one web app, and
# the mock correspondent bank.
TLS_PORTS = (P["broker"], P["broker2"], P["tlsapp"], P["correspondent"])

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

WEB_AUTH = None  # "Basic alice:…": alice's name and password; set in boot()
BOB_AUTH = None  # the same, for bob (role user)
BOB_PW = None  # bob's password
USER_PW = {}  # name -> password, for signing the tests' people in at Identity
_ID_TOKENS = {}  # name -> (session, identity token, when it was fetched)
SESSION = None  # alice's session token, from signing in at Identity in boot()


def under(port, path):
    """`path` under the component's base, unless it's the open /health."""
    base = BASE_OF[port]
    if path == "/health":
        return path
    if path == "/":
        return base
    if path.startswith("/?"):
        return base + path[1:]
    return base + path


def credentials(auth):
    name, pw = base64.b64decode(auth.split()[1]).decode().split(":", 1)
    return name, pw


def req(port, method, path, body=None, headers=None, form=None, raw=None, anon=False, exact=False):
    """One HTTP request. A component's `path` is relative to its base (unless `exact`),
    and it's sent with alice's session unless `anon` or `headers` has its own cookie.
    `headers` may name someone with "authorization: Basic name:password" instead: they
    sign in at Identity first, and the request carries their fresh session (or none, if
    the sign-in was refused)."""
    h = dict(headers or {})
    if port in BASE_OF:
        if not exact:
            path = under(port, path)
        auth = h.pop("authorization", None)
        if not anon and "cookie" not in h:
            if auth is None or auth == WEB_AUTH:
                token = SESSION
            else:
                token = session_for(*credentials(auth))
            if token:
                h["cookie"] = f"__Host-session={token}"
    elif port == P["bank"] and not anon and "cookie" not in h:
        h["cookie"] = f"__Host-session={SESSION}"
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
    LAST_HEADERS.clear()
    LAST_HEADERS.update({k.lower(): v for k, v in r.getheaders()})
    c.close()
    try:
        js = json.loads(text)
    except ValueError:
        js = None
    return r.status, js, text, loc


# The last response's headers, lower-cased.
LAST_HEADERS = {}
TOKEN = None      # SETTLEMENT_TOKEN
# The main Settlement app finishes batches claimed this long; tests backdate the ones
# they leave claimed past it, so nothing else a test claims is touched.
RECOVER_MINUTES = 600
APP_TOKEN = None  # the web apps' token
CORRESPONDENT_TOKEN = ""  # the Broker's and Settlement's, for the mock: from keygen in boot()
SEAL_PRIVATE_KEY = ""  # the Settlement app's, to open sealed outbox files: from keygen in boot()
RECEIVED = ""  # where the mock correspondent keeps a copy of each file it takes
MOCK_STATE = ""  # where it keeps what it has taken (MOCK_STATE_DIR), across a restart
LAUNCHED = {}  # name -> (exe, env), to start a service again


def identity_token(name):
    """An identity token for `name`, as a component gets one: signed in at Identity (the
    session is kept), then the session checked. Tokens last a minute: a fresh one every
    30 s. None if they can't sign in."""
    now = time.monotonic()
    session, token, at = _ID_TOKENS.get(name, (None, None, 0.0))
    if token and now - at < 30:
        return token
    for _ in range(2):
        if session is None:
            if name not in USER_PW:
                return None
            session = session_for(name, USER_PW[name])
            if session is None:
                return None
        s, _, text = ident("POST", "/internal/sessions/validate", body={"session": session},
                           headers={"authorization": f"Bearer {IKEYS['SESSION_CHECK_TOKEN']}"})
        if s == 200:
            token = json.loads(text)["token"]
            _ID_TOKENS[name] = (session, token, now)
            return token
        session = None  # ended meanwhile: sign in again
    return None


INSTRUCTION_CREATE = re.compile(r"/v1/(payments|transfers|disbursements|bill-payments|instructions)")


def books_due(iid):
    """Book transfer `iid` is posted on its date: make that today, and wait for the Broker
    (BOOK_POST_SECONDS=1) to post it."""
    psql(f"UPDATE payment_instructions SET payment_date = {bank_today_sql()}, "
         f"sends_on = {bank_today_sql()} WHERE id = {int(iid)} AND status = 'pending'")
    for _ in range(80):
        if psql(f"SELECT status FROM payment_instructions WHERE id = {int(iid)}") != "pending":
            return
        time.sleep(0.1)


def broker(method, path, body=None, raw=None, auth=False, token=None, anon=False, user=...,
           headers=None, port=None):
    """A Broker call with the web apps' token; `auth` = the Settlement token instead,
    `token` = that exact token, `anon` = none. `user` is the person it's made for (their
    identity token from Identity, as a component sends it), None for no one: by default
    regress-bot (a user), or with `auth` alice, an admin (only admins settle). `port`
    picks another Broker (the legacy one)."""
    if user is ...:
        user = "alice" if auth else "regress-bot"
    h = dict(headers or {})
    # Every create needs an Idempotency-Key: a fresh one unless the test gives its own
    # (None leaves it out).
    if method == "POST" and INSTRUCTION_CREATE.fullmatch(path.split("?")[0]):
        if "idempotency-key" not in h:
            h["idempotency-key"] = secrets.token_hex(16)
        elif h["idempotency-key"] is None:
            del h["idempotency-key"]
    if not anon:
        h["authorization"] = f"Bearer {token or (TOKEN if auth else APP_TOKEN)}"
    if user is not None:
        t = identity_token(user)
        if t:
            h["x-identity-token"] = t
    out = req(port or P["broker"], method, path, body=body, raw=raw, headers=h)
    # A book transfer is posted on its date; one made without a date, the earliest (the
    # next weekday), is posted at once here, as most tests expect of money that stays at
    # the Bank (payment_date_tests checks the waiting).
    if (method == "POST" and INSTRUCTION_CREATE.fullmatch(path.split("?")[0]) and out[0] == 201
            and isinstance(out[1], dict) and out[1].get("rail") == "book" and out[1].get("status") == "pending"
            and not (isinstance(body, dict) and body.get("payment_date")) and not port):
        books_due(out[1]["id"])
        again = req(P["broker"], "GET", f"/v1/transactions/{out[1]['id']}", headers=h)
        out = (out[0], again[1], out[2], out[3])
    # A new deposit starts at $0 in the ledger, and a new card owes nothing: the tests fund
    # each deposit they open (an admin's cash deposit) and charge each card up to its limit,
    # so payments from the one and to the other aren't refused, unless told not to.
    if (FUND_NEW_DEPOSITS and method == "POST" and path == "/v1/bank-accounts"
            and out[0] == 201 and out[1].get("kind") in ("deposit", "credit_card")):
        a = out[1]
        if a["kind"] == "deposit":
            what, body = "deposits", {"amount_minor": FUND_MINOR, "memo": "regression funding"}
        else:
            what, body = "charges", {"amount_minor": min(a["details"]["credit_limit_minor"], FUND_MINOR),
                                     "merchant": "regression funding"}
        f = req(port or P["broker"], "POST", f"/v1/bank-accounts/{a['id']}/{what}", body=body,
                headers={"authorization": f"Bearer {APP_TOKEN}",
                         "x-identity-token": identity_token("alice")})
        assert f[0] == 200, f"funding {a['account_ref']}: {f[0]} {f[2]}"
    return out


def fund_big(account_ref, minor):
    """More than a cash deposit may be (for the rails' edge amounts): straight into the
    ledger, balanced against GL:cash."""
    psql("WITH e AS (INSERT INTO ledger_entries (kind, actor, memo) VALUES ('cash_deposit', 'regression', "
         f"'edge amounts') RETURNING id) INSERT INTO ledger_lines (entry_id, account, currency, amount_minor) "
         f"SELECT id, '{account_ref}', 'USD', {minor} FROM e UNION ALL SELECT id, 'GL:cash', 'USD', -{minor} FROM e")


# Each new deposit gets this much (the most one cash deposit may be: $1,000,000.00).
FUND_NEW_DEPOSITS = True
FUND_MINOR = 100_000_000


# Each family's collection at the Broker, by reference prefix.
FAMILY_PATH = {"ACC": "/v1/bank-accounts", "EXT": "/v1/external-accounts", "BIL": "/v1/billing-accounts"}


def open_ext(name, details, currency=None):
    """Open an external (EXT-) account."""
    b = {"name": name, "details": details}
    if currency:
        b["currency"] = currency
    return broker("POST", "/v1/external-accounts", b)


def open_bank(name, details, port=None):
    """Open one of the Bank's own (ACC-) accounts: a deposit or a credit card, for
    regress-bot (only admins open them: alice does)."""
    return broker("POST", "/v1/bank-accounts", {"name": name, "details": details, "owner": "regress-bot"},
                  port=port, user="alice")


def addr(line1, city="Springfield", state="IL", postal_code="62701"):
    """A mailing address, as the biller directory takes it."""
    return {"line1": line1, "city": city, "state": state, "postal_code": postal_code}


def add_biller(name, category, address, bank=None, user="regress-bot"):
    """Add a biller to the directory: paid by check, or by ACH with `bank` (admins)."""
    b = {"name": name, "category": category, "address": address}
    if bank:
        b["bank"] = bank
    return broker("POST", "/v1/billers", b, user=user)


def open_bill(biller_id, customer_number, nickname=None, user="regress-bot"):
    """Add a bill (BIL-): one's account with a biller from the directory."""
    b = {"biller_id": biller_id, "customer_number": customer_number}
    if nickname is not None:
        b["nickname"] = nickname
    return broker("POST", "/v1/billing-accounts", b, user=user)


# The billers in the directory, by name (the regression adds its own).
B = {}


def kind_path(kind):
    """An instruction kind's own collection: `bill_payment` -> `/v1/bill-payments`."""
    return "/v1/" + kind.replace("_", "-") + "s"


def instr(kind, amount, cur, d, c, ref="regression", port=None, quote=None, user="regress-bot"):
    """Create one at its kind's own path (`/v1/payments`, ...), with a quote's id if given."""
    body = {"amount_minor": amount, "currency": cur, "debtor_account": d, "creditor_account": c,
            "reference": ref}
    if quote:
        body["fx_quote_id"] = quote
    if kind == "disbursement" and user == "regress-bot":
        user = "alice"  # only admins make disbursements
    return broker("POST", kind_path(kind), body, port=port, user=user)


def quote(d, c, send=None, receive=None, user="regress-bot"):
    """Ask the Broker for a quote: send `send` USD cents, or have `receive` arrive."""
    body = {"debtor_account": d, "creditor_account": c}
    if send is not None:
        body["send_amount_minor"] = send
    if receive is not None:
        body["receive_amount_minor"] = receive
    return broker("POST", "/v1/fx/quotes", body, user=user)


def fx_instr(kind, amount, cur, d, c, ref="regression"):
    """A payment abroad: quote it for `amount` received, then make it with that quote."""
    user = "alice" if kind == "disbursement" else "regress-bot"  # only admins make disbursements
    s, q, text, h = quote(d, c, receive=amount, user=user)
    if s != 201:
        return s, q, text, h
    return instr(kind, amount, cur, d, c, ref, quote=q["id"], user=user)


def not_sent_yet(iid):
    """Pending instruction `iid`, made for the earliest date (its window opens at once, so
    it's due in the next file), as if dated a day later: it can still be cancelled or
    changed (cancel_change_tests checks the real rule)."""
    psql("UPDATE payment_instructions SET payment_date = payment_date + 1, sends_on = "
         f"GREATEST(sends_on, {bank_today_sql()} + 1) "
         f"WHERE id = {int(iid)} AND status = 'pending'")


def set_status(iid, status, keep_window=False):
    """Cancel at the instruction's own path as a web app; anything else goes to the bank-result
    endpoint as the Settlement app (only completed / failed are accepted there)."""
    if status == "cancelled":
        s, js, text, loc = broker("GET", f"/v1/transactions/{iid}")
        if s != 200:
            return s, js, text, loc
        # Most tests make payments for the earliest date: one they tidy away is cancelled
        # as if it had been dated a day later.
        if js["status"] == "pending" and not keep_window:
            not_sent_yet(iid)
        return broker("POST", f"{kind_path(js['kind'])}/{iid}/cancel")
    return broker("POST", f"/v1/transactions/{iid}/result", {"status": status}, auth=True, user="alice")


def acct_path(account):
    """An account's own path: `/v1/external-accounts/7`."""
    return f"{FAMILY_PATH[account['account_ref'][:3]]}/{account['id']}"


def acct_status(account, status, user="alice"):
    """Freeze, unfreeze or close: an admin's job (alice), unless `user` says otherwise."""
    return broker("PATCH", acct_path(account), {"status": status}, user=user)


def psql(sql):
    out = subprocess.run(["docker", "exec", DB_CONTAINER, "psql", "-U", "payments", "payments",
                          "-tAc", sql], capture_output=True, text=True, encoding="utf-8")
    if out.returncode != 0:
        raise RuntimeError(out.stderr)
    return out.stdout.strip()


def write_file(rail, port=None):
    """Write `rail`'s file through the Settlement app's API, as its page does. Returns
    (status, what happened as {"written"|"failed"|"unsure": batch id, "empty": rail,
    "skipped": n}), the keys the page's redirect used to carry."""
    s, js, _, _ = req(port or P["settlement"], "POST", "/api/files", body={"rail": rail})
    if s != 200:
        return s, {}
    m, b = js["message"], js["batch_id"]
    if m.startswith("Nothing to send"):
        q = {"empty": rail}
    elif "couldn't be written" in m:
        q = {"failed": b}
    elif "isn't known" in m:
        q = {"unsure": b}
    else:
        q = {"written": b}
    left = re.search(r"(\d+) instructions? (?:was|were) left out", m)
    q["skipped"] = left.group(1) if left else "0"
    return 303, q


def open_sealed(path):
    """An outbox file's plain contents, opened as an operator would: `settlement-app open-file`."""
    out = subprocess.run([os.path.join(BIN, "settlement-app" + EXE), "open-file", path], capture_output=True,
                         env={**os.environ, "SEAL_PRIVATE_KEY": SEAL_PRIVATE_KEY})
    if out.returncode != 0:
        raise RuntimeError(out.stderr.decode(errors="replace"))
    return out.stdout.decode("utf-8")


def outbox_file(root, rail, batch_id):
    """A batch's file: (path, plain text). Files abroad are deleted from the outbox once the
    correspondent has them, so those are read from the mock's copy (`MOCK_RECEIVED_DIR`)."""
    prefix = f"{rail}-{batch_id:06d}-"
    for d in (os.path.join(root, rail), os.path.join(RECEIVED, rail)):
        if not os.path.isdir(d):
            continue
        for f in os.listdir(d):
            if f.startswith(prefix):
                p = os.path.join(d, f)
                if f.endswith(".sealed"):
                    return p, open_sealed(p)
                return p, open(p, encoding="utf-8").read()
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


def launch(name, exe, env, mode="w"):
    e = dict(os.environ)
    e.update(env)
    e["RUST_LOG"] = "info"
    LAUNCHED[name] = (exe, env)
    log = open(os.path.join(WORK, f"{name}.log"), mode, encoding="utf-8")
    p = subprocess.Popen([os.path.join(BIN, exe + EXE)], env=e, stdout=log, stderr=subprocess.STDOUT)
    procs.append((name, p, log))


def restart(name):
    """Stop a service and start it again as it was (its log carries on)."""
    i = next(i for i, (n, _, _) in enumerate(procs) if n == name)
    _, p, log = procs.pop(i)
    p.kill()
    p.wait()
    log.close()
    exe, env = LAUNCHED[name]
    launch(name, exe, env, mode="a")


def wait_up(port):
    for _ in range(90):
        try:
            if req(port, "GET", "/health")[0] == 200:
                return True
        except OSError:
            pass
        time.sleep(1)
    return False


def add_user(name, password, role="user"):
    """Add a user at Identity, as alice (an admin) through its API; True if added."""
    s, _, text = ident("POST", "/identity/api/users", cookie=SESSION,
                       body={"name": name, "role": role, "password": password, "confirm_password": password})
    if s == 200:
        USER_PW[name] = password
        return True
    return False


# A user as an older Broker kept them, for Identity to copy (the hash is never checked).
LEGACY_USER = ("dana", "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ$aGFzaGhhc2hoYXNoaGFzaA")


def http_get_raw(port, path, headers):
    """A GET that also returns the response headers (lower-cased): (status, headers, text)."""
    c = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
    c.request("GET", path, headers=headers)
    r = c.getresponse()
    out = r.status, {k.lower(): v for k, v in r.getheaders()}, r.read().decode("utf-8", "replace")
    c.close()
    return out


def basic(name, password):
    return "Basic " + base64.b64encode(f"{name}:{password}".encode()).decode()


def broker_migrate(password, url=None, owner=None):
    """`broker migrate`; `owner` = EXISTING_DATA_OWNER, who gets accounts from before owners."""
    e = dict(os.environ, DATABASE_URL=url or ADMIN_URL, BROKER_DB_PASSWORD=password, RUST_LOG="info")
    e.pop("EXISTING_DATA_OWNER", None)
    if owner is not None:
        e["EXISTING_DATA_OWNER"] = owner
    return subprocess.run([os.path.join(BIN, "broker" + EXE), "migrate"], env=e, capture_output=True,
                          text=True, encoding="utf-8", timeout=120)


def bank_functions():
    """The Bank's function list for this test: the components on their local ports."""
    out = []
    for name, prefix, app, card, summary, old in (
            ("Identity", "/identity", "identity", True, None, ["users.localhost"]),
            ("Account Management", "/accounts", "accounts", True, "/accounts/summary.json", ["accounts.localhost"]),
            ("Funds Transfer", "/money/transfers", "instructions", True, None,
             ["payments.localhost", "transfers.localhost"]),
            ("Bill Payment", "/money/bill-payments", "billpay", True, None, None),
            ("Money", "/money", "money", True, "/money/summary.json", ["money.localhost"]),
            ("Disbursements", "/money/disbursements", "disbursements", False, None, None),
            ("External accounts", "/accounts/external", "external", False, None, None),
            ("Settlement", "/money/settlement", "settlement", False, None, ["settlement.localhost"])):
        out.append(f'[[function]]\nname = "{name}"\nprefix = "{prefix}"\nurl = "http://127.0.0.1:{P[app]}"\n'
                   f'card = {"true" if card else "false"}\n'
                   + (f'old_hosts = {json.dumps(old)}\n' if old else "")
                   + ('old_prefixes = ["/money/payments", "/money/instructions"]\n' if app == "instructions" else "")
                   + ('old_prefixes = ["/money/accounts"]\n' if app == "external" else "")
                   # Money is admins' only.
                   + ('role = "admin"\n' if app == "money" else "")
                   + (f'summary = "{summary}"\n' if summary else "")
                   # Only Identity's answers may set cookies (the session).
                   + ("sets_cookies = true\n" if app == "identity" else "")
                   # One function with links, for /api/shell to pass on.
                   + ('links = [{ label = "Activity", href = "/money/activity" }]\n' if app == "money" else "")
                   + "\n")
    # The frontend draws every page: the same list as Compose's, its shell from a stand-in
    # (serve_frontend) the tests can tell apart.
    with open(os.path.join(REPO, "services", "bank", "functions.compose.toml"), "rb") as f:
        pages = tomllib.load(f)["web"]["pages"]
    out.append(f'[web]\nurl = "http://127.0.0.1:{P["frontend"]}"\npages = {json.dumps(pages)}\n')
    return "".join(out)


# In the stand-in frontend's page shell: what tells it apart.
SHELL_MARK = 'id="regression-shell"'


def serve_frontend():
    """A stand-in for the frontend's nginx: /index.html is the page shell, /assets/… a file."""
    class Shell(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path == "/index.html":
                body, kind = f'<!doctype html><title>Bank</title><div {SHELL_MARK}></div>', "text/html"
            elif self.path.startswith("/assets/"):
                body, kind = "/* an asset */", "text/css"
            else:
                self.send_error(404)
                return
            data = body.encode()
            self.send_response(200)
            self.send_header("content-type", kind)
            self.send_header("content-length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def log_message(self, *args):
            pass

    srv = http.server.ThreadingHTTPServer(("127.0.0.1", P["frontend"]), Shell)
    threading.Thread(target=srv.serve_forever, daemon=True).start()


def is_shell(page):
    return SHELL_MARK in (page or "")


def identity_keygen():
    out = identity_cmd(["keygen"], {})
    keys = {}
    for line in out.stdout.splitlines():
        if "=" in line and not line.startswith("#"):
            k, v = line.split("=", 1)
            keys[k] = v
    return keys


def session_for(name, password):
    """Sign in at Identity as `name`: the new session's token, or None if refused."""
    s, h, _ = ident("POST", "/identity/sign-in", form={"name": name, "password": password})
    return session_of(h) if s == 303 else None


def to_sign_in(s, loc):
    return s in (302, 303) and loc.startswith("/identity/sign-in?return=")


# The web apps that are just a component on the Broker, by their key in P.
WEB_APPS = {"accounts": "account-app", "instructions": "instruction-app",
            "external": "external-account-app", "disbursements": "instruction-app",
            "billpay": "instruction-app"}
# What the Money hub checks: its setting prefix -> the app.
HUB_COMPONENTS = {"INSTRUCTIONS": "instructions", "DISBURSEMENTS": "disbursements",
                  "BILL_PAYMENTS": "billpay", "ACCOUNTS": "accounts", "EXTERNAL_ACCOUNTS": "external",
                  "SETTLEMENT": "settlement"}


def boot():
    global TOKEN, APP_TOKEN, WEB_AUTH, BOB_AUTH, BOB_PW, DB_URL, BROKER_DB_PASSWORD
    global IKEYS, SESSION, CORRESPONDENT_TOKEN, SEAL_PRIVATE_KEY, RECEIVED, MOCK_STATE
    keys, other = keygen(), keygen()
    # Every Broker and Settlement app shares it (bindings: see services/broker/src/bindings.rs).
    os.environ["BINDING_KEY"] = keys.get("BINDING_KEY", "")
    check("keygen issues a binding key, the same for the Broker and the Settlement app, fresh each time",
          len(os.environ["BINDING_KEY"]) >= 40 and keys["BINDING_KEY"] != other.get("BINDING_KEY"))
    CORRESPONDENT_TOKEN = keys.get("CORRESPONDENT_TOKEN", "")
    check("keygen issues a correspondent token (32+ characters, fresh each time)",
          len(CORRESPONDENT_TOKEN) >= 32 and CORRESPONDENT_TOKEN != other.get("CORRESPONDENT_TOKEN"))
    IKEYS = identity_keygen()
    BROKER_DB_PASSWORD = keys["BROKER_DB_PASSWORD"]
    out = broker_migrate(BROKER_DB_PASSWORD)
    check("`broker migrate` (as the admin) applies the migrations and sets up the broker role",
          out.returncode == 0 and "role broker created" in out.stdout + out.stderr,
          (out.stdout + out.stderr)[-300:])
    DB_URL = ADMIN_URL.replace("postgres://payments:regress@", f"postgres://broker:{BROKER_DB_PASSWORD}@")
    TOKEN = keys["SETTLEMENT_TOKEN"]
    SEAL_PRIVATE_KEY = keys["SEAL_PRIVATE_KEY"]
    RECEIVED = os.path.join(WORK, "received")
    MOCK_STATE = os.path.join(WORK, "mock-state")
    os.makedirs(MOCK_STATE, exist_ok=True)
    APP_TOKEN = keys["APP_TOKEN"]
    check("keygen no longer issues the old Users app's token", "ADMIN_TOKEN" not in keys, str(sorted(keys)))
    # People are Identity's: the Broker's old users table is kept, renamed, for Identity to
    # copy from (an older Broker's users, like this one), and the Broker keeps none.
    check("the Broker's users table is retired (renamed, not dropped)",
          psql("SELECT to_regclass('public.users') IS NULL AND to_regclass('public.retired_users') IS NOT NULL") == "t")
    psql(f"INSERT INTO retired_users (name, password_hash, role) VALUES ('{LEGACY_USER[0]}', '{LEGACY_USER[1]}', 'user')")
    out = subprocess.run([os.path.join(BIN, "broker" + EXE), "add-admin", "zed"], capture_output=True, text=True,
                         encoding="utf-8", timeout=60, env=dict(os.environ, DATABASE_URL=DB_URL))
    check("`broker add-admin` is gone: it points to `identity add-admin`",
          out.returncode != 0 and "identity add-admin" in out.stderr, (out.stdout + out.stderr)[-200:])
    # The first admin, alice, from Identity's command line; then bob and regress-bot (the
    # tests' direct Broker calls) on Identity's users page, once it's up.
    alice_pw, bob_pw = secrets.token_urlsafe(18), secrets.token_urlsafe(18)
    WEB_AUTH = basic("alice", alice_pw)
    BOB_AUTH = basic("bob", bob_pw)
    BOB_PW = bob_pw
    outbox = os.path.join(WORK, "outbox")
    os.makedirs(outbox, exist_ok=True)
    # Left from earlier runs: one file past the 14 days, one recent but loosened.
    os.makedirs(os.path.join(outbox, "ach"), exist_ok=True)
    for name, days in (("ach-expired.ach", 15), ("ach-recent.ach", 13)):
        path = os.path.join(outbox, "ach", name)
        with open(path, "w", encoding="utf-8") as f:
            f.write("old\n")
        old = time.time() - days * 86400
        os.utime(path, (old, old))
        os.chmod(path, 0o666)
    os.chmod(outbox, 0o777)
    os.makedirs(os.path.join(WORK, "outbox-wrong"), exist_ok=True)
    os.makedirs(os.path.join(WORK, "outbox-wrongbic"), exist_ok=True)
    tls = dict(TLS_CERT=os.path.join(CERTS, "broker.crt"), TLS_KEY=os.path.join(CERTS, "broker.key"))
    ca = dict(BROKER_CA=os.path.join(CERTS, "ca.crt"))
    # The MOCK correspondent bank, with rates held still so the sums can be checked.
    launch("correspondent", "correspondent-mock", dict(PORT=str(P["correspondent"]), MOCK_FX_FIXED="true",
                                                       MOCK_RESULT_SECONDS="2", MOCK_RECEIVED_DIR=RECEIVED,
                                                       MOCK_STATE_DIR=MOCK_STATE,
                                                       CORRESPONDENT_TOKEN=CORRESPONDENT_TOKEN,
                                                       TLS_CERT=os.path.join(CERTS, "correspondent-mock.crt"),
                                                       TLS_KEY=os.path.join(CERTS, "correspondent-mock.key")))
    check("the mock correspondent bank starts", wait_up(P["correspondent"]))
    launch("broker", "broker", dict(DATABASE_URL=DB_URL, PORT=str(P["broker"]), **tls,
                                    SEAL_PUBLIC_KEY=keys["SEAL_PUBLIC_KEY"],
                                    FINGERPRINT_KEY=keys["FINGERPRINT_KEY"], SETTLEMENT_TOKEN=TOKEN,
                                    APP_TOKEN=APP_TOKEN,
                                    IDENTITY_PUBLIC_KEY=IKEYS["IDENTITY_PUBLIC_KEY"],
                                    CORRESPONDENT_URL=f"https://127.0.0.1:{P['correspondent']}",
                                    CORRESPONDENT_TOKEN=CORRESPONDENT_TOKEN, BOOK_POST_SECONDS="1", **ca))
    check("Broker starts as the broker role", wait_up(P["broker"]))
    # Identity: its own database (an older Broker's users copied in). Everyone signs in there.
    identity_setup(alice_pw)
    USER_PW["alice"] = alice_pw
    SESSION = session_for("alice", alice_pw)
    check("alice signs in at Identity", SESSION is not None)
    made = [add_user("bob", bob_pw), add_user("regress-bot", secrets.token_urlsafe(18))]
    check("an admin adds bob and regress-bot at Identity", made == [True, True], str(made))
    web = dict(IDENTITY_URL=f"http://127.0.0.1:{P['identity']}",
               SESSION_CHECK_TOKEN=IKEYS["SESSION_CHECK_TOKEN"])
    burl = f"https://127.0.0.1:{P['broker']}"
    corr = dict(CORRESPONDENT_URL=f"https://127.0.0.1:{P['correspondent']}",
                CORRESPONDENT_TOKEN=CORRESPONDENT_TOKEN, CORRESPONDENT_POLL_SECONDS="1")
    launch("settlement", "settlement-app", dict(BROKER_URL=burl, PORT=str(P["settlement"]),
                                                SEAL_PRIVATE_KEY=keys["SEAL_PRIVATE_KEY"],
                                                SETTLEMENT_TOKEN=TOKEN, OUTBOX_DIR=outbox, **web, **ca, **corr,
                                                # Recovery finishes only batches the tests make stale
                                                # (backdated), checking every second.
                                                RECOVER_STALE_MINUTES=str(RECOVER_MINUTES),
                                                RECOVER_SECONDS="1"))
    # One whose files name the wrong bank as ours: the correspondent refuses them.
    launch("wrongbic", "settlement-app", dict(BROKER_URL=burl, PORT=str(P["wrongbic"]),
                                              SEAL_PRIVATE_KEY=keys["SEAL_PRIVATE_KEY"], SETTLEMENT_TOKEN=TOKEN,
                                              OUTBOX_DIR=os.path.join(WORK, "outbox-wrongbic"),
                                              CORRESPONDENT_BIC="WRONGB22XXX",
                                              # Recovering too, from its own (empty) outbox: it
                                              # must leave the main app's batches alone.
                                              RECOVER_STALE_MINUTES=str(RECOVER_MINUTES), RECOVER_SECONDS="1",
                                              **web, **ca, **corr))
    launch("wrongkey", "settlement-app", dict(BROKER_URL=burl, PORT=str(P["wrongkey"]),
                                              SEAL_PRIVATE_KEY=other["SEAL_PRIVATE_KEY"],
                                              SETTLEMENT_TOKEN=TOKEN,
                                              OUTBOX_DIR=os.path.join(WORK, "outbox-wrong"),
                                              RECOVER_STALE_MINUTES="0", **web, **ca))
    for app, exe in WEB_APPS.items():
        launch(app, exe, dict(BROKER_URL=burl, PORT=str(P[app]), APP_TOKEN=APP_TOKEN, **web, **ca))
    launch("money", "money-app", dict(
        BROKER_URL=burl, PORT=str(P["money"]), APP_TOKEN=APP_TOKEN, **web, **ca,
        **{f"{c}_INTERNAL_URL": f"http://127.0.0.1:{P[app]}" for c, app in HUB_COMPONENTS.items()}))
    # A component whose Identity can't be reached: it must refuse, not let anyone in.
    launch("noident", "instruction-app", dict(BROKER_URL=burl, PORT=str(P["noident"]), APP_TOKEN=APP_TOKEN, **ca,
                                          IDENTITY_URL="http://127.0.0.1:9",
                                          SESSION_CHECK_TOKEN=IKEYS["SESSION_CHECK_TOKEN"]))
    launch("othercak", "instruction-app", dict(BROKER_URL=burl, PORT=str(P["othercak"]), APP_TOKEN=APP_TOKEN,
                                           BROKER_CA=os.path.join(WORK, "other-certs", "ca.crt"), **web))
    # As in Kubernetes: an app serving HTTPS with its own certificate, and a Money hub that
    # checks it over HTTPS (all four cards point at it).
    launch("tlsapp", "instruction-app", dict(BROKER_URL=burl, PORT=str(P["tlsapp"]), APP_TOKEN=APP_TOKEN, **web, **ca,
                                         TLS_CERT=os.path.join(CERTS, "instruction-app.crt"),
                                         TLS_KEY=os.path.join(CERTS, "instruction-app.key")))
    tls_app = f"https://127.0.0.1:{P['tlsapp']}"
    launch("tlshub", "money-app", dict(
        BROKER_URL=burl, PORT=str(P["tlshub"]), APP_TOKEN=APP_TOKEN, **web, **ca,
        **{f"{c}_INTERNAL_URL": tls_app for c in HUB_COMPONENTS}))
    # The Bank in front of them all.
    functions = os.path.join(WORK, "functions.toml")
    with open(functions, "w", encoding="utf-8") as f:
        f.write(bank_functions())
    serve_frontend()
    launch("bank", "bank", dict(FUNCTIONS_FILE=functions, PORT=str(P["bank"]), PUBLIC_URL="https://bank.localhost",
                                **web))
    for app in ("settlement", "wrongkey", "wrongbic", *WEB_APPS, "money", "othercak", "tlsapp", "tlshub", "noident", "bank"):
        check(f"{app} app starts", wait_up(P[app]))
    names = {base: (req(P["instructions"], "GET", f"{base}/api/app", exact=True)[1] or {}).get("name")
             for base in ("/money/transfers", "/money/disbursements", "/money/bill-payments")}
    check("one instruction-app is Funds Transfer, Disbursements and Bill Payment, each under its own base",
          names == {"/money/transfers": "Funds Transfer", "/money/disbursements": "Disbursements",
                    "/money/bill-payments": "Bill Payment"}, str(names))
    ach = os.path.join(outbox, "ach")
    check("outbox: a file past 14 days is deleted at start-up",
          not os.path.exists(os.path.join(ach, "ach-expired.ach")))
    check("... and logged", "ach/ach-expired.ach" in open(os.path.join(WORK, "settlement.log"), encoding="utf-8", errors="replace").read())
    recent = os.path.join(ach, "ach-recent.ach.sealed")
    check("outbox: a recent file left in plain text by an older version is kept, sealed",
          os.path.exists(recent) and not os.path.exists(os.path.join(ach, "ach-recent.ach")), str(os.listdir(ach)))
    check("... and logged", "outbox: sealed a file left in plain text" in open(
        os.path.join(WORK, "settlement.log"), encoding="utf-8", errors="replace").read())
    check("... still as old as it was (so it's deleted on time)",
          os.path.exists(recent) and time.time() - os.stat(recent).st_mtime > 12 * 86400)
    check("... and `settlement-app open-file` gives back what it held",
          os.path.exists(recent) and open_sealed(recent) == "old\n")
    if os.name == "posix":
        modes = [oct(os.stat(p).st_mode & 0o7777) for p in (outbox, ach, recent)]
        check("outbox: folders made 0700 and files 0600 again", modes == ["0o700", "0o700", "0o600"], str(modes))
    if os.path.exists(recent):
        renamed = os.path.join(ach, "ach-other.ach.sealed")
        shutil.copy(recent, renamed)
        out = subprocess.run([os.path.join(BIN, "settlement-app" + EXE), "open-file", renamed],
                             capture_output=True, text=True, env={**os.environ, "SEAL_PRIVATE_KEY": SEAL_PRIVATE_KEY})
        check("... but not one renamed: a sealed file is bound to its name",
              out.returncode != 0 and out.stdout == "", out.stderr[-200:])
        os.remove(renamed)
        os.remove(recent)
    return outbox, keys


# ---------------------------------------------------------------- the tests

PLAIN = set()   # every full number we open; must never come back outside the files
BANK_ROUTING = "091000019"  # the Bank's own (the default BANK_ROUTING_NUMBER)
BANK_BIN = "92026110"       # ... and its card BIN (BANK_CARD_BIN)
ISSUED = {}     # the numbers the Bank issued, by holder, once a file has shown them


def ok_open(label, name, details, currency=None, expect_mask=None):
    s, js, text, _ = open_ext(name, details, currency)
    good = s == 201 and js and re.fullmatch(r"EXT-\d{8}", js.get("account_ref", ""))
    if good and expect_mask is not None:
        good = js["details"]["number_masked"] == expect_mask
    check(f"open {label}", good, f"{s} {text[:160]}")
    return js if s == 201 else None


def refused(label, name, details, currency=None, status=400, contains=None, secret=None):
    s, js, text, _ = open_ext(name, details, currency)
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
    A = {}
    start("Accounts: the Bank's own (ACC-)")
    for name, typ in (("Jane Doe", "checking"), ("Sam Saver", "savings"), ("Frozen Fiona", "checking")):
        s, js, text, _ = open_bank(name, {"kind": "deposit", "account_type": typ})
        good = (s == 201 and re.fullmatch(r"ACC-\d{8}", js["account_ref"]) and js["kind"] == "deposit"
                and js["currency"] == "USD" and js["status"] == "active"
                and js["details"]["routing_number"] == BANK_ROUTING and js["details"]["account_type"] == typ
                and re.fullmatch(r"X{6}\d{4}", js["details"]["number_masked"]))
        check(f"open a {typ} deposit: ACC-, USD, at the Bank's routing number, 10-digit number masked", good,
              f"{s} {text[:200]}")
        A[name] = js if s == 201 else None
    s, js, text, _ = open_bank("Carla Card", {"kind": "credit_card", "credit_limit_minor": 500000})
    exp_year = TODAY.year + 4
    good = (s == 201 and js["kind"] == "credit_card" and js["details"]["credit_limit_minor"] == 500000
            and js["details"]["card_exp_month"] == TODAY.month and js["details"]["card_exp_year"] == exp_year
            and re.fullmatch(r"X{12}\d{4}", js["details"]["number_masked"]))
    check("issue a credit card: its limit kept, expiring in 4 years, 16-digit number masked", good,
          f"{s} {text[:200]}")
    A["Carla Card"] = js if s == 201 else None
    if A["Sam Saver"]:
        fund_big(A["Sam Saver"]["account_ref"], 2_000_000_000_00)
    fps = psql("SELECT count(DISTINCT fingerprint) || ' ' || count(*) FROM bank_accounts").split()
    check("every issued number is different (its fingerprint is unique)", fps[0] == fps[1] == str(len(A)), str(fps))
    seqs = psql("SELECT count(*) FROM pg_class WHERE relkind = 'S' AND relname IN "
                "('bank_account_number_seq', 'bank_card_serial_seq')")
    check("... and no counter says what they are", seqs == "0", seqs)

    def bank_refused(label, details, name="X", contains=None):
        s, _, text, _ = open_bank(name, details)
        check(f"refuse {label} (400)", s == 400 and (not contains or contains.lower() in text.lower()),
              f"{s} {text[:160]}")
    bank_refused("a deposit of type 'business'", {"kind": "deposit", "account_type": "business"})
    bank_refused("a credit limit of 0", {"kind": "credit_card", "credit_limit_minor": 0}, contains="limit")
    bank_refused("a credit limit over $10m", {"kind": "credit_card", "credit_limit_minor": 1_000_000_001},
                 contains="limit")
    bank_refused("an external kind as a Bank account", {"kind": "us_bank", "routing_number": "021000021",
                                                         "account_number": "123456789", "account_type": "checking"})
    bank_refused("a Bank account without a holder", {"kind": "deposit", "account_type": "checking"}, name=" ")

    start("Accounts: external (EXT-), every kind")
    us = [("Acme Supplies", "011000015", "5550001", "checking"),
          ("Pat Payee", "021000021", "123456789", "checking"),
          ("Sid Savings", "026009593", "00012345678901234", "savings"),
          ("Frozen Fred", "111000025", "4444333322", "checking"),
          ("City Power Bank", "021000021", "7770001112", "checking"),
          ("Water Co Bank", "026009593", "8880002223", "checking")]
    for name, rt, num, typ in us:
        A[name] = ok_open(f"US {typ} ({len(num)}-digit)", name,
                          {"kind": "us_bank", "routing_number": rt, "account_number": num,
                           "account_type": typ}, expect_mask=mask(num))
        PLAIN.add(num)
    a = A["Pat Payee"]
    check("US: routing number shown in full, account type kept",
          a["details"]["routing_number"] == "021000021" and a["details"]["account_type"] == "checking")
    check("US: currency fixed to USD, kind us_bank", a["currency"] == "USD" and a["kind"] == "us_bank")
    for name, sc, num in [("Oliver Smith", "12-34-56", "31415926"), ("Thames Lettings", "200000", "55779911"),
                          ("Close Me UK", "40 47 84", "70123456")]:
        A[name] = ok_open(f"UK ({sc!r})", name, {"kind": "uk_bank", "sort_code": sc, "account_number": num},
                          expect_mask=mask(num))
        PLAIN.add(num)
    o = A["Oliver Smith"]
    check("UK: sort code stored without separators", o["details"]["sort_code"] == "123456")
    check("UK: a foreign bank account paid by Bacs, in GBP",
          o["kind"] == "foreign_bank" and o["details"]["scheme"] == "bacs" and o["currency"] == "GBP", str(o))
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
    c = A["Café Lumière"]
    check("EU: a foreign bank account paid by SEPA, in EUR",
          c["kind"] == "foreign_bank" and c["details"]["scheme"] == "sepa" and c["currency"] == "EUR", str(c))
    A["Maple Ltd"] = ok_open("wire (Canada, CAD)", "Maple Ltd", {"kind": "other_bank", "country": "CA",
                                                                 "bic": "ROYCCAT2", "account_number": "0001234567"},
                             "CAD", expect_mask=mask("0001234567"))
    PLAIN.add("0001234567")
    m = A["Maple Ltd"]
    check("wire: scheme wire, country and BIC kept", m and m["details"]["scheme"] == "wire"
          and m["details"]["country"] == "CA" and m["details"]["bic"] == "ROYCCAT2", str(m))
    # Cards are bills: a card issued elsewhere is added under Bills, never as an EXT- account.
    for num in ("4242 4242 4242 4242", "378282246310005", BANK_BIN + "00000014", "4242424242424241"):
        refused(f"an external card ({num[:4]}…): it's a bill now", "X",
                {"kind": "card", "card_number": num, "exp_month": 12, "exp_year": FAR}, "USD",
                contains="add it under Bills", secret=num.replace(" ", ""))

    start("Accounts: external refusals")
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
    refused("a wire account in GBP", "X", {"kind": "other_bank", "country": "CA", "bic": "ROYCCAT2",
                                           "account_number": "0001234568"}, "GBP", contains="wire")
    refused("a wire account in a SEPA country", "X", {"kind": "other_bank", "country": "DE", "bic": "COBADEFF",
                                                      "account_number": "0001234568"}, "CAD")
    s, js, _, _ = open_ext("Lower Case", {"kind": "other_bank", "country": "CA", "bic": "ROYCCAT2",
                                          "account_number": "0004012888"}, " cad ")
    check("lowercase currency is normalised to CAD", s == 201 and js["currency"] == "CAD", f"{s} {js}")
    PLAIN.add("0004012888")
    refused("currency of 4 letters", "X", {"kind": "other_bank", "country": "CA", "bic": "ROYCCAT2",
                                           "account_number": "0006011000"}, "CADX")
    refused("unknown kind", "X", {"kind": "crypto", "wallet": "abc"})
    refused("a Bank kind as an external account", "X", {"kind": "deposit", "account_type": "checking"})
    refused("empty holder name", "", {"kind": "uk_bank", "sort_code": "123456", "account_number": "12345678"})
    refused("blank holder name", "   ", {"kind": "uk_bank", "sort_code": "123456", "account_number": "12345678"})
    s, _, text, _ = broker("POST", "/v1/external-accounts",
                           raw=('{"name":"X","details":{"kind":"us_bank","routing_number":"021000021",'
                                '"account_number":4111111111111111,"account_type":"checking"}}').encode())
    check("refuse an account number sent as a JSON number, without echoing it (400)",
          s == 400 and "4111111111111111" not in text, text[:160])
    s, _, text, _ = broker("POST", "/v1/external-accounts", raw=b'{not json')
    check("refuse malformed JSON (400)", s == 400, text[:120])
    s, _, text, _ = broker("POST", "/v1/external-accounts",
                           raw='{"name":"Zo\\u00eb","details":{"kind":"uk_bank",'
                               '"sort_code":"309634","account_number":"12121212"}}'.encode())
    check("accept a JSON \\u escape in the name", s == 201 and json.loads(text)["name"] == "Zoë", text[:120])
    A["Zoe"] = json.loads(text) if s == 201 else None
    PLAIN.add("12121212")

    start("Accounts: the biller directory")
    s, js, _, _ = broker("GET", "/v1/billers", user="alice")
    check("the directory starts empty (the regression adds its own billers)", s == 200 and js == [], str(js)[:160])
    cp_bank = {"routing_number": "021000021", "account_number": "7770001112", "account_type": "checking"}
    s, cp, text, _ = add_biller("City Power", "utility", addr(" 1  Grid Way "), bank=cp_bank, user="alice")
    check("an admin adds a biller with bank details: paid by ACH, shared, its number masked, the address tidied",
          s == 201 and cp["paid_by"] == "ach" and cp["bank"]["number_masked"] == "XXXXXX1112"
          and cp["bank"]["routing_number"] == "021000021" and cp["address"]["line1"] == "1 Grid Way"
          and "added_by" not in cp and "7770001112" not in text, f"{s} {text[:200]}")
    B["City Power"] = cp if s == 201 else None
    s, js, text, _ = broker("GET", f"/v1/billers/{cp['id']}")
    check("... a user sees it, without its bank details or who added it",
          s == 200 and js["paid_by"] == "ach" and "bank" not in js and "added_by" not in js
          and "1112" not in text, text[:200])
    s, _, text, _ = add_biller("Gas Co", "utility", addr("2 Pipe St"), bank=cp_bank)
    check("a user can't give a biller bank details (403)", s == 403 and "only admins" in text
          and "7770001112" not in text, f"{s} {text[:120]}")
    s, wc, text, _ = add_biller("Water Co", "utility", addr("8 Reservoir Rd", "Lakeview", "or", "97630"))
    check("a user adds a biller with only its mailing address: paid by check",
          s == 201 and wc["paid_by"] == "check" and wc["address"]["state"] == "OR" and "bank" not in wc,
          f"{s} {text[:200]}")
    check("... and its row says it's private to them", psql(
        f"SELECT added_by FROM billers WHERE id = {wc['id'] if s == 201 else 0}") == "regress-bot")
    B["Water Co"] = wc if s == 201 else None
    s, js, _, _ = add_biller("Erstwhile Cards", "card_issuer", addr("PO Box 2200", "Wilmington", "DE", "19801"))
    B["Erstwhile Cards"] = js if s == 201 else None
    check("... and a card issuer", s == 201 and js["category"] == "card_issuer", str(s))

    def biller_refused(label, body, status=400, contains=None, user="regress-bot"):
        s, _, text, _ = broker("POST", "/v1/billers", body, user=user)
        check(f"refuse {label} ({status})", s == status and (not contains or contains.lower() in text.lower()),
              f"{s} {text[:160]}")
    good = {"name": "Gas Co", "category": "utility", "address": addr("2 Pipe St")}
    biller_refused("a biller with no address", {"name": "Gas Co", "category": "utility"})
    biller_refused("a state that isn't one", dict(good, address=addr("2 Pipe St", state="XX")), contains="state")
    biller_refused("a ZIP code of 4 digits", dict(good, address=addr("2 Pipe St", postal_code="6270")),
                   contains="ZIP")
    biller_refused("a street address that's blank", dict(good, address=addr("  ")), contains="street")
    biller_refused("a one-letter name", dict(good, name="G"), contains="at least 2")
    biller_refused("an unknown kind of biller", dict(good, category="casino"))
    biller_refused("bank details outside `bank`", dict(good, routing_number="021000021"))
    biller_refused("the same biller again (another case, same ZIP)",
                   dict(good, name="water co", address=addr("9 Other Rd", "Lakeview", "OR", "97630")),
                   status=409, contains=f"biller {wc['id']}")
    biller_refused("a biller at this Bank", dict(good, bank=dict(cp_bank, routing_number=BANK_ROUTING)),
                   contains="this Bank", user="alice")
    s, js, _, _ = add_biller("Water Co", "utility", addr("1 Main St", "Salem", "OR", "97301"))
    check("... but a same-named biller elsewhere is another biller", s == 201 and js["id"] != wc["id"], str(s))
    B["Water Co Salem"] = js if s == 201 else None

    s, js, _, _ = broker("GET", "/v1/billers?q=POWER")
    check("search: part of the name, any case", s == 200 and [b["name"] for b in js] == ["City Power"], str(js)[:160])
    s, js, _, _ = broker("GET", "/v1/billers?q=water")
    check("... each with its city, to tell same-named billers apart",
          s == 200 and sorted(b["address"]["city"] for b in js) == ["Lakeview", "Salem"], str(js)[:200])
    s, js, _, _ = broker("GET", "/v1/billers?q=er")
    names = [b["name"] for b in js] if s == 200 else []
    check("... names that start with it first, then the rest by name",
          names == ["Erstwhile Cards", "City Power", "Water Co", "Water Co"], str(names))
    s, _, text, _ = broker("GET", "/v1/billers?q=w")
    check("... at least two characters (400)", s == 400 and "at least 2" in text, f"{s} {text[:120]}")
    s, js, _, _ = broker("GET", "/v1/billers?q=%25%25")
    check("... a % is a %, not a wildcard", s == 200 and js == [], str(js)[:120])
    s, _, _, _ = broker("GET", "/v1/billers")
    check("a user can't list the whole directory, only search it (403)", s == 403, str(s))
    s, js, _, _ = broker("GET", "/v1/billers", user="alice")
    check("an admin lists it all, by name", s == 200 and [b["name"] for b in js][:1] == ["City Power"]
          and len(js) == 4, str([b["name"] for b in js]))

    start("Billers: private until electronic")
    s, js, _, _ = broker("GET", "/v1/billers?q=water", user="bob")
    check("someone else's check-only biller isn't found (only shared ones and your own are)",
          s == 200 and js == [], str(js)[:160])
    s, js, _, _ = broker("GET", "/v1/billers?q=power", user="bob")
    check("... a shared one is", s == 200 and [b["id"] for b in js] == [cp["id"]], str(js)[:160])
    s, _, _, _ = broker("GET", f"/v1/billers/{wc['id']}", user="bob")
    check("... nor fetched (404, as if it weren't there)", s == 404, str(s))
    s, _, text, _ = open_bill(wc["id"], "BOB-W-1", user="bob")
    check("... nor used for a bill (400, the same words as a missing one)",
          s == 400 and "isn't in the directory" in text, f"{s} {text[:120]}")
    s, bwc, text, _ = add_biller("Water Co", "utility", addr("8 Reservoir Rd", "Lakeview", "OR", "97630"), user="bob")
    check("bob adds the same biller: his own private copy, and nothing says someone else has one",
          s == 201 and bwc["id"] != wc["id"] and f"biller {wc['id']}" not in text, f"{s} {text[:160]}")
    B["Bob Water Co"] = bwc if s == 201 else None
    s, _, text, _ = add_biller("WATER CO", "utility", addr("1 Other St", "Lakeview", "OR", "97630"), user="bob")
    check("... but not twice (409, naming his own)", s == 409 and f"biller {bwc['id']}" in text, f"{s} {text[:120]}")
    s, js, _, _ = broker("GET", "/v1/billers?q=water", user="bob")
    check("... and his search finds only his", s == 200 and [b["id"] for b in js] == [bwc["id"]], str(js)[:160])
    s, js, _, _ = broker("GET", "/v1/billers?mine=true", user="bob")
    check("mine=true: the billers he added that are still private", s == 200
          and [b["id"] for b in js] == [bwc["id"]] and "added_by" not in js[0], str(js)[:160])
    s, js, _, _ = broker("GET", "/v1/billers?mine=true")
    check("... regress-bot's are theirs, not the shared one", s == 200
          and sorted(b["name"] for b in js) == ["Erstwhile Cards", "Water Co", "Water Co"], str(js)[:200])
    s, _, text, _ = broker("GET", "/v1/billers?mine=true&q=water")
    check("... one of q, mine and review at a time (400)", s == 400, f"{s} {text[:120]}")
    s, _, _, _ = broker("GET", "/v1/billers?review=true", user="bob")
    check("only admins review private billers (403)", s == 403, str(s))
    s, js, _, _ = broker("GET", "/v1/billers?review=true", user="alice")
    added = {b["id"]: b.get("added_by") for b in js} if s == 200 else {}
    check("an admin's review list: every private biller, with who added it",
          added.get(wc["id"]) == "regress-bot" and added.get(bwc["id"]) == "bob" and cp["id"] not in added,
          str(added))
    s, js, _, _ = broker("GET", f"/v1/billers/{bwc['id']}", user="alice")
    check("... and an admin fetches any of them", s == 200 and js.get("added_by") == "bob", str(js)[:160])

    start("Accounts: bills (BIL-)")
    s, js, text, _ = open_bill(cp["id"], "cp-1234-5678")
    good = (s == 201 and re.fullmatch(r"BIL-\d{8}", js["account_ref"]) and js["kind"] == "biller"
            and js["currency"] == "USD" and js["name"] == "City Power" and js["details"]["biller_id"] == cp["id"]
            and js["details"]["biller_name"] == "City Power" and js["details"]["paid_by"] == "ach"
            and js["details"]["number_masked"] == "XXXXXX5678")
    check("add a bill: BIL-, USD, with its biller (named after it), the customer number masked", good,
          f"{s} {text[:200]}")
    A["City Power"] = js if s == 201 else None
    PLAIN.add("CP12345678")
    s, js, text, _ = open_bill(wc["id"], "W998877", nickname="  The   water ")
    A["Water Co"] = js if s == 201 else None
    PLAIN.add("W998877")
    check("a bill with a biller paid by check, and a nickname", s == 201 and js["name"] == "The water"
          and js["details"]["paid_by"] == "check", f"{s} {text[:160]}")

    def bill_refused(label, biller_id, number, status=400, contains=None, nickname=None):
        s, _, text, _ = open_bill(biller_id, number, nickname)
        check(f"refuse {label} ({status})", s == status and (not contains or contains.lower() in text.lower())
              and number not in text, f"{s} {text[:160]}")
    bill_refused("a bill with a biller that isn't in the directory", 999999, "G4", contains="isn't in the directory")
    bill_refused("a customer number of 23 characters", cp["id"], "A" * 23)
    bill_refused("a customer number with no letters or digits", cp["id"], "-#-")
    bill_refused("the same bill twice (dashes, lowercase)", cp["id"], "Cp-12345678",
                 status=409, contains=A["City Power"]["account_ref"])
    s, _, text, _ = broker("POST", "/v1/billing-accounts", {"name": "Old style", "linked_account": "EXT-00000001",
                                                            "customer_number": "OS1"})
    check("refuse a bill the old way, with a bank account instead of a biller (400)", s == 400, f"{s} {text[:120]}")
    s, js, _, _ = open_bill(cp["id"], "CP87654321", nickname="City Power, Jane's other bill")
    check("the same biller with another customer number is allowed", s == 201, str(s))
    PLAIN.add("CP87654321")
    A["City Power 2"] = js if s == 201 else None
    s, js, _, _ = open_bill(cp["id"], "cp-1234-5678", user="bob")
    check("... and so is someone else's bill with the same number (one per owner)", s == 201, str(s))
    refs = [a["account_ref"] for a in A.values() if a]
    check("references are unique across the families", len(set(refs)) == len(refs))
    check("... and their numbers too: ACC-00001001, EXT-00001005, never the same number twice",
          len({r[4:] for r in refs}) == len(refs))

    start("Accounts: duplicates")
    s, _, text, _ = open_ext("Someone else", {"kind": "us_bank", "routing_number": "021000021",
                                              "account_number": "123456789", "account_type": "savings"})
    check("same US routing + number refused (409, names the open account)",
          s == 409 and A["Pat Payee"]["account_ref"] in text and "123456789" not in text, text[:160])
    s, js, _, _ = open_ext("Same number other bank", {"kind": "us_bank", "routing_number": "011000015",
                                                      "account_number": "123456789", "account_type": "checking"})
    check("same US number at a different bank is allowed", s == 201)
    s, _, text, _ = open_ext("Dup IBAN", {"kind": "eu_bank", "iban": "de89370400440532013000"})
    check("same IBAN in lowercase without spaces refused (409)", s == 409, text[:120])
    s, _, text, _ = open_ext("Dup UK", {"kind": "uk_bank", "sort_code": "123456", "account_number": "31415926"})
    check("same UK sort code + number refused (409)", s == 409, text[:120])
    s, _, text, _ = open_ext("Dup wire", {"kind": "other_bank", "country": "CA", "bic": "ROYCCAT2",
                                          "account_number": "0001234567"}, "CAD")
    check("same wire BIC + number refused (409)", s == 409, text[:120])

    start("Accounts: lifecycle")
    cm = A["Close Me UK"]
    s, js, _, _ = acct_status(cm, "frozen")
    check("active -> frozen", s == 200 and js["status"] == "frozen")
    s, _, _, _ = acct_status(cm, "frozen")
    check("frozen -> frozen refused (409)", s == 409)
    s, js, _, _ = acct_status(cm, "active")
    check("frozen -> active", s == 200 and js["status"] == "active")
    s, _, _, _ = acct_status(cm, "active")
    check("active -> active refused (409)", s == 409)
    s, js, _, _ = acct_status(cm, "closed")
    check("active -> closed", s == 200 and js["status"] == "closed")
    for st in ("active", "frozen", "closed"):
        s, _, _, _ = acct_status(cm, st)
        check(f"closed -> {st} refused (409)", s == 409)
    s, _, _, _ = acct_status(cm, "deleted")
    check("unknown status refused (400)", s == 400)
    s, _, _, _ = broker("PATCH", "/v1/external-accounts/999999", {"status": "frozen"}, user="alice")
    check("unknown account id (404)", s == 404)
    s, js, _, _ = open_ext("Reopened UK", {"kind": "uk_bank", "sort_code": "404784", "account_number": "70123456"})
    check("a closed account's number can be opened again, with a new reference",
          s == 201 and js["account_ref"] != cm["account_ref"])
    A["Reopened UK"] = js
    acct_status(A["Frozen Fred"], "frozen")
    s, js, _, _ = acct_status(A["Frozen Fiona"], "frozen")
    check("a Bank account freezes too", s == 200 and js["status"] == "frozen", str(s))
    s, js, _, _ = acct_status(A["City Power 2"], "frozen")
    check("... and a biller", s == 200 and js["status"] == "frozen", str(s))
    fz = A["Frozen Fred"]["id"]
    s, js, _, _ = broker("GET", acct_path(A["Pat Payee"]))
    check("fetch one account", s == 200 and js["account_ref"] == A["Pat Payee"]["account_ref"])
    s, js, _, _ = broker("GET", acct_path(A["Jane Doe"]))
    check("fetch one Bank account", s == 200 and js["account_ref"] == A["Jane Doe"]["account_ref"])
    s, js, _, _ = broker("GET", "/v1/external-accounts?status=frozen")
    check("list filtered by status", s == 200 and [a["id"] for a in js] == [fz], str(js)[:200])
    s, js, _, _ = broker("GET", "/v1/external-accounts?status=closed")
    check("closed list", s == 200 and [a["id"] for a in js] == [cm["id"]])
    s, _, _, _ = broker("GET", "/v1/external-accounts?status=weird")
    check("list with a bad filter (400)", s == 400)
    s, js, _, _ = broker("GET", "/v1/bank-accounts")
    check("a family's list holds only that family", s == 200 and len(js) == 4
          and all(a["account_ref"].startswith("ACC-") for a in js), str(s))
    s, js, _, _ = broker("GET", "/v1/billing-accounts")
    check("... billers too", s == 200 and len(js) == 3 and all(a["account_ref"].startswith("BIL-") for a in js))
    s, js, _, _ = broker("GET", "/v1/accounts?family=bank,billing&status=frozen")
    check("every family at once, filtered by family and status",
          s == 200 and sorted(a["account_ref"] for a in js)
          == sorted([A["Frozen Fiona"]["account_ref"], A["City Power 2"]["account_ref"]]), str(js)[:200])
    s, _, _, _ = broker("GET", "/v1/accounts?family=loans")
    check("an unknown family (400)", s == 400, str(s))
    s, js, text, _ = broker("GET", "/v1/accounts?limit=200")
    check("the full list has every account", s == 200 and len(js) == len([a for a in A.values() if a]) + 2,
          f"{len(js) if js else s} vs {len(A)}")
    check("list responses carry no full numbers", not any(p in text for p in PLAIN))
    return A


def instruction_tests(A):
    R = {k: v["account_ref"] for k, v in A.items() if v}
    start("Instructions: rails")
    I = {}
    cases = [
        ("book", "payment", 5000, "USD", "Jane Doe", "Sam Saver"),
        ("book", "bill_payment", 25000, "USD", "Jane Doe", "Carla Card"),
        ("ach", "payment", 12550, "USD", "Jane Doe", "Acme Supplies"),
        ("ach", "transfer", 9_999_999_999, "USD", "Acme Supplies", "Sam Saver"),
        ("ach", "disbursement", 31415, "USD", "Jane Doe", "Sid Savings"),
        ("ach", "transfer", 27182, "USD", "Sid Savings", "Jane Doe"),
        ("ach", "bill_payment", 4200, "USD", "Jane Doe", "City Power"),
        ("check", "bill_payment", 6050, "USD", "Jane Doe", "Water Co"),
        ("bacs", "payment", 250000, "GBP", "Jane Doe", "Thames Lettings"),
        ("bacs", "disbursement", 2_000_000_000, "GBP", "Sam Saver", "Oliver Smith"),
        ("sepa", "transfer", 123456, "EUR", "Jane Doe", "Jürgen Müller"),
        ("sepa", "payment", 99_999_999_999, "EUR", "Sam Saver", "España SL"),
        ("sepa", "payment", 777, "EUR", "Jane Doe", "Café Lumière"),
    ]
    for rail, kind, amt, cur, d, c in cases:
        # Payments abroad are quoted first; the quote fixes the rate.
        make = fx_instr if rail in ("bacs", "sepa") else instr
        s, js, text, _ = make(kind, amt, cur, R[d], R[c], f"{rail} {kind} {d}")
        # Book transfers are done at once; everything else waits for a file.
        want = "completed" if rail == "book" else "pending"
        good = s == 201 and js["rail"] == rail and js["status"] == want and js["batch_id"] is None
        good = good and (("fx" in js) == (rail in ("bacs", "sepa")))
        check(f"{rail.upper()}: {kind} {amt} {cur} {d} -> {c} ({want})", good, f"{s} {text[:160]}")
        if s == 201:
            I.setdefault(rail, []).append(js)
    if I.get("book"):
        bk = I["book"][0]
        s, _, _, _ = set_status(bk["id"], "cancelled")
        check("a book transfer can't be cancelled: it's already done (409)", s == 409, str(s))
        s, _, _, _ = broker("POST", "/settlement/batches", {"rail": "book"}, auth=True)
        check("... and never goes in a file (claiming 'book' is refused, 400)", s == 400, str(s))
        n = psql(f"SELECT count(*) FROM audit_log WHERE action = 'instruction.create' "
                 f"AND target = 'instruction {bk['id']}'")
        check("... but is logged like any other", n == "1", n)

    start("Instructions: refusals")

    def bad(label, kind, amt, cur, d, c, contains=None, ref="x"):
        s, _, text, _ = instr(kind, amt, cur, d, c, ref)
        check(f"refuse {label} (400)", s == 400 and (not contains or contains.lower() in text.lower()), text[:160])

    bad("two outside accounts (EXT -> EXT)", "payment", 100, "USD", R["Pat Payee"], R["Acme Supplies"],
        "one side must be one of its own")
    # Cards are bills: only ever paid, and the Bank's own only from Bill payments, by book.
    bad("a card paying anything (the Bank's card -> a deposit)", "transfer", 100, "USD", R["Carla Card"],
        R["Jane Doe"], "only ever paid")
    bad("the Bank's card paying a bill", "bill_payment", 100, "USD", R["Carla Card"], R["City Power"],
        "only ever paid")
    bad("a transfer to the Bank's card (it's a bill payment)", "transfer", 100, "USD", R["Jane Doe"],
        R["Carla Card"], "pay it with a bill payment")
    bad("the Bank's card paid from another bank, by ACH", "bill_payment", 100, "USD", R["Pat Payee"],
        R["Carla Card"], "one of your deposit accounts")
    bad("from a foreign account (UK -> ACC)", "payment", 100, "GBP", R["Oliver Smith"], R["Jane Doe"],
        "only receive")
    bad("from a foreign account (EU -> ACC)", "transfer", 100, "EUR", R["Café Lumière"], R["Jane Doe"],
        "only receive")
    bad("a wire without a quote", "payment", 100, "CAD", R["Jane Doe"], R["Maple Ltd"], "needs a quote")
    bad("Bacs without a quote", "payment", 100, "GBP", R["Jane Doe"], R["Thames Lettings"], "needs a quote")
    bad("from a biller", "payment", 100, "USD", R["City Power"], R["Jane Doe"], "billers only receive")
    bad("a payment to a biller (it's a bill payment)", "payment", 100, "USD", R["Jane Doe"], R["City Power"],
        "bill payment")
    bad("a bill payment to someone who isn't a biller", "bill_payment", 100, "USD", R["Jane Doe"],
        R["Acme Supplies"], "must go to a bill")
    bad("a bill paid from an outside account", "bill_payment", 100, "USD", R["Pat Payee"], R["City Power"],
        "Bank's own")
    bad("a book transfer in EUR", "transfer", 100, "EUR", R["Jane Doe"], R["Sam Saver"], "USD")
    bad("ACH in EUR", "payment", 100, "EUR", R["Jane Doe"], R["Acme Supplies"], "USD")
    bad("Bacs in USD (the UK account holds GBP)", "payment", 100, "USD", R["Jane Doe"], R["Oliver Smith"], "GBP")
    bad("SEPA in GBP", "payment", 100, "GBP", R["Jane Doe"], R["Café Lumière"], "EUR")
    bad("ACH over its limit", "payment", 10_000_000_000, "USD", R["Jane Doe"], R["Acme Supplies"], "ACH")
    bad("Bacs over its limit", "payment", 2_000_000_001, "GBP", R["Jane Doe"], R["Thames Lettings"], "Bacs")
    bad("SEPA over its limit", "payment", 100_000_000_000, "EUR", R["Jane Doe"], R["Belgique SA"], "SEPA")
    bad("zero amount", "payment", 0, "USD", R["Jane Doe"], R["Acme Supplies"], "greater than zero")
    bad("negative amount", "payment", -5, "USD", R["Jane Doe"], R["Acme Supplies"])
    bad("same account both sides", "payment", 100, "USD", R["Jane Doe"], R["Jane Doe"], "different")
    bad("unknown external account", "payment", 100, "USD", R["Jane Doe"], "EXT-99999999", "isn't one of yours")
    bad("unknown Bank account", "payment", 100, "USD", "ACC-99999999", R["Acme Supplies"], "isn't one of yours")
    bad("a reference that isn't one", "payment", 100, "USD", R["Jane Doe"], "XYZ-00001001")
    bad("frozen debtor (external)", "transfer", 100, "USD", R["Frozen Fred"], R["Jane Doe"], "frozen")
    bad("frozen creditor (external)", "payment", 100, "USD", R["Jane Doe"], R["Frozen Fred"], "frozen")
    bad("frozen debtor (the Bank's own)", "payment", 100, "USD", R["Frozen Fiona"], R["Acme Supplies"], "frozen")
    bad("frozen biller", "bill_payment", 100, "USD", R["Jane Doe"], R["City Power 2"], "frozen")
    bad("closed creditor", "payment", 100, "GBP", R["Jane Doe"], R["Close Me UK"], "closed")
    wc = B["Water Co"]
    s, _, _, _ = broker("PATCH", f"/v1/billers/{wc['id']}", {"status": "retired"}, user="alice")
    bad("a bill whose biller is retired", "bill_payment", 100, "USD", R["Jane Doe"], R["Water Co"],
        f"biller {wc['id']}) is retired")
    broker("PATCH", f"/v1/billers/{wc['id']}", {"status": "active"}, user="alice")
    s, js, text, _ = instr("bill_payment", 100, "USD", R["Jane Doe"], R["Water Co"], "water, back again")
    check("... and can be paid again once it's back, still by check", s == 201 and js["rail"] == "check",
          f"{s} {text[:160]}")
    if s == 201:
        set_status(js["id"], "cancelled")
    bad("a check in euros", "bill_payment", 100, "EUR", R["Jane Doe"], R["Water Co"], "USD")
    bad("a check over $999,999.99", "bill_payment", 100_000_000, "USD", R["Jane Doe"], R["Water Co"],
        "at most 999,999.99")
    bad("reference over 140 characters", "payment", 100, "USD", R["Jane Doe"], R["Acme Supplies"], ref="r" * 141)
    bad("currency with a digit", "payment", 100, "US1", R["Jane Doe"], R["Acme Supplies"])
    s, _, text, _ = broker("POST", "/v1/refunds", {"amount_minor": 1, "currency": "USD",
                                                   "debtor_account": R["Jane Doe"],
                                                   "creditor_account": R["Acme Supplies"]})
    check("no path for an unknown kind (404)", s == 404, f"{s} {text[:120]}")
    s, _, text, _ = broker("POST", "/v1/payments", {"kind": "transfer", "amount_minor": 1, "currency": "USD",
                                                    "debtor_account": R["Jane Doe"],
                                                    "creditor_account": R["Acme Supplies"]})
    check("a body naming a kind is refused (400)", s == 400, f"{s} {text[:120]}")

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
    s, js, _, _ = broker("GET", "/v1/transactions?kind=payment&status=cancelled")
    check("list filtered by kind and status", s == 200 and len(js) == 1 and js[0]["reference"] == "to cancel")
    s, js, _, _ = broker("GET", "/v1/payments?status=cancelled")
    check("a type's own list, filtered by status", s == 200 and len(js) == 1 and js[0]["reference"] == "to cancel")
    s, js, _, _ = broker("GET", "/v1/transfers?limit=200")
    check("a type's list holds only that type", s == 200 and js and all(i["kind"] == "transfer" for i in js),
          str(s))
    s, js, _, _ = broker("GET", "/v1/bill-payments?limit=200")
    check("... bill payments too", s == 200 and len(js) == 4 and all(i["kind"] == "bill_payment" for i in js),
          str(js)[:200])
    s, js, _, _ = broker("GET", "/v1/transactions?status=completed")
    check("book transfers are listed as completed", s == 200 and {i["rail"] for i in js} == {"book"}
          and len(js) == 2, str(js)[:200])
    s, _, _, _ = broker("GET", "/v1/payments?kind=transfer")
    check("a kind parameter on a type's path is refused (400)", s == 400, str(s))
    s, js, _, _ = broker("GET", "/v1/transactions?limit=2")
    check("list limit", s == 200 and len(js) == 2)
    s, _, _, _ = broker("GET", "/v1/transactions?limit=0")
    check("list limit 0 refused (400)", s == 400)
    s, _, _, _ = broker("GET", "/v1/payments?limit=0")
    check("... on a type's path too (400)", s == 400)

    start("Transactions: each type's path sees only that type")
    s, pay, _, _ = instr("payment", 444, "USD", R["Jane Doe"], R["Acme Supplies"], "typed-paths")
    pid = pay["id"]
    check("fetch at its own path", broker("GET", f"/v1/payments/{pid}")[0] == 200)
    s, _, _, _ = broker("GET", f"/v1/transfers/{pid}")
    check("a payment isn't found under /v1/transfers (404)", s == 404, str(s))
    s, _, _, _ = broker("GET", f"/v1/disbursements/{pid}")
    check("... nor under /v1/disbursements (404)", s == 404, str(s))
    s, _, _, _ = broker("GET", f"/v1/bill-payments/{pid}")
    check("... nor under /v1/bill-payments (404)", s == 404, str(s))
    s, _, _, _ = broker("POST", f"/v1/transfers/{pid}/cancel")
    check("and can't be cancelled there (404)", s == 404, str(s))
    check("... so it's still pending", broker("GET", f"/v1/transactions/{pid}")[1]["status"] == "pending")
    not_sent_yet(pid)
    s, js, _, _ = broker("POST", f"/v1/payments/{pid}/cancel")
    check("cancelled at its own path", s == 200 and js["status"] == "cancelled", str(s))
    s, _, _, _ = broker("POST", f"/v1/transactions/{pid}/result", {"status": "cancelled"}, auth=True, user="alice")
    check("the bank-result endpoint doesn't cancel (400)", s == 400, str(s))
    return R, I


def owner_tests():
    """Every account belongs to someone and every instruction records who submitted it. A
    user sees and uses only their own; an admin sees everything and alone freezes, closes
    or gives an account away."""
    start("Owners: accounts")
    dep = {"kind": "deposit", "account_type": "checking"}
    s, mine, text, _ = open_bank("Owner Olive", dep)
    check("an account is opened for whoever is signed in (regress-bot)",
          s == 201 and mine["owner"] == "regress-bot", f"{s} {text[:160]}")
    s, bobs, text, _ = broker("POST", "/v1/bank-accounts", {"name": "Bob Builder", "details": dep, "owner": "bob"},
                              user="alice")
    check("... and bob's for bob", s == 201 and bobs["owner"] == "bob", f"{s} {text[:160]}")
    s, bobs2, _, _ = broker("POST", "/v1/bank-accounts", {"name": "Bob Savings", "details": dep, "owner": "bob"},
                            user="alice")
    s, js, text, _ = broker("POST", "/v1/bank-accounts", {"name": "X", "details": dep, "owner": "regress-bot"},
                            user="bob")
    check("a user can't open an account at the Bank for someone else (403)", s == 403 and "admin" in text,
          f"{s} {text[:160]}")
    s, js, text, _ = broker("POST", "/v1/bank-accounts", {"name": "X", "details": dep, "owner": "bob"}, user="bob")
    check("... nor for themselves: the Bank opens them (403)", s == 403 and "open an account at this Bank" in text,
          f"{s} {text[:160]}")
    s, for_bob, text, _ = broker("POST", "/v1/bank-accounts", {"name": "Bob Gift", "details": dep, "owner": "bob"},
                                 user="alice")
    check("an admin opens one for someone else", s == 201 and for_bob["owner"] == "bob", f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", "/v1/bank-accounts", {"name": "X", "details": dep, "owner": "no one!"},
                           user="alice")
    check("... named by a valid user name (400)", s == 400, f"{s} {text[:160]}")
    s, js, _, _ = broker("GET", "/v1/accounts?limit=200")
    refs = {a["account_ref"] for a in js} if s == 200 else set()
    check("a user's list holds only their own accounts",
          s == 200 and mine["account_ref"] in refs and bobs["account_ref"] not in refs
          and all(a["owner"] == "regress-bot" for a in js), f"{s} {len(refs)}")
    s, _, _, _ = broker("GET", acct_path(bobs))
    check("... and someone else's is 404, as if it didn't exist", s == 404, str(s))
    s, js, _, _ = broker("GET", "/v1/accounts?limit=200", user="alice")
    owners = {a["owner"] for a in js} if s == 200 else set()
    check("an admin's list holds everyone's, with owners", s == 200 and {"bob", "regress-bot"} <= owners, str(owners))
    s, _, text, _ = broker("GET", "/v1/accounts", user=None)
    check("a web app must say who it's asking for, even to read (400)", s == 400, f"{s} {text[:120]}")

    start("Owners: what only admins do")
    s, _, text, _ = acct_status(mine, "frozen", user="regress-bot")
    check("a user can't freeze even their own account (403)", s == 403 and "admin" in text, f"{s} {text[:120]}")
    s, _, text, _ = broker("PUT", acct_path(mine) + "/owner", {"owner": "bob"})
    check("... nor give it away (403)", s == 403, f"{s} {text[:120]}")
    s, js, _, _ = acct_status(mine, "frozen")
    check("an admin freezes it", s == 200 and js["status"] == "frozen", str(s))
    acct_status(mine, "active")
    s, js, text, _ = broker("PUT", acct_path(bobs2) + "/owner", {"owner": "regress-bot"}, user="alice")
    check("an admin gives bob's savings to regress-bot", s == 200 and js["owner"] == "regress-bot", f"{s} {text[:160]}")
    row = psql("SELECT actor || '|' || detail FROM audit_log WHERE action = 'account.owner' ORDER BY id DESC LIMIT 1")
    check("... logged with both names", row == "alice|from bob to regress-bot", row)
    s, _, _, _ = broker("GET", acct_path(bobs2))
    check("... so regress-bot now sees it", s == 200, str(s))
    s, _, text, _ = broker("PUT", acct_path(bobs2) + "/owner", {"owner": "regress-bot"}, user="alice")
    check("... and giving it to the same owner again is 409", s == 409, f"{s} {text[:120]}")
    s, _, _, _ = broker("PUT", "/v1/bank-accounts/999999/owner", {"owner": "bob"}, user="alice")
    check("... and an account that doesn't exist is 404", s == 404, str(s))

    start("Owners: outside accounts, once per person")
    us = {"kind": "us_bank", "routing_number": "021000021", "account_number": "77700077", "account_type": "checking"}
    s, landlord, text, _ = open_ext("Landlord Larry", us)
    check("regress-bot adds the landlord's bank account", s == 201, f"{s} {text[:160]}")
    s, bl, text, _ = broker("POST", "/v1/external-accounts", {"name": "Landlord Larry", "details": us}, user="bob")
    check("bob adds the same one: allowed, it's his own entry", s == 201 and bl["owner"] == "bob", f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", "/v1/external-accounts", {"name": "Again", "details": us}, user="bob")
    check("... but not twice (409, naming only bob's own)", s == 409 and bl["account_ref"] in text
          and landlord["account_ref"] not in text, f"{s} {text[:160]}")
    s, _, text, _ = broker("PUT", acct_path(bl) + "/owner", {"owner": "regress-bot"}, user="alice")
    check("... and an admin can't give it to someone who already has it open (409)", s == 409, f"{s} {text[:160]}")
    s, bob_bill, text, _ = open_bill(B["Bob Water Co"]["id"], "5551234", user="bob")
    check("bob adds a bill: his own", s == 201 and bob_bill["owner"] == "bob", f"{s} {text[:160]}")
    PLAIN.add("5551234")
    s, _, text, _ = instr("bill_payment", 100, "USD", mine["account_ref"], bob_bill["account_ref"], "bob's bill")
    check("regress-bot can't pay bob's bill: it isn't one of theirs", s == 400 and "isn't one of yours" in text,
          f"{s} {text[:160]}")
    s, js, _, _ = broker("GET", "/v1/billing-accounts", user="bob")
    check("... and bob sees only his own bills", s == 200 and js and all(b["owner"] == "bob" for b in js), str(s))

    start("Owners: instructions")
    s, t, text, _ = instr("transfer", 500, "USD", bobs["account_ref"], for_bob["account_ref"], "bob's own", user="bob")
    check("bob moves money between his own accounts; it records him as the submitter",
          s == 201 and t["submitted_by"] == "bob", f"{s} {text[:160]}")
    s, _, text, _ = instr("transfer", 500, "USD", bobs["account_ref"], mine["account_ref"], "not mine")
    check("regress-bot can't pay from bob's account: it isn't one of theirs",
          s == 400 and "from account" in text and "isn't one of yours" in text, f"{s} {text[:160]}")
    s, _, text2, _ = instr("transfer", 500, "USD", "ACC-99999999", mine["account_ref"], "no such")
    check("... the same words as for one that doesn't exist", s == 400 and text2.replace("ACC-99999999", "X")
          == text.replace(bobs["account_ref"], "X"), f"{text2[:120]} | {text[:120]}")
    s, _, text, _ = instr("transfer", 500, "USD", mine["account_ref"], bobs["account_ref"], "to bob")
    check("... nor pay into it: someone else is paid through an outside account", s == 400
          and "to account" in text and "isn't one of yours" in text, f"{s} {text[:160]}")
    s, _, _, _ = broker("GET", f"/v1/transactions/{t['id']}")
    check("bob's transfer is 404 to regress-bot", s == 404, str(s))
    s, js, _, _ = broker("GET", "/v1/transactions?limit=200")
    check("... and not in its list", s == 200 and t["id"] not in {i["id"] for i in js}, str(s))
    s, js, _, _ = broker("GET", f"/v1/transactions/{t['id']}", user="alice")
    check("an admin sees it, and who submitted it", s == 200 and js["submitted_by"] == "bob", str(s))
    # An admin pays from bob's account into regress-bot's outside account: pending (ACH).
    s, a, text, _ = instr("payment", 700, "USD", bobs["account_ref"], landlord["account_ref"], "by alice", user="alice")
    check("an admin pays between anyone's accounts", s == 201 and a["submitted_by"] == "alice", f"{s} {text[:160]}")
    s, _, _, _ = broker("GET", f"/v1/transactions/{a['id']}")
    check("regress-bot sees it: it touches their account", s == 200, str(s))
    not_sent_yet(a["id"])
    s, _, text, _ = broker("POST", f"/v1/payments/{a['id']}/cancel")
    check("... but only whoever submitted it, or an admin, may cancel it (403)", s == 403, f"{s} {text[:120]}")
    s, _, _, _ = broker("POST", f"/v1/payments/{a['id']}/cancel", user="bob")
    check("... not bob either, though it's from his account (403)", s == 403, str(s))
    s, js, _, _ = broker("POST", f"/v1/payments/{a['id']}/cancel", user="alice")
    check("... the admin cancels it", s == 200 and js["status"] == "cancelled", str(s))
    s, js, _, _ = broker("GET", "/summary", user="bob")
    bank_count = sum(c["count"] for c in js["accounts"] if c["family"] == "bank") if s == 200 else -1
    check("bob's summary counts only his accounts", s == 200 and bank_count == int(
        psql("SELECT count(*) FROM bank_accounts WHERE owner = 'bob'")), f"{s} {bank_count}")
    s, js, _, _ = broker("GET", "/audit", user="bob")
    check("bob's audit log is only his own changes", s == 200 and js and {e["actor"] for e in js} == {"bob"},
          str({e["actor"] for e in js or []}))
    s, _, _, _ = broker("GET", "/audit?actor=alice", user="bob")
    check("... and he can't ask for someone else's (403)", s == 403, str(s))
    s, js, _, _ = broker("GET", "/audit?actor=bob", user="alice")
    check("an admin can", s == 200 and js and {e["actor"] for e in js} == {"bob"}, str(s))


def biller_switch_tests(R):
    """A biller paid by check until an admin adds its bank details: then by ACH, its
    pending checks too. Retired billers can't be chosen or paid."""
    start("Billers: from check to ACH")
    s, b, text, _ = add_biller("Brook Gardens HOA", "other", addr("3 Brook Ln", "Austin", "TX", "78701-1234"))
    check("a user adds a check-only biller (ZIP+4)", s == 201 and b["paid_by"] == "check", f"{s} {text[:160]}")
    s, bill, text, _ = open_bill(b["id"], "HOA-77")
    PLAIN.add("HOA77")
    s, p1, text, _ = instr("bill_payment", 15000, "USD", R["Jane Doe"], bill["account_ref"], "hoa dues")
    check("... its bills are paid by check", s == 201 and p1["rail"] == "check", f"{s} {text[:160]}")
    s, _, text, _ = broker("PATCH", f"/v1/billers/{b['id']}", {"name": "Brook Gardens"})
    check("only admins change a biller (403)", s == 403, f"{s} {text[:120]}")
    s, _, text, _ = broker("PATCH", f"/v1/billers/{b['id']}", {}, user="alice")
    check("... and a change must change something (400)", s == 400, f"{s} {text[:120]}")
    s, _, text, _ = broker("PATCH", f"/v1/billers/{b['id']}", {"bank": {"routing_number": "021000022",
                           "account_number": "9090909", "account_type": "checking"}}, user="alice")
    check("... with bank details that pass the checks (a bad routing number, 400)", s == 400
          and "9090909" not in text, f"{s} {text[:120]}")
    s, js, text, _ = broker("PATCH", f"/v1/billers/{b['id']}", {
        "name": "Brook Gardens Homeowners", "address": addr("4 Brook Ln", "Austin", "TX", "78701"),
        "bank": {"routing_number": "026009593", "account_number": "9090909", "account_type": "savings"}},
        user="alice")
    PLAIN.add("9090909")
    check("an admin renames it, moves it and adds its bank details: paid by ACH now",
          s == 200 and js["paid_by"] == "ach" and js["name"] == "Brook Gardens Homeowners"
          and js["address"]["line1"] == "4 Brook Ln" and js["bank"]["number_masked"] == "XXX0909"
          and "9090909" not in text, f"{s} {text[:200]}")
    s, js, _, _ = broker("GET", f"/v1/transactions/{p1['id']}")
    check("... and its pending check payment goes by ACH instead", js.get("rail") == "ach"
          and js.get("status") == "pending", str(js)[:160])
    s, p2, text, _ = instr("bill_payment", 2000, "USD", R["Jane Doe"], bill["account_ref"], "hoa fine")
    check("... as does the next payment", s == 201 and p2["rail"] == "ach", f"{s} {text[:120]}")
    _, acct, _, _ = broker("GET", f"/v1/billing-accounts/{bill['id']}")
    check("... and the bill says so (its biller's new name too)", acct["details"]["paid_by"] == "ach"
          and acct["details"]["biller_name"] == "Brook Gardens Homeowners", str(acct["details"]))
    row = psql(f"SELECT detail FROM audit_log WHERE action = 'biller.change' AND target = 'biller {b['id']}' "
               "ORDER BY id DESC LIMIT 1")
    check("... logged, naming who added it and no number",
          "paid by ACH and shared now, added by regress-bot (1 pending moved)" in row and "9090909" not in row, row)
    s, js, _, _ = broker("GET", f"/v1/billers/{b['id']}", user="bob")
    check("... shared now: bob finds it, and nobody owns it", s == 200 and "added_by" not in js
          and psql(f"SELECT added_by IS NULL FROM billers WHERE id = {b['id']}") == "t", f"{s} {str(js)[:120]}")
    for p in (p1, p2):
        set_status(p["id"], "cancelled")

    start("Billers: review and merge")
    bwc, wc_shared_bank = B["Bob Water Co"], {"routing_number": "026009593", "account_number": "4545454545",
                                              "account_type": "checking"}
    s, lw, _, _ = add_biller("Lakeview Water", "utility", addr("8 Reservoir Rd", "Lakeview", "OR", "97631"),
                             bank=wc_shared_bank, user="alice")
    PLAIN.add("4545454545")
    s, _, text, _ = add_biller("Lakeview Water", "utility", addr("9 Lake Rd", "Lakeview", "OR", "97631"), user="bob")
    check("adding a biller that's already shared finds the shared one (409)",
          s == 409 and f"biller {lw['id']}" in text, f"{s} {text[:160]}")
    # A copy made before the shared one existed: bob's, then the admin shares another.
    s, mine_copy, _, _ = add_biller("Hill Gas", "utility", addr("1 Hill Rd", "Bend", "OR", "97701"), user="bob")
    s, mine_bill, _, _ = open_bill(mine_copy["id"], "HG-42", user="bob")
    PLAIN.add("HG42")
    _, bob_dep, _, _ = broker("POST", "/v1/bank-accounts", {"name": "Bob Gas Money", "owner": "bob",
                              "details": {"kind": "deposit", "account_type": "checking"}}, user="alice")
    s, hp, text, _ = instr("bill_payment", 1200, "USD", bob_dep["account_ref"], mine_bill["account_ref"], "gas", user="bob")
    check("bob pays his private biller: by check", s == 201 and hp["rail"] == "check", f"{s} {text[:160]}")
    s, hg, _, _ = add_biller("Hill Gas", "utility", addr("1 Hill Rd", "Bend", "OR", "97701"),
                             bank=wc_shared_bank, user="alice")
    check("an admin adds the shared one (bob's private copy doesn't block it)", s == 201 and hg["paid_by"] == "ach",
          str(hg)[:160])
    s, js, _, _ = broker("GET", "/v1/billers?review=true", user="alice")
    check("the review list puts likely copies first, naming the shared biller",
          s == 200 and js and js[0]["id"] == mine_copy["id"] and js[0].get("duplicate_of") == hg["id"],
          str([(b["id"], b.get("duplicate_of")) for b in js][:4]))
    s, _, text, _ = broker("PATCH", f"/v1/billers/{mine_copy['id']}", {"bank": wc_shared_bank}, user="alice")
    check("clearing the copy is refused: one shared biller per name and ZIP (409, says merge)",
          s == 409 and "merge" in text and f"biller {hg['id']}" in text, f"{s} {text[:160]}")
    s, _, _, _ = broker("POST", f"/v1/billers/{mine_copy['id']}/merge", {"into": hg["id"]}, user="bob")
    check("only admins merge (403)", s == 403, str(s))
    for label, frm, into, want in (("into itself", mine_copy["id"], mine_copy["id"], 400),
                                   ("into a private biller", mine_copy["id"], bwc["id"], 409),
                                   ("a shared biller", hg["id"], lw["id"], 409),
                                   ("into a biller that isn't there", mine_copy["id"], 999999, 400)):
        s, _, text, _ = broker("POST", f"/v1/billers/{frm}/merge", {"into": into}, user="alice")
        check(f"refuse a merge {label} ({want})", s == want, f"{s} {text[:120]}")
    s, js, text, _ = broker("POST", f"/v1/billers/{mine_copy['id']}/merge", {"into": hg["id"]}, user="alice")
    check("an admin merges the copy into the shared biller", s == 200 and js["id"] == hg["id"], f"{s} {text[:160]}")
    _, acct, _, _ = broker("GET", f"/v1/billing-accounts/{mine_bill['id']}", user="bob")
    check("... bob's bill is with the shared biller now, paid by ACH",
          acct["details"]["biller_id"] == hg["id"] and acct["details"]["paid_by"] == "ach", str(acct["details"]))
    _, js, _, _ = broker("GET", f"/v1/transactions/{hp['id']}", user="alice")
    check("... and its pending check payment goes by ACH", js.get("rail") == "ach", str(js)[:120])
    s, js, _, _ = broker("GET", f"/v1/billers/{mine_copy['id']}", user="alice")
    check("... the copy is retired", s == 200 and js["status"] == "retired", str(js)[:120])
    s, _, _, _ = broker("POST", f"/v1/billers/{mine_copy['id']}/merge", {"into": hg["id"]}, user="alice")
    check("... and can't be merged twice (409)", s == 409, str(s))
    row = psql(f"SELECT detail FROM audit_log WHERE action = 'biller.merge' AND target = 'biller {mine_copy['id']}'")
    check("... logged with who added it", "added by bob" in row and "1 bills moved, 1 pending moved" in row, row)
    row = psql(f"SELECT merged_into FROM billers WHERE id = {mine_copy['id']}")
    check("... and it remembers where it went", row == str(hg["id"]), row)
    s, _, text, _ = open_bill(hg["id"], "HG-42", user="bob")
    check("bob can't add his merged bill's number again with the shared biller (409)",
          s == 409 and mine_bill["account_ref"] in text, f"{s} {text[:160]}")
    s, _, text, _ = open_bill(hg["id"], "hg42", user="bob")
    check("... written another way either", s == 409 and mine_bill["account_ref"] in text, f"{s} {text[:160]}")
    s, other, text, _ = open_bill(hg["id"], "HG-43", user="bob")
    check("... a different number is fine", s == 201, f"{s} {text[:160]}")
    PLAIN.add("HG43")
    s, _, text, _ = open_bill(hg["id"], "HG-42", user="alice")
    check("... and someone else may have the same number (bills are per owner)", s == 201, f"{s} {text[:160]}")
    set_status(hp["id"], "cancelled")

    start("Billers: retired")
    s, js, _, _ = broker("PATCH", f"/v1/billers/{b['id']}", {"status": "retired"}, user="alice")
    check("an admin retires a biller", s == 200 and js["status"] == "retired", str(s))
    s, js, _, _ = broker("GET", "/v1/billers?q=brook")
    check("... it's gone from users' searches", s == 200 and js == [], str(js)[:120])
    s, _, _, _ = broker("GET", f"/v1/billers/{b['id']}")
    check("... and from their lookups (404)", s == 404, str(s))
    s, js, _, _ = broker("GET", "/v1/billers?q=brook&status=retired", user="alice")
    check("admins still find it", s == 200 and [x["id"] for x in js] == [b["id"]], str(js)[:120])
    s, _, _, _ = broker("GET", "/v1/billers?status=retired")
    check("... users can't list retired ones (403)", s == 403, str(s))
    s, _, text, _ = open_bill(b["id"], "HOA-78")
    check("no new bills with a retired biller (400)", s == 400 and "isn't in the directory" in text, f"{s} {text[:120]}")
    s, _, text, _ = instr("bill_payment", 100, "USD", R["Jane Doe"], bill["account_ref"], "after retiring")
    check("... nor payments of the old ones (400)", s == 400 and "retired" in text, f"{s} {text[:120]}")

    start("Bills: a card issued elsewhere")
    issuer = B["Erstwhile Cards"]
    s, card_bill, text, _ = open_bill(issuer["id"], "4242 4242 4242 4242", nickname="My Visa")
    PLAIN.add("4242424242424242")
    check("a card from another bank is a bill: its issuer the biller, the card number masked",
          s == 201 and card_bill["details"]["number_masked"].endswith("4242")
          and "4242424242424242" not in text, f"{s} {text[:160]}")
    s, js, text, _ = instr("bill_payment", 3500, "USD", R["Jane Doe"], card_bill["account_ref"], "visa bill")
    check("... paid from Bill payments like any bill (by check, until the issuer has bank details)",
          s == 201 and js["rail"] == "check", f"{s} {text[:160]}")
    if s == 201:
        set_status(js["id"], "cancelled")


def book_payee_tests(R):
    """One place for payments and transfers (`/v1/instructions`), and paying someone at
    this Bank: they're added like any payee, as a US bank account with the Bank's routing
    number, and paid by book, at once, into their deposit account."""
    start("Instructions: payments and transfers in one place")
    body = lambda d, c, amount=100, ref="one place": {"amount_minor": amount, "currency": "USD",
                                                       "debtor_account": d, "creditor_account": c, "reference": ref}
    s, t, text, _ = broker("POST", "/v1/instructions", body(R["Jane Doe"], R["Acme Supplies"]))
    check("between two of one person's accounts it's a transfer", s == 201 and t["kind"] == "transfer",
          f"{s} {text[:160]}")
    _, bob_dep, _, _ = broker("POST", "/v1/bank-accounts", {"name": "Bob Book", "owner": "bob", "details": {
        "kind": "deposit", "account_type": "checking"}}, user="alice")
    _, bob_ext, _, _ = broker("POST", "/v1/external-accounts", {"name": "Bob Elsewhere 2", "details": {
        "kind": "us_bank", "routing_number": "021000021", "account_number": "7100710071",
        "account_type": "checking"}}, user="bob")
    s, p, text, _ = broker("POST", "/v1/instructions", body(R["Jane Doe"], bob_ext["account_ref"]), user="alice")
    check("... and to someone else's a payment", s == 201 and p["kind"] == "payment", f"{s} {text[:160]}")
    s, js, _, _ = broker("GET", "/v1/instructions?limit=200")
    kinds = {i["kind"] for i in js} if s == 200 else set()
    check("its list holds payments and transfers, nothing else", s == 200 and kinds <= {"payment", "transfer"}
          and t["id"] in {i["id"] for i in js}, str(kinds))
    bill = next((i for i in broker("GET", "/v1/bill-payments?limit=1")[1]), None)
    s, _, _, _ = broker("GET", f"/v1/instructions/{bill['id']}") if bill else (404, 0, 0, 0)
    check("... and a bill payment isn't in it (404)", s == 404, str(s))
    not_sent_yet(t["id"])
    s, js, _, _ = broker("POST", f"/v1/instructions/{t['id']}/cancel")
    check("cancel one there", s == 200 and js["status"] == "cancelled", str(s))
    s, _, text, _ = broker("POST", "/v1/instructions", dict(body(R["Jane Doe"], R["Acme Supplies"]), kind="payment"))
    check("the Broker decides the kind: a body that names one is refused (400)", s == 400, f"{s} {text[:120]}")
    s, _, text, _ = broker("POST", "/v1/instructions", body(R["Jane Doe"], R["City Power"]))
    check("a biller is paid from Bill payments, not here", s == 400 and "bill payment" in text, f"{s} {text[:160]}")
    set_status(p["id"], "cancelled")

    start("Paying someone at this Bank")
    sam = ISSUED.get("sam saver")
    check("(the test knows Sam Saver's deposit number, from the ACH file)", bool(sam))
    if not sam:
        return
    here = lambda name, number, user="bob": broker("POST", "/v1/external-accounts", {"name": name, "details": {
        "kind": "us_bank", "routing_number": BANK_ROUTING, "account_number": number,
        "account_type": "checking"}}, user=user)
    s, payee, text, _ = here("Sam at this Bank", sam)
    check("bob adds Sam (at this Bank) as a payee: an outside US bank account with this Bank's routing number",
          s == 201 and payee["account_ref"].startswith("EXT-") and payee["details"]["routing_number"] == BANK_ROUTING
          and sam not in text, f"{s} {text[:160]}")
    s, js, text, _ = broker("POST", "/v1/instructions", body(bob_dep["account_ref"], payee["account_ref"], 2_500,
                                                              "lunch"), user="bob")
    check("bob pays him: booked at once, a payment (Sam's money is regress-bot's)",
          s == 201 and js["rail"] == "book" and js["status"] == "completed" and js["kind"] == "payment",
          f"{s} {text[:200]}")
    pid = js.get("id") if s == 201 else None
    check("... with bob's payee as the creditor, and Sam's ACC- reference nowhere in bob's answer",
          s == 201 and js["creditor_account"] == payee["account_ref"] and R["Sam Saver"] not in text
          and "paid_into" not in js, text[:200])
    if pid:
        _, js, text, _ = broker("GET", f"/v1/transactions/{pid}", user="bob")
        check("... nor when bob reads it back", R["Sam Saver"] not in text and "paid_into" not in js, text[:200])
        s, js, _, _ = broker("GET", f"/v1/transactions/{pid}")
        check("regress-bot (Sam's owner) sees it, and which of its accounts it went into",
              s == 200 and js.get("paid_into") == R["Sam Saver"], str(js)[:200])
        check("... in its list too", pid in {i["id"] for i in broker("GET", "/v1/instructions?limit=200")[1]})
        s, js, _, _ = broker("GET", f"/v1/transactions/{pid}", user="alice")
        check("an admin sees where it went", js.get("paid_into") == R["Sam Saver"], str(js)[:200])
        row = psql(f"SELECT book_account || '|' || rail || '|' || status FROM payment_instructions WHERE id = {pid}")
        check("stored: the deposit, book, completed", row == f"{R['Sam Saver']}|book|completed", row)
        s, _, text, _ = broker("POST", f"/v1/instructions/{pid}/cancel", user="bob")
        check("... and, booked, it can't be cancelled (409)", s == 409, f"{s} {text[:120]}")
        s, fj, _, _ = req(P["instructions"], "GET", "/api/transfers")
        check("the Instructions page shows the admin where it went",
              any(r["id"] == str(pid) and r["to"]["detail"].startswith(f"into {R['Sam Saver']}") for r in fj["rows"]))
    s, _, text, _ = broker("POST", "/v1/instructions", body(payee["account_ref"], bob_dep["account_ref"]), user="bob")
    check("a payee at this Bank is only ever paid, never paid from (400)",
          s == 400 and "never paid from" in text, f"{s} {text[:160]}")
    s, nobody, _, _ = here("No One Here", "5550000001")
    s, _, text, _ = broker("POST", "/v1/instructions", body(bob_dep["account_ref"], nobody["account_ref"]), user="bob")
    check("a payee whose number no deposit here has is refused, naming nothing",
          s == 400 and "no open account here" in text and "ACC-" not in text, f"{s} {text[:160]}")
    sam_acct = next(a for a in broker("GET", "/v1/bank-accounts?limit=200")[1] if a["account_ref"] == R["Sam Saver"])
    acct_status(sam_acct, "frozen")
    s, _, text2, _ = broker("POST", "/v1/instructions", body(bob_dep["account_ref"], payee["account_ref"]), user="bob")
    check("... and so is one whose deposit is frozen, in the same words",
          s == 400 and text2.replace(payee["account_ref"], "X") == text.replace(nobody["account_ref"], "X"),
          f"{text2[:120]} | {text[:120]}")
    acct_status(sam_acct, "active")
    s, own, _, _ = here("Me, at Jane", ISSUED.get("jane doe", "0"), user="regress-bot")
    s, js, text, _ = broker("POST", "/v1/instructions", body(R["Sam Saver"], own["account_ref"]))
    check("regress-bot pays its own deposit through a payee: a transfer, booked",
          s == 201 and js["kind"] == "transfer" and js["rail"] == "book", f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", "/v1/instructions", body(R["Jane Doe"], own["account_ref"]))
    check("... but not from the deposit it matches (400)", s == 400 and "paid from" in text, f"{s} {text[:160]}")
    s, js, _, _ = req(P["instructions"], "POST", "/api/transfers", headers={"authorization": BOB_AUTH},
                      body={"amount": "4.00", "currency": "USD", "debtor_account": bob_dep["account_ref"],
                            "creditor_account": payee["account_ref"], "reference": "web lunch"})
    check("bob pays Sam on the page: a payment, booked on its date", s == 200 and js["message"].startswith("Payment #")
          and "booked that day" in js["message"], f"{s} {js}")
    if s == 200:
        books_due(js["id"])


def fx_tests(R):
    """Quotes and payments abroad. The mock's rates are fixed: USD -> GBP 0.79,
    USD -> JPY 150.25; the Bank's markup is 1%, so customers get 0.7821 and 148.7475."""
    start("FX: quotes")
    s, q, text, _ = quote(R["Jane Doe"], R["Thames Lettings"], send=10_000)
    check("quote $100.00 to a UK account: GBP at mid 0.79 less 1% = 0.7821, so £78.21",
          s == 201 and q["rate"] == "0.7821" and q["mid_rate"] == "0.79" and q["margin_bps"] == 100
          and q["source_amount_minor"] == 10_000 and q["source_currency"] == "USD"
          and q["target_amount_minor"] == 7_821 and q["target_currency"] == "GBP" and q["rail"] == "bacs",
          f"{s} {text[:300]}")
    check("... plus the Bank's flat Bacs fee of $5.00", s == 201 and q.get("fee_minor") == 500, str(q)[:200])
    if s == 201:
        check("... kept with the quote", psql(f"SELECT fee_minor FROM fx_quotes WHERE id = '{q['id']}'") == "500")
    if s == 201:
        held = (datetime.datetime.fromisoformat(q["expires_at"].replace("Z", "+00:00"))
                - datetime.datetime.fromisoformat(q["quoted_at"].replace("Z", "+00:00"))).total_seconds()
        check("... held for two minutes", abs(held - 120) < 1, str(held))
        check("... with an id that can't be guessed", re.fullmatch(r"Q-[0-9a-f]{32}", q["id"]) is not None, q["id"])
    s, tk, text, _ = open_ext("Tokyo Trading", {"kind": "other_bank", "country": "JP", "bic": "MHCBJPJT",
                                                "account_number": "7654321"}, "JPY")
    check("(a wire account in Japan, in yen)", s == 201, f"{s} {text[:160]}")
    PLAIN.add("7654321")
    R["Tokyo Trading"] = tk.get("account_ref") if s == 201 else None
    s, q, text, _ = quote(R["Jane Doe"], R["Tokyo Trading"], send=10_000)
    check("yen have no decimals: $100.00 at 148.7475 = ¥14,874.75, rounded to ¥14,875",
          s == 201 and q["target_amount_minor"] == 14_875 and q["rail"] == "wire", f"{s} {text[:300]}")
    check("... a wire's fee is $25.00", s == 201 and q.get("fee_minor") == 2_500, str(q)[:200])
    s, q, text, _ = quote(R["Jane Doe"], R["Tokyo Trading"], receive=15_000)
    check("... or say what arrives: ¥15,000 costs $100.84 (15000 / 148.7475 = 100.8420)",
          s == 201 and q["source_amount_minor"] == 10_084 and q["target_amount_minor"] == 15_000,
          f"{s} {text[:300]}")
    s, q, text, _ = quote(R["Jane Doe"], R["Café Lumière"], receive=1)
    check("... a cent abroad still costs at least a cent", s == 201 and q["source_amount_minor"] == 1, text[:200])

    def bad_quote(label, status, contains, **kw):
        body = dict(d=R["Jane Doe"], c=R["Thames Lettings"], send=100)
        body.update(kw)
        s, _, text, _ = quote(**body)
        check(f"refuse a quote {label} ({status})", s == status and contains.lower() in text.lower(),
              f"{s} {text[:200]}")
    bad_quote("with both amounts", 400, "one of them", receive=100)
    bad_quote("with neither amount", 400, "one of them", send=None)
    bad_quote("for nothing", 400, "amount", send=0)
    bad_quote("to an account at home", 400, "nothing to quote", c=R["Acme Supplies"])
    bad_quote("between two of the Bank's own accounts", 400, "nothing to quote", c=R["Sam Saver"])
    bad_quote("to an account that isn't there", 400, "isn't one of yours", c="EXT-99999999")
    bad_quote("from a frozen account", 400, "frozen", d=R["Frozen Fiona"])
    bad_quote("to a closed account", 400, "closed", c=R["Close Me UK"])
    bad_quote("over the Bacs limit", 400, "Bacs", receive=2_000_000_001, send=None)
    bad_quote("for a wire over $10,000,000", 400, "at most", c=R["Tokyo Trading"], send=1_000_000_001)
    s, _, _, _ = broker("POST", "/v1/fx/quotes", {"debtor_account": R["Jane Doe"],
                                                  "creditor_account": R["Thames Lettings"], "send_amount_minor": 1},
                        token=TOKEN)
    check("the Settlement app can't ask for quotes (403)", s == 403, str(s))

    start("FX: taking a quote")
    s, q, _, _ = quote(R["Jane Doe"], R["Tokyo Trading"], receive=15_000)
    s, w, text, _ = instr("payment", 15_000, "JPY", R["Jane Doe"], R["Tokyo Trading"], "wire to Tokyo",
                          quote=q["id"])
    good = (s == 201 and w["rail"] == "wire" and w["status"] == "pending" and w["amount_minor"] == 15_000
            and w["currency"] == "JPY" and w.get("fx", {}).get("source_amount_minor") == 10_084
            and w["fx"]["rate"] == "148.7475" and w["fx"]["mid_rate"] == "150.25" and w["fx"]["quote_id"] == q["id"])
    check("a wire, at its quote: ¥15,000 for $100.84 at 148.7475, pending", good, f"{s} {text[:400]}")
    if s == 201:
        row = psql(f"SELECT source_amount_minor, source_currency, fx_rate, fx_margin_bps, fx_quote_id "
                   f"FROM payment_instructions WHERE id = {w['id']}")
        check("... the rate is kept exactly (NUMERIC 18,8)", row == f"10084|USD|148.74750000|100|{q['id']}", row)
        used = psql(f"SELECT used_at IS NOT NULL FROM fx_quotes WHERE id = '{q['id']}'")
        check("... and the quote is used up", used == "t", used)
        n = psql(f"SELECT count(*) FROM audit_log WHERE target = 'instruction {w['id']}' "
                 f"AND detail LIKE '%at 148.7475 plus a fee of 25.00 USD (quote {q['id']};%'")
        check("... and the log says at what rate, and the fee", n == "1", n)
        s2, _, text, _ = instr("payment", 15_000, "JPY", R["Jane Doe"], R["Tokyo Trading"], "again", quote=q["id"])
        check("a quote can't be used twice (409)", s2 == 409 and "used" in text, f"{s2} {text[:160]}")
        set_status(w["id"], "cancelled")
    s, q, _, _ = quote(R["Jane Doe"], R["Thames Lettings"], send=10_000)
    s2, _, text, _ = instr("payment", 7_821, "GBP", R["Jane Doe"], R["Thames Lettings"], "alice's", quote=q["id"],
                           user="alice")
    check("someone else's quote is refused, even for an admin who may use the accounts (403)",
          s2 == 403 and "someone else" in text, f"{s2} {text[:160]}")
    s2, _, text, _ = instr("payment", 7_821, "GBP", R["Jane Doe"], R["Thames Lettings"], "bob's", quote=q["id"],
                           user="bob")
    check("... and a user can't get as far as the quote with someone else's accounts (400)",
          s2 == 400 and "isn't one of yours" in text, f"{s2} {text[:160]}")
    s2, _, text, _ = instr("payment", 7_822, "GBP", R["Jane Doe"], R["Thames Lettings"], "more", quote=q["id"])
    check("a payment for another amount than its quote is refused (400)", s2 == 400 and "78.21" in text,
          f"{s2} {text[:160]}")
    s2, _, text, _ = instr("payment", 7_821, "GBP", R["Sam Saver"], R["Thames Lettings"], "other", quote=q["id"])
    check("... and from another account (400)", s2 == 400 and "accounts" in text, f"{s2} {text[:160]}")
    psql(f"UPDATE fx_quotes SET quoted_at = now() - interval '3 minutes', "
         f"expires_at = now() - interval '1 minute' WHERE id = '{q['id']}'")
    s2, _, text, _ = instr("payment", 7_821, "GBP", R["Jane Doe"], R["Thames Lettings"], "late", quote=q["id"])
    check("an expired quote is refused (409)", s2 == 409 and "expired" in text, f"{s2} {text[:160]}")
    s2, _, text, _ = instr("payment", 100, "USD", R["Jane Doe"], R["Acme Supplies"], "ach", quote=q["id"])
    check("a payment at home can't take a quote (400)", s2 == 400 and "only payments abroad" in text,
          f"{s2} {text[:160]}")
    s2, _, text, _ = instr("payment", 100, "GBP", R["Jane Doe"], R["Thames Lettings"], "made up",
                           quote="Q-" + "0" * 32)
    check("a quote that doesn't exist is refused (400)", s2 == 400 and "no quote" in text, f"{s2} {text[:160]}")
    s2, _, text, _ = instr("payment", 100, "GBP", R["Jane Doe"], R["Thames Lettings"], "junk", quote="'; DROP")
    check("... and so is one that isn't a quote id (400)", s2 == 400, f"{s2} {text[:160]}")
    n = psql("SELECT count(*) FROM payment_instructions WHERE rail = 'wire' AND fx_quote_id IS NULL")
    check("every wire has its quote", n == "0", n)
    try:
        psql("INSERT INTO payment_instructions (kind, amount_minor, currency, debtor_account, creditor_account, "
             f"reference, rail, status, fx_rate, submitted_by, payment_date, sends_on) VALUES ('payment', 1, 'JPY', "
             f"'{R['Jane Doe']}', '{R['Tokyo Trading']}', 'half', 'wire', 'pending', 1, 'regress-bot', "
             "current_date + 7, current_date)")
        check("the database refuses half the FX details", False, "inserted")
    except RuntimeError as e:
        check("the database refuses half the FX details", "fx_all_or_nothing" in str(e), str(e)[:200])


def wait_final(ids, seconds=30):
    """Wait for the instructions to get their bank results; returns id -> instruction."""
    deadline = time.time() + seconds
    while True:
        got = {i: broker("GET", f"/v1/transactions/{i}")[1] for i in ids}
        if all(g and g["status"] in ("completed", "failed") for g in got.values()) or time.time() > deadline:
            return got
        time.sleep(1)


def correspondent_tests(R, I, outbox):
    corr = {"authorization": f"Bearer {CORRESPONDENT_TOKEN}"}
    start("Correspondent: files go to it")
    s, js, _, _ = broker("GET", "/settlement", auth=True)
    sent = [b for b in js["batches"] if b["rail"] in ("bacs", "sepa") and b["status"] == "written"]
    check("the Bacs and SEPA files were sent: each batch keeps the correspondent's id for its file",
          len(sent) >= 2 and all(re.fullmatch(r"F-[0-9a-f]{16}", b.get("correspondent_file_id") or "") for b in sent),
          str(sent)[:300])
    ach = [b for b in js["batches"] if b["rail"] == "ach" and b["status"] == "written"]
    check("... and ACH files weren't", ach and all(b.get("correspondent_file_id") is None for b in ach))
    s, rj, text, _ = open_ext("REJECT ME", {"kind": "other_bank", "country": "JP", "bic": "MHCBJPJT",
                                            "account_number": "1112223"}, "JPY")
    PLAIN.add("1112223")
    check("(a payee the mock's banks turn down)", s == 201, f"{s} {text[:160]}")
    wires = {}
    for label, amt, cur, c in [("ok", 15_000, "JPY", R["Tokyo Trading"]), ("closed", 50_013, "CAD", R["Maple Ltd"]),
                               ("rejected", 2_000, "JPY", rj.get("account_ref"))]:
        s, w, text, _ = fx_instr("payment", amt, cur, R["Jane Doe"], c, f"wire {label}")
        check(f"(a wire: {label})", s == 201 and w["rail"] == "wire", f"{s} {text[:200]}")
        wires[label] = w if s == 201 else {}
    s, q = write_file("wire")
    _, text = outbox_file(outbox, "wire", int(q["written"])) if "written" in q else (None, "")
    check("Wire: the file is written and sent", bool(text), str(q))
    if wires.get("ok"):
        s, _, msg, _ = set_status(wires["ok"]["id"], "completed")
        check("a person can't record a wire's result: the correspondent reports it (409)",
              s == 409 and "correspondent" in msg, f"{s} {msg[:160]}")
        s, ov, _, _ = req(P["settlement"], "GET", "/api/overview")
        aw = next((a for a in ov["awaiting"] if a["id"] == str(wires["ok"]["id"])), None)
        check("... and the Settlement page offers no buttons for it", (aw and aw["from_correspondent"])
              or wires["ok"]["id"] not in [i["id"] for i in broker("GET", "/v1/transactions?status=submitted")[1]])
    try:
        root = ET.fromstring(text or "<x/>")
        ns = {"p": root.tag.split("}")[0][1:]}
        amts = {(e.get("Ccy"), e.text) for e in root.iter(f"{{{ns['p']}}}InstdAmt")}
        check("Wire: pain.001.001.09, each amount in its own currency's decimals (¥ have none)",
              ns["p"].endswith("pain.001.001.09") and amts == {("JPY", "15000"), ("CAD", "500.13"), ("JPY", "2000")},
              str(amts))
        others = [e.text for e in root.iter(f"{{{ns['p']}}}Id")]
        check("Wire: paid from the nostro in each currency, at the correspondent",
              "PST-NOSTRO-JPY" in others and "PST-NOSTRO-CAD" in others and "<BICFI>MOCKUS33XXX</BICFI>" in text,
              str(others))
        check("Wire: to the beneficiary's bank and account", "<BICFI>MHCBJPJT</BICFI>" in text
              and "<BICFI>ROYCCAT2</BICFI>" in text and "7654321" in others and "0001234567" in others)
        check("Wire: never the customer's own account", not any(n in text for n in ISSUED.values()))
    except ET.ParseError as e:
        check("Wire: parses as XML", False, str(e))

    start("Correspondent: results")
    ids = [i["id"] for i in I.get("bacs", []) + I.get("sepa", [])] + [w["id"] for w in wires.values() if w]
    got = wait_final(ids)
    check("Settlement collects the correspondent's results by itself",
          all(g["status"] in ("completed", "failed") for g in got.values()),
          str({i: g["status"] for i, g in got.items()}))
    check("... Bacs and SEPA payments completed",
          all(got[i["id"]]["status"] == "completed" for i in I.get("bacs", []) + I.get("sepa", [])))
    if all(wires.values()):
        ok, closed, rejected = (got[wires[k]["id"]] for k in ("ok", "closed", "rejected"))
        check("... a wire completed", ok["status"] == "completed" and "failure_reason" not in ok, str(ok)[:200])
        check("... an amount ending in .13 failed: \"account closed\"",
              closed["status"] == "failed" and closed.get("failure_reason") == "account closed", str(closed)[:300])
        check("... a payee called REJECT ME failed: \"beneficiary bank rejected\"",
              rejected["status"] == "failed" and rejected.get("failure_reason") == "beneficiary bank rejected",
              str(rejected)[:300])
        check("the rate stays the one quoted: ¥15,000 for $100.84 at 148.7475",
              ok["fx"]["rate"] == "148.7475" and ok["fx"]["source_amount_minor"] == 10_084, str(ok.get("fx")))
    n = psql("SELECT count(*) FROM audit_log WHERE actor = 'settlement-app' AND via = 'settlement' "
             "AND action = 'instruction.status'")
    check("... logged as the Settlement app's own", int(n or 0) >= len(ids), n)
    n = psql("SELECT count(*) FROM audit_log WHERE detail = 'submitted → failed: account closed'")
    check("... with the reason", n == "1", n)
    s, _, text, _ = broker("POST", f"/v1/transactions/{ids[0]}/result", {"status": "completed", "reason": "x"},
                           auth=True, user="alice")
    check("only a failed result has a reason (400)", s == 400, f"{s} {text[:120]}")

    start("Correspondent: an upload whose answer is lost")
    s, lose, text, _ = open_ext("LOSE THE ANSWER", {"kind": "eu_bank", "iban": "AT611904300234573201"})
    PLAIN.add("AT611904300234573201")
    check("(a payee whose file the mock takes, then answers 503 as if the reply were lost)",
          s == 201, f"{s} {text[:160]}")
    s, lp, text, _ = fx_instr("payment", 1_500, "EUR", R["Jane Doe"], lose.get("account_ref"), "lost answer")
    check("(a SEPA payment to it)", s == 201 and lp["rail"] == "sepa", f"{s} {text[:160]}")
    s, q = write_file("sepa")
    batch = [b for b in broker("GET", "/settlement", auth=True)[1]["batches"] if str(b["id"]) == q.get("written")]
    check("no answer to the upload: Settlement asks the correspondent, which has the file, so the batch is "
          "written (not released and sent again)",
          batch and batch[0]["status"] == "written"
          and re.fullmatch(r"F-[0-9a-f]{16}", batch[0].get("correspondent_file_id") or ""), f"{q} {str(batch)[:300]}")
    if batch:
        s, found, _, _ = req(P["correspondent"], "GET",
                             "/files?name=" + urllib.parse.quote(batch[0]["file_name"]), headers=corr)
        check("... the correspondent finds it by its name, with the same id",
              s == 200 and found["file_id"] == batch[0]["correspondent_file_id"], f"{s} {found}")
    s, _, _, _ = req(P["correspondent"], "GET", "/files?name=never-sent.xml", headers=corr)
    check("... and a name it never got is 404", s == 404, str(s))
    check("... asking needs the token (401)", req(P["correspondent"], "GET", "/files?name=x")[0] == 401)
    if s == 201 or lp:
        got = wait_final([lp["id"]])[lp["id"]]
        check("... and the payment completes, once", got["status"] == "completed", str(got)[:200])

    start("Correspondent: the nostro accounts")
    s, nos, text, _ = req(P["correspondent"], "GET", "/nostro", headers=corr)
    paid = {a["currency"]: a["opening_minor"] - a["balance_minor"] for a in (nos or {}).get("accounts", [])}
    rows = psql("SELECT currency, sum(amount_minor) FROM payment_instructions "
                "WHERE rail IN ('bacs', 'sepa', 'wire') AND status = 'completed' GROUP BY currency")
    want = {c: int(v) for c, v in (r.split("|") for r in rows.splitlines() if r)}
    check("each nostro is down by exactly what completed in its currency",
          s == 200 and want and all(paid.get(c, 0) == want.get(c, 0) for c in set(paid) | set(want)),
          f"paid {paid}, completed {want}")
    check("... and failed payments took nothing (no CAD left the nostro)", paid.get("CAD") == 0, str(paid))
    check("the nostro needs the token (401)", req(P["correspondent"], "GET", "/nostro")[0] == 401)
    s, _, page, _ = req(P["correspondent"], "GET", "/")
    check("the mock's page says it's a MOCK, with the balances", s == 200 and "MOCK" in page and "JPY" in page)

    start("Correspondent: a restart forgets nothing")
    files_before = re.search(r"(\d+) file\(s\) received", page)
    nos = req(P["correspondent"], "GET", "/nostro", headers=corr)[1]
    restart("correspondent")
    check("the mock starts again", wait_up(P["correspondent"]))
    s, nos2, _, _ = req(P["correspondent"], "GET", "/nostro", headers=corr)
    check("... with the same nostro accounts, entries and all", s == 200 and nos2 == nos,
          f"{s} {str(nos2)[:200]}")
    s, _, page2, _ = req(P["correspondent"], "GET", "/")
    files_after = re.search(r"(\d+) file\(s\) received", page2)
    check("... and the same files", files_before and files_after and files_before[1] == files_after[1]
          and int(files_after[1]) > 0, f"{files_before and files_before[0]} / {files_after and files_after[0]}")
    if batch:
        fid = batch[0]["correspondent_file_id"]
        s, found, _, _ = req(P["correspondent"], "GET",
                             "/files?name=" + urllib.parse.quote(batch[0]["file_name"]), headers=corr)
        check("... a file it took before is still found by name, with its id",
              s == 200 and found["file_id"] == fid, f"{s} {found}")
        s, res, _, _ = req(P["correspondent"], "GET", f"/files/{fid}/results", headers=corr)
        check("... and still answered: done, its payment completed",
              s == 200 and res["status"] == "done" and [p["completed"] for p in res["payments"]] == [True],
              f"{s} {str(res)[:200]}")
    state = open(os.path.join(MOCK_STATE, "state.json"), encoding="utf-8").read()
    check("what it keeps holds no account numbers", not [p for p in PLAIN if p in state],
          str([p for p in PLAIN if p in state]))
    check("... and no temporary file is left", not os.path.exists(os.path.join(MOCK_STATE, "state.json.tmp")))

    start("Correspondent: booked at its rate, and reconciled")
    ok = got_ok = None
    if wires.get("ok"):
        ok = wires["ok"]
        got_ok = broker("GET", f"/v1/transactions/{ok['id']}")[1]
        check("a completed wire says what its yen cost: at the correspondent's 150.25, $99.83",
              got_ok.get("settled") == {"rate": "150.25", "usd_minor": 9_983}, str(got_ok.get("settled")))
        lines = psql("SELECT account || ' ' || currency || ' ' || amount_minor FROM ledger_lines l "
                     f"JOIN ledger_entries e ON e.id = l.entry_id WHERE e.instruction_id = {ok['id']} ORDER BY l.id")
        check("... booked so: Jane pays the $100.84 quoted and the $25.00 wire fee, the yen cost $99.83, "
              "the $1.01 between is the Bank's exchange gain, the fee its income, and the yen leave the JPY nostro",
              lines.splitlines() == [f"{R['Jane Doe']} USD -12584", "GL:fx-conversion USD 9983",
                                     "GL:fx-gain-loss USD 101", "GL:fee-income USD 2500",
                                     "GL:fx-conversion JPY -15000", "GL:nostro:jpy JPY 15000"], lines)
        n = psql("SELECT count(*) FROM audit_log WHERE target = 'instruction " + str(ok["id"]) + "' AND detail = "
                 "'submitted → completed, at the correspondent''s rate 150.25: cost 99.83 USD, quoted 100.84 USD'")
        check("... and logged with the rate and both amounts", n == "1", n)
    s, _, text, _ = broker("POST", f"/v1/transactions/{ids[0]}/result", {"status": "completed"}, auth=True,
                           user=None)
    check("a payment abroad's result without what its currency cost is refused (400)",
          s == 400 and "conversion" in text, f"{s} {text[:160]}")
    ach_id = I["ach"][0]["id"] if I.get("ach") else ids[0]
    s, _, text, _ = broker("POST", f"/v1/transactions/{ach_id}/result",
                           {"status": "completed", "conversion": {"rate": "1", "usd_minor": 5}}, auth=True, user="alice")
    check("... and one at home with a conversion (400)", s == 400 and "only a completed payment abroad" in text,
          f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", f"/v1/transactions/{ids[0]}/result",
                           {"status": "completed", "conversion": {"rate": "-1", "usd_minor": 5}}, auth=True, user=None)
    check("... or a rate that isn't one (400)", s == 400 and "rate" in text, f"{s} {text[:160]}")
    s, nl, text, _ = broker("GET", "/settlement/nostro?since=2000-01-01T00:00:00Z", auth=True)
    check("the Broker lists the ledger's nostro movements (Settlement token), signed as the statement",
          s == 200 and ok and {"instruction_id": ok["id"], "currency": "JPY", "amount_minor": -15_000}.items()
          <= next((x for x in nl["lines"] if x["instruction_id"] == ok["id"]), {}).items(), f"{s} {text[:300]}")
    check("... with the exchange gain so far", s == 200 and nl["fx_gain_loss_minor"] > 0, str(nl.get("fx_gain_loss_minor")))
    check("... and only to the Settlement app (403)", broker("GET", "/settlement/nostro?since=2000-01-01T00:00:00Z")[0] == 403)
    s, ov, _, _ = req(P["settlement"], "GET", "/api/overview")
    check("the Settlement page: the nostro accounts match the ledger, payment for payment",
          s == 200 and ov["nostro"] and ov["nostro"]["differences"] == 0 and ov["nostro"]["fx_gain_loss"],
          str(ov and (ov["nostro"], ov["nostro_error"]))[:400])
    # A booking the correspondent never made: the failed CAD wire, as if it had been paid.
    closed = wires.get("closed") or {}
    if closed:
        psql("BEGIN; INSERT INTO ledger_entries (kind, instruction_id, actor, memo) VALUES "
             f"('settled', {closed['id']}, 'regression', 'a booking the correspondent never made'); "
             "INSERT INTO ledger_lines (entry_id, account, currency, amount_minor) VALUES "
             "(currval('ledger_entries_id_seq'), 'GL:nostro:cad', 'CAD', 500), "
             "(currval('ledger_entries_id_seq'), 'GL:fx-conversion', 'CAD', -500); COMMIT;")
        s, ov, _, _ = req(P["settlement"], "GET", "/api/overview")
        n = (ov or {}).get("nostro") or {}
        diffs = [d for c in n.get("rows", []) for d in c["differences"]]
        check("a ledger booking the correspondent's statement doesn't have is flagged on the page",
              n.get("differences") == 1
              and f"#{closed['id']}: the ledger moved -5.00 CAD, the correspondent's statement nothing" in diffs,
              str(n)[:500])
        logged = False
        for _ in range(20):
            log = open(os.path.join(WORK, "settlement.log"), encoding="utf-8", errors="replace").read()
            if "don't match the correspondent's statement" in log:
                logged = True
                break
            time.sleep(0.5)
        check("... and logged by the poller (payments abroad keep going)", logged)
        psql(f"DELETE FROM ledger_lines WHERE entry_id IN (SELECT id FROM ledger_entries "
             f"WHERE instruction_id = {closed['id']}); DELETE FROM ledger_entries WHERE instruction_id = {closed['id']}")
        s, ov, _, _ = req(P["settlement"], "GET", "/api/overview")
        check("... and the page is clean again once it's gone", (ov.get("nostro") or {}).get("differences") == 0)

    start("Correspondent: refused files")
    s, _, text, _ = req(P["correspondent"], "POST", "/files", headers=corr,
                        body={"rail": "sepa", "file_name": "bad.xml", "contents": "<Document/>"})
    check("the mock refuses a malformed file (400)", s == 400 and "pain.001" in text, f"{s} {text[:160]}")
    s, p, text, _ = fx_instr("payment", 4242, "EUR", R["Jane Doe"], R["Belgique SA"], "refused file")
    check("(a SEPA payment for a Settlement app that names the wrong bank)", s == 201, f"{s} {text[:160]}")
    s, q = write_file("sepa", port=P["wrongbic"])
    check("a file the correspondent refuses isn't written: its batch is released", "failed" in q, str(q))
    batch = [b for b in broker("GET", "/settlement", auth=True)[1]["batches"] if str(b["id"]) == q.get("failed")]
    check("... with the correspondent's reason", batch and batch[0]["status"] == "released"
          and "debtor agent" in (batch[0]["error"] or ""), str(batch)[:300])
    left = os.listdir(os.path.join(WORK, "outbox-wrongbic", "sepa")) \
        if os.path.isdir(os.path.join(WORK, "outbox-wrongbic", "sepa")) else []
    check("... the unsent file is taken out of the outbox", left == [], str(left))
    if s == 201 or p:
        check("... and the payment is pending again", broker("GET", f"/v1/transactions/{p['id']}")[1]["status"]
              == "pending")
        set_status(p["id"], "cancelled")


def web_fx_tests(R):
    start("Pages: paying abroad")
    ft = "/api/transfers"
    s, js, _, _ = req(P["instructions"], "GET", ft)
    labels = {c["account_ref"]: c["label"] for c in (js or {}).get("to_choices", [])}
    check("Funds Transfer marks each payee abroad with its fee",
          s == 200 and labels.get(R["Thames Lettings"], "").endswith("· abroad: 5.00 USD fee")
          and labels.get(R["Tokyo Trading"], "").endswith("· abroad: 25.00 USD fee")
          and "abroad" not in labels.get(R["Jane Doe"], ""), str(s))
    form = {"amount": "100.00", "currency": "USD", "debtor_account": R["Jane Doe"],
            "creditor_account": R["Thames Lettings"], "reference": "rent abroad"}
    s, js, _, _ = req(P["instructions"], "POST", ft, body=form)
    q = (js or {}).get("quote") or {}
    q1 = q.get("quote_id")
    check("a payee abroad: a quote to confirm, not a payment",
          s == 200 and js["step"] == "quote" and q1 and re.fullmatch(r"Q-[0-9a-f]{32}", q1), f"{s} {js}")
    check("... you send $100.00, they receive £78.21, at 0.7821 (mid 0.79, less 1.00%)",
          q.get("send") == "100.00" and q.get("receive") == "78.21" and q.get("target_currency") == "GBP"
          and q.get("rate") == "0.7821" and q.get("mid_rate") == "0.79" and q.get("margin") == "1.00%"
          and q.get("rail") == "Bacs, through the correspondent bank", str(q))
    check("... plus the $5.00 Bacs fee: $105.00 leaves the account",
          q.get("fee") == "5.00" and q.get("total") == "105.00", str(q))
    check("... with both accounts by name, and when the rate runs out",
          "Thames Lettings" in q.get("to", "") and "Jane Doe" in q.get("from", "")
          and re.fullmatch(r"\d\d:\d\d:\d\d", q.get("expires", "")), str(q))
    n = broker("GET", "/v1/instructions?status=pending&limit=200")[1]
    check("... and nothing is paid yet", not any(i["reference"] == "rent abroad" for i in n))
    s, js2, _, _ = req(P["instructions"], "POST", ft, body=dict(form, amount="50", currency="GBP"))
    q2_ = (js2 or {}).get("quote") or {}
    check("... or give what arrives: £50.00 costs $63.93 (50 / 0.7821)",
          s == 200 and q2_.get("receive") == "50.00" and q2_.get("send") == "63.93" and q2_.get("total") == "68.93",
          str(js2)[:300])
    s, js3, _, _ = req(P["instructions"], "POST", ft, body=dict(form, currency="EUR"))
    check("... in neither currency, it says which to use (400)",
          s == 400 and "Give the amount in USD" in js3["message"] and "GBP" in js3["message"], f"{s} {js3}")
    confirm = {k: q.get(k) for k in ("quote_id", "amount_minor", "currency", "debtor_account",
                                     "creditor_account", "reference", "idempotency_key")}
    s, js, _, _ = req(P["instructions"], "POST", f"{ft}/confirm", body=confirm)
    made = int(js["id"]) if s == 200 and js.get("step") == "created" else None
    got = broker("GET", f"/v1/transactions/{made}")[1] if made else {}
    check("Confirm and pay: the payment is made at the quote, with its fee",
          made and got["rail"] == "bacs" and got["amount_minor"] == 7_821 and got["fx"]["quote_id"] == q1
          and got["fx"]["source_amount_minor"] == 10_000 and got["fx"]["fee_minor"] == 500,
          f"{s} {js} {str(got)[:200]}")
    if made:
        n = psql(f"SELECT fx_fee_minor FROM payment_instructions WHERE id = {made}")
        check("... kept on the instruction", n == "500", n)
    s, js4, _, _ = req(P["instructions"], "POST", f"{ft}/confirm", body=dict(confirm, idempotency_key=str(uuid.uuid4())))
    q2 = ((js4 or {}).get("quote") or {}).get("quote_id")
    check("confirming the same quote again offers a fresh one instead",
          s == 200 and js4["step"] == "quote" and "has been used" in (js4["notice"] or "") and q2 and q2 != q1,
          f"{s} {js4}")
    psql(f"UPDATE fx_quotes SET quoted_at = now() - interval '3 minutes', expires_at = now() - interval '1 minute' "
         f"WHERE id = '{q2}'")
    s, js5, _, _ = req(P["instructions"], "POST", f"{ft}/confirm",
                       body=dict(confirm, quote_id=q2, idempotency_key=str(uuid.uuid4())))
    q5 = (js5 or {}).get("quote") or {}
    q3 = q5.get("quote_id")
    check("a quote that ran out: a fresh one, for the same amount received",
          s == 200 and "expired" in (js5.get("notice") or "") and q3 and q3 not in (q1, q2)
          and q5.get("receive") == "78.21", f"{s} {js5}")
    s, js6, _, _ = req(P["instructions"], "POST", f"{ft}/confirm",
                       body=dict(confirm, amount_minor="7822", quote_id=q3, idempotency_key=str(uuid.uuid4())))
    check("a confirm that doesn't match its quote is refused (400)", s == 400, f"{s} {js6}")
    s, js7, _, _ = req(P["instructions"], "GET", f"{ft}?status=pending")
    check("the list says what it cost and at what rate",
          any(r["fx_note"] and "for 100.00 USD + 5.00 USD fee at 0.7821" in r["fx_note"] for r in js7["rows"]), "")
    s, js8, _, _ = req(P["instructions"], "GET", f"{ft}?status=failed")
    reasons = " ".join(r["failure_reason"] or "" for r in js8["rows"])
    check("... and why a payment abroad failed", "account closed" in reasons and "beneficiary bank rejected" in reasons,
          reasons[:300])
    s, js9, _, _ = req(P["instructions"], "POST", ft, body=dict(form, creditor_account=R["Tokyo Trading"], amount="10"))
    q9 = (js9 or {}).get("quote") or {}
    check("... and a wire, in yen",
          s == 200 and q9.get("rail") == "Wire, through the correspondent bank" and q9.get("receive") == "1,487"
          and q9.get("target_currency") == "JPY", str(js9)[:300])
    if made:
        set_status(made, "cancelled")


def recovery_tests(R, outbox):
    """Batches left claimed (a crash, or an upload whose fate wasn't known) are finished by
    the Settlement app once stale. Each is claimed here through the API, as if the app had
    died, then backdated past RECOVER_MINUTES."""
    start("Settlement app: batches left claimed")
    mine = open(os.path.join(outbox, "outbox-id"), encoding="utf-8").read().strip()
    other = open(os.path.join(WORK, "outbox-wrongbic", "outbox-id"), encoding="utf-8").read().strip()
    check("each Settlement app's outbox has its own id", re.fullmatch(r"O-[0-9a-f]{16}", mine) is not None
          and re.fullmatch(r"O-[0-9a-f]{16}", other) is not None and mine != other, f"{mine} {other}")

    def claim_stale(rail, iid, box=mine):
        s, js, text, _ = broker("POST", "/settlement/batches", {"rail": rail, "outbox": box}, auth=True)
        b = (js or {}).get("batch") or {}
        mine = [it["instruction"]["id"] for it in (js or {}).get("items", [])]
        ok = s == 201 and b and mine == [iid]
        if ok:
            psql(f"UPDATE settlement_batches SET updated_at = now() - interval '{RECOVER_MINUTES + 1} minutes' "
                 f"WHERE id = {b['id']}")
        return ok, b, f"{s} {text[:200]}"

    def wait_batch(bid, seconds=20):
        deadline = time.time() + seconds
        while True:
            js = broker("GET", "/settlement", auth=True)[1]
            got = [b for b in js["batches"] if b["id"] == bid]
            if (got and got[0]["status"] != "claimed") or time.time() > deadline:
                return got[0] if got else {}
            time.sleep(1)

    # 1. Claimed, and no file was ever written: released, its payment pending again.
    s, p1, text, _ = fx_instr("payment", 1_111, "EUR", R["Jane Doe"], R["Belgique SA"], "claimed, no file")
    ok, b1, why = claim_stale("sepa", p1.get("id"))
    check("(a SEPA batch left claimed with no file, backdated)", ok, why)
    if ok:
        got = wait_batch(b1["id"])
        check("no file in the outbox: released", got.get("status") == "released"
              and "never written" in (got.get("error") or ""), str(got)[:300])
        check("... and its payment is pending again",
              broker("GET", f"/v1/transactions/{p1['id']}")[1]["status"] == "pending")
        set_status(p1["id"], "cancelled")

    # 2. Claimed, its file in the outbox, but the correspondent never got it: released,
    # the file taken out.
    s, p2, text, _ = fx_instr("payment", 2_222, "EUR", R["Jane Doe"], R["Belgique SA"], "claimed, never sent")
    ok, b2, why = claim_stale("sepa", p2.get("id"))
    check("(a SEPA batch left claimed, its file written but never sent)", ok, why)
    if ok:
        d = os.path.join(outbox, "sepa")
        os.makedirs(d, exist_ok=True)
        name = f"sepa-{b2['id']:06d}-unsent.xml"
        with open(os.path.join(d, name), "w", encoding="utf-8") as f:
            f.write("<Document/>")
        # A half-written file of the same batch doesn't count.
        open(os.path.join(d, f".{name}.tmp"), "w").close()
        got = wait_batch(b2["id"])
        check("the correspondent never got it: released", got.get("status") == "released"
              and "never got" in (got.get("error") or ""), str(got)[:300])
        check("... and the unsent file taken out of the outbox", not os.path.exists(os.path.join(d, name)))
        os.remove(os.path.join(d, f".{name}.tmp"))
        if broker("GET", f"/v1/transactions/{p2['id']}")[1]["status"] == "pending":
            set_status(p2["id"], "cancelled")

    # 3. Claimed, its file in the outbox, on a rail that's sent from here (checks): written,
    # with the file's own name and hash.
    s, rb, _, _ = add_biller("Recovery Check Co", "other", addr("3 Mend St", "Salem", "OR", "97301"))
    s, bill, _, _ = open_bill(rb["id"], "RECOVER77")
    PLAIN.add("RECOVER77")
    s, p3, text, _ = instr("bill_payment", 333, "USD", R["Jane Doe"], bill.get("account_ref"), "claimed, written")
    ok, b3, why = claim_stale("check", p3.get("id"))
    check("(a check batch left claimed after its file was written)", ok, why)
    if ok:
        d = os.path.join(outbox, "check")
        os.makedirs(d, exist_ok=True)
        name = f"check-{b3['id']:06d}-recovered.csv"
        contents = "check_number\n"
        with open(os.path.join(d, name), "w", encoding="utf-8", newline="") as f:
            f.write(contents)
        got = wait_batch(b3["id"])
        check("its file is in the outbox: written, with that file's name and SHA-256",
              got.get("status") == "written" and got.get("file_name") == name
              and got.get("file_sha256") == hashlib.sha256(contents.encode()).hexdigest(), str(got)[:300])
        s, _, text, _ = broker("POST", f"/v1/transactions/{p3['id']}/result",
                               {"status": "failed", "reason": "recovery test"}, auth=True, user="alice")
        check("... and its payment takes a bank result as usual", s == 200, f"{s} {text[:120]}")
        # Planted in plain text, as an older version would have left it: not the app's own.
        for f in (name, name + ".sealed"):
            if os.path.exists(os.path.join(d, f)):
                os.remove(os.path.join(d, f))
    n = psql("SELECT count(*) FROM audit_log WHERE actor = 'settlement-app' AND action LIKE 'settlement.%' "
             "AND detail LIKE '%left claimed%'")
    check("... each logged as the Settlement app's own", int(n or 0) >= 2, n)

    # 4. Claimed by another outbox: neither app may judge it from its own, so neither does.
    start("Settlement app: another outbox's batch")
    s, _, text, _ = broker("POST", "/settlement/batches", {"rail": "sepa", "outbox": "outbox-1"}, auth=True)
    check("a claim's outbox must be an outbox id (400)", s == 400 and "outbox" in text, f"{s} {text[:120]}")
    gone = "O-" + "0" * 15 + "1"
    s, p4, text, _ = fx_instr("payment", 4_444, "EUR", R["Jane Doe"], R["Belgique SA"], "claimed elsewhere")
    ok, b4, why = claim_stale("sepa", p4.get("id"), box=gone)
    check("(a SEPA batch claimed by an outbox neither app has, backdated, no file anywhere)", ok, why)
    if ok:
        check("... the batch names the outbox that claimed it", b4.get("outbox") == gone, str(b4)[:200])
        time.sleep(4)
        got = [b for b in broker("GET", "/settlement", auth=True)[1]["claimed"] if b["id"] == b4["id"]]
        check("neither Settlement app releases it, though neither has its file: it could have been sent",
              got and got[0]["status"] == "claimed", str(got)[:200])
        for label, path, body in (("released", "release", {"error": "x"}),
                                  ("marked written", "written", {"file_name": "sepa-x.xml", "file_sha256": "a" * 64,
                                                                 "correspondent_file_id": "F-1"})):
            s, _, text, _ = broker("POST", f"/settlement/batches/{b4['id']}/{path}", dict(body, outbox=mine),
                                   auth=True)
            check(f"... and the Broker refuses it {label} by another outbox (409, naming the one that claimed it)",
                  s == 409 and gone in text, f"{s} {text[:160]}")
            s, _, text, _ = broker("POST", f"/settlement/batches/{b4['id']}/{path}", body, auth=True)
            check(f"... or {label} by a caller naming no outbox (409)", s == 409 and gone in text, f"{s} {text[:120]}")
        s, js, text, _ = broker("POST", f"/settlement/batches/{b4['id']}/release",
                                {"error": "recovery test", "outbox": gone}, auth=True)
        check("with that outbox, it's released as usual", s == 200 and js["status"] == "released", f"{s} {text[:120]}")
        set_status(p4["id"], "cancelled")


def idempotency_tests(R):
    start("Instructions: idempotency keys")
    body = {"amount_minor": 4_321, "currency": "USD", "debtor_account": R["Jane Doe"],
            "creditor_account": R["Acme Supplies"], "reference": "idempotent"}
    s, _, text, _ = broker("POST", "/v1/payments", body, headers={"idempotency-key": None})
    check("no Idempotency-Key: refused (400), saying why", s == 400 and "Idempotency-Key" in text, f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", "/v1/payments", body, headers={"idempotency-key": "too-short"})
    check("... nor one too short to be random (400)", s == 400 and "16 to 64" in text, f"{s} {text[:160]}")
    key = secrets.token_hex(16)
    s1, first, text, _ = broker("POST", "/v1/payments", body, headers={"idempotency-key": key})
    check("a new key: created (201)", s1 == 201 and "idempotent-replayed" not in LAST_HEADERS, f"{s1} {text[:160]}")
    s2, again, text, _ = broker("POST", "/v1/payments", body, headers={"idempotency-key": key})
    check("the same request again: the same instruction (200, Idempotent-Replayed), nothing new",
          s2 == 200 and LAST_HEADERS.get("idempotent-replayed") == "true"
          and again and first and again["id"] == first["id"], f"{s2} {text[:160]}")
    n = psql("SELECT count(*) FROM payment_instructions WHERE reference = 'idempotent'")
    check("... one instruction in the database", n == "1", n)
    s, _, text, _ = broker("POST", "/v1/payments", dict(body, amount_minor=4_322), headers={"idempotency-key": key})
    check("the same key for a different request: refused (409), naming the first",
          s == 409 and first and f"#{first['id']}" in text, f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", "/v1/transfers", body, headers={"idempotency-key": key})
    check("... or at another type's path (409)", s == 409, f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", "/v1/payments", dict(body, debtor_account="ACC-99999999"),
                           headers={"idempotency-key": "refused-first-time-0001"})
    s2, ok, text2, _ = broker("POST", "/v1/payments", dict(body, reference="idempotent, fixed"),
                              headers={"idempotency-key": "refused-first-time-0001"})
    check("a refused request keeps nothing: its key works for the corrected one",
          s == 400 and s2 == 201, f"{s} {s2} {text2[:160]}")

    # The same key five times at once: one instruction, and every answer names it.
    key2, out = secrets.token_hex(16), []
    racing = dict(body, reference="idempotent race")

    def go():
        s, js, _, _ = broker("POST", "/v1/payments", racing, headers={"idempotency-key": key2})
        out.append((s, (js or {}).get("id")))
    ts = [threading.Thread(target=go) for _ in range(5)]
    [t.start() for t in ts]
    [t.join() for t in ts]
    n = psql("SELECT count(*) FROM payment_instructions WHERE reference = 'idempotent race'")
    check("five at once with one key: one instruction, one 201, and the same id in every answer",
          n == "1" and sorted(s for s, _ in out) == [200, 200, 200, 200, 201] and len({i for _, i in out}) == 1,
          f"{n} {out}")

    # Abroad: the same key and quote again gets the payment back, not "the quote was used".
    s, q, text, _ = quote(R["Jane Doe"], R["Belgique SA"], receive=1_234)
    fx_body = {"amount_minor": 1_234, "currency": "EUR", "debtor_account": R["Jane Doe"],
               "creditor_account": R["Belgique SA"], "reference": "idempotent abroad",
               "fx_quote_id": (q or {}).get("id")}
    key3 = secrets.token_hex(16)
    s1, p1, _, _ = broker("POST", "/v1/payments", fx_body, headers={"idempotency-key": key3})
    s2, p2, text, _ = broker("POST", "/v1/payments", fx_body, headers={"idempotency-key": key3})
    check("a payment abroad sent twice with its key: the same payment, its quote used once",
          s1 == 201 and s2 == 200 and p1["id"] == p2["id"], f"{s1} {s2} {text[:160]}")
    s, _, text, _ = broker("POST", "/v1/payments", fx_body)
    check("... while a new key with that used quote is refused as before",
          s == 409 and "quote" in text, f"{s} {text[:160]}")

    # The web form: the page's key (a UUID it makes) turns a second submit (a double
    # click, a retry) into the same instruction.
    k = str(uuid.uuid4())
    form = {"amount": "12.34", "currency": "USD", "debtor_account": R["Jane Doe"],
            "creditor_account": R["Acme Supplies"], "reference": "web idempotent", "idempotency_key": k}
    s1, j1, _, _ = req(P["instructions"], "POST", "/api/transfers", body=form)
    s2, j2, _, _ = req(P["instructions"], "POST", "/api/transfers", body=form)
    n = psql("SELECT count(*) FROM payment_instructions WHERE reference = 'web idempotent'")
    check("the same form sent twice: one instruction, and both lead to it",
          s1 == s2 == 200 and j1.get("id") and j1["id"] == j2.get("id") and n == "1", f"{s1} {s2} {j1} {j2} {n}")
    for ref in ("idempotent", "idempotent, fixed", "idempotent race", "idempotent abroad", "web idempotent"):
        for i in broker("GET", "/v1/transactions?status=pending&limit=200")[1]:
            if i["reference"] == ref:
                set_status(i["id"], "cancelled")


def ledger_tests(R):
    global FUND_NEW_DEPOSITS
    start("Ledger: balances, holds and funds")

    def acct(a):
        return broker("GET", acct_path(a), user="alice")[1]

    def cash(a, amount, user="alice", memo="till"):
        return broker("POST", f"/v1/bank-accounts/{a['id']}/deposits", {"amount_minor": amount, "memo": memo},
                      user=user)

    def charge(a, amount, merchant="Corner Grocery", user="alice"):
        return broker("POST", f"/v1/bank-accounts/{a['id']}/charges", {"amount_minor": amount, "merchant": merchant},
                      user=user)

    FUND_NEW_DEPOSITS = False
    try:
        s, d1, text, _ = open_bank("Lena Ledger", {"kind": "deposit", "account_type": "checking"})
        s2, d2, _, _ = open_bank("Lena Savings", {"kind": "deposit", "account_type": "savings"})
    finally:
        FUND_NEW_DEPOSITS = True
    check("a new deposit starts at 0.00, nothing held", s == 201 and d1["balance_minor"] == 0
          and d1["held_minor"] == 0, text[:200])
    s, ext, _, _ = open_ext("Lena Elsewhere", {"kind": "us_bank", "routing_number": "021000021",
                                                 "account_number": "55544433", "account_type": "checking"})
    PLAIN.add("55544433")
    e = ext["account_ref"]
    # The money is checked as a payment is sent, not when it's made.
    s, short, text, _ = instr("payment", 1_000, "USD", d1["account_ref"], e, "ledger-short")
    check("a payment from it is made (201, pending): its money is checked when it's sent",
          s == 201 and short["status"] == "pending", f"{s} {text[:200]}")
    write_file("ach")
    got = broker("GET", f"/v1/transactions/{short['id']}")[1]
    check("... sent: failed, saying what was there", got["status"] == "failed"
          and "0.00 USD available" in (got.get("failure_reason") or ""), str(got)[:300])
    s, bk, text, _ = instr("transfer", 1_000, "USD", d1["account_ref"], d2["account_ref"], "ledger-short")
    check("... and a book transfer, on its date", s == 201 and bk["status"] == "failed"
          and "not enough money" in (bk.get("failure_reason") or ""), f"{s} {text[:200]}")

    s, _, text, _ = cash(d1, 10_000, user="regress-bot")
    check("only an admin records a cash deposit (403)", s == 403, f"{s} {text[:160]}")
    for amount, why in ((0, "zero"), (-5, "negative"), (100_000_001, "over $1,000,000.00")):
        s, _, text, _ = cash(d1, amount)
        check(f"a cash deposit of {why} is refused (400)", s == 400, f"{s} {text[:160]}")
    s, _, text, _ = cash(d1, 10_000, memo="x" * 101)
    check("... and a memo over 100 characters (400)", s == 400, f"{s} {text[:160]}")
    s, js, text, _ = cash(d1, 10_000)
    check("cash deposit of 100.00 (admin): the balance is 100.00", s == 200 and js["balance_minor"] == 10_000,
          f"{s} {text[:200]}")
    audit = psql(f"SELECT detail FROM audit_log WHERE action = 'ledger.cash_deposit' AND target = 'account {d1['account_ref']}'")
    check("... in the audit log", audit == "100.00 USD paid in: till", audit)

    # A payment out holds its amount once it's sent, until it's final.
    s, p1, text, _ = instr("payment", 6_000, "USD", d1["account_ref"], e, "ledger-hold-1")
    check("a payment of 60.00 out of 100.00: made (201), pending, nothing held yet",
          s == 201 and p1["status"] == "pending" and acct(d1)["held_minor"] == 0, text[:200])
    write_file("ach")
    a = acct(d1)
    check("... sent: balance still 100.00, 60.00 held, 40.00 available",
          a["balance_minor"] == 10_000 and a["held_minor"] == 6_000, json.dumps(a)[:300])
    s, p3, text, _ = instr("payment", 4_001, "USD", d1["account_ref"], e, "ledger-hold-2")
    s, p2, text, _ = instr("payment", 4_000, "USD", d1["account_ref"], e, "ledger-hold-2")
    write_file("ach")
    got = broker("GET", f"/v1/transactions/{p3['id']}")[1]
    check("another of 40.01 fails as it's sent: only 40.00 available",
          got["status"] == "failed" and "40.00 USD available" in (got.get("failure_reason") or ""), str(got)[:300])
    check("... 40.00 is fine: nothing left available", acct(d1)["held_minor"] == 10_000
          and broker("GET", f"/v1/transactions/{p2['id']}")[1]["status"] == "submitted")
    s, _, _, _ = set_status(p2["id"], "failed")
    a = acct(d1)
    check("the bank failing one lets go of its hold (40.00 available again)", s == 200 and a["held_minor"] == 6_000,
          json.dumps(a)[:300])
    s, _, _, _ = set_status(p1["id"], "failed")

    # A book transfer moves the money at once.
    s, t, text, _ = instr("transfer", 2_500, "USD", d1["account_ref"], d2["account_ref"], "ledger-book")
    a1, a2 = acct(d1), acct(d2)
    check("a book transfer of 25.00 moves it at once: 75.00 and 25.00",
          s == 201 and t["status"] == "completed" and a1["balance_minor"] == 7_500 and a2["balance_minor"] == 2_500,
          f"{s} {a1.get('balance_minor')} {a2.get('balance_minor')} {text[:160]}")
    lines = psql(f"SELECT account || ' ' || amount_minor FROM ledger_lines l JOIN ledger_entries e ON e.id = l.entry_id "
                 f"WHERE e.instruction_id = {t['id']} ORDER BY amount_minor")
    check("... as one entry: one account down, the other up",
          lines.split("\n") == [f"{d1['account_ref']} -2500", f"{d2['account_ref']} 2500"], lines)
    s, st, text, _ = broker("GET", f"/v1/bank-accounts/{d1['id']}/ledger", user="regress-bot")
    check("the statement, newest first, with the balance after each line",
          s == 200 and [(x["kind"], x["amount_minor"], x["balance_after_minor"]) for x in st]
          == [("book", -2_500, 7_500), ("cash_deposit", 10_000, 10_000)]
          and st[0]["instruction_id"] == t["id"], f"{s} {text[:300]}")
    s, _, _, _ = broker("GET", f"/v1/bank-accounts/{d1['id']}/ledger", user="bob")
    check("... someone else's statement is 404", s == 404)

    # A payment out only moves money once it completes.
    s, sb, _, _ = add_biller("Ledger Check Co", "other", addr("9 Ledger Ln", "Boise", "ID", "83702"))
    s, bill, _, _ = open_bill(sb["id"], "LEDGERCHK77")
    PLAIN.add("LEDGERCHK77")
    s, chk, text, _ = instr("bill_payment", 1_500, "USD", d1["account_ref"], bill["account_ref"], "ledger-check")
    s, js, text, _ = broker("POST", "/settlement/batches", {"rail": "check", "limit": 1}, auth=True)
    mine = s == 201 and js["items"] and js["items"][0]["instruction"]["id"] == chk["id"]
    check("a check claimed (only ours was waiting)", mine, f"{s} {text[:200]}")
    if mine:
        broker("POST", f"/settlement/batches/{js['batch']['id']}/written",
               {"file_name": "check-ledger.csv", "file_sha256": "b" * 64}, auth=True)
        a = acct(d1)
        check("... while submitted: still held, nothing posted", a["balance_minor"] == 7_500
              and a["held_minor"] == 1_500, json.dumps(a)[:300])
        s, _, _, _ = set_status(chk["id"], "completed")
        a = acct(d1)
        check("once completed: posted (60.00 left), no longer held",
              s == 200 and a["balance_minor"] == 6_000 and a["held_minor"] == 0, json.dumps(a)[:300])
        gl = psql(f"SELECT account || ' ' || amount_minor FROM ledger_lines l JOIN ledger_entries e "
                  f"ON e.id = l.entry_id WHERE e.instruction_id = {chk['id']} ORDER BY amount_minor")
        check("... against the check rail's clearing account",
              gl.split("\n") == [f"{d1['account_ref']} -1500", "GL:clearing:check 1500"], gl)

    # A card: an admin posts its charges, up to its limit; a payment can't pay more than is owed.
    FUND_NEW_DEPOSITS = False
    try:
        s, card, _, _ = open_bank("Lena Card", {"kind": "credit_card", "credit_limit_minor": 50_000})
    finally:
        FUND_NEW_DEPOSITS = True
    check("a new card owes nothing", card["balance_minor"] == 0, json.dumps(card)[:200])
    s, _, text, _ = charge(card, 1_000, user="regress-bot")
    check("only an admin posts a charge (403)", s == 403, f"{s} {text[:160]}")
    s, _, text, _ = charge(card, 1_000, merchant="  ")
    check("... naming the merchant (400)", s == 400 and "merchant" in text, f"{s} {text[:160]}")
    s, _, text, _ = charge(card, 50_001)
    check("a charge over the credit limit is refused (400)", s == 400 and "credit limit" in text, f"{s} {text[:160]}")
    s, js, text, _ = charge(card, 20_000)
    check("a charge of 200.00: owed 200.00", s == 200 and js["balance_minor"] == -20_000, f"{s} {text[:200]}")
    s, _, text, _ = charge(card, 30_001)
    check("... then 300.01 more is over the limit (400)", s == 400, f"{s} {text[:160]}")
    s, _, text, _ = cash(card, 1_000)
    check("cash can't be deposited to a card (400)", s == 400, f"{s} {text[:160]}")
    s, _, text, _ = charge(d1, 1_000)
    check("... nor a deposit charged (400)", s == 400, f"{s} {text[:160]}")
    s, op, text, _ = instr("bill_payment", 20_001, "USD", R["Jane Doe"], card["account_ref"], "ledger-overpay")
    check("paying 200.01 on a card that owes 200.00 fails on its date",
          s == 201 and op["status"] == "failed" and "more than is owed" in (op.get("failure_reason") or ""),
          f"{s} {text[:200]}")
    s, _, text, _ = instr("bill_payment", 15_000, "USD", R["Jane Doe"], card["account_ref"], "ledger-card")
    a = acct(card)
    check("paying 150.00: 50.00 owed", s == 201 and a["balance_minor"] == -5_000, f"{s} {text[:200]}")

    # Two payments at once can't both spend the same money.
    FUND_NEW_DEPOSITS = False
    try:
        s, d3, _, _ = open_bank("Lena Race", {"kind": "deposit", "account_type": "checking"})
    finally:
        FUND_NEW_DEPOSITS = True
    cash(d3, 10_000)
    results = []

    def spend():
        results.append(instr("payment", 6_000, "USD", d3["account_ref"], e, "ledger-race")[0])

    threads = [threading.Thread(target=spend) for _ in range(4)]
    for th in threads:
        th.start()
    for th in threads:
        th.join()
    check("4 payments of 60% at once: all made", results == [201] * 4, str(results))
    write_file("ach")
    raced = [i for i in broker("GET", "/v1/transactions?limit=200", user="alice")[1] if i["reference"] == "ledger-race"]
    check("... sent: exactly one goes, the rest fail for want of money",
          sorted(i["status"] for i in raced) == ["failed", "failed", "failed", "submitted"], str(raced)[:300])
    for i in raced:
        if i["status"] == "submitted":
            set_status(i["id"], "failed")

    start("Ledger: it always balances, and is only added to")
    out = psql("SELECT count(*) FROM (SELECT entry_id FROM ledger_lines GROUP BY entry_id, currency "
               "HAVING sum(amount_minor) <> 0) x")
    check("every entry sums to zero", out == "0", out)
    try:
        psql("BEGIN; INSERT INTO ledger_entries (kind, actor) VALUES ('cash_deposit', 'mallory'); "
             f"INSERT INTO ledger_lines (entry_id, account, currency, amount_minor) "
             f"VALUES (currval('ledger_entries_id_seq'), '{d1['account_ref']}', 'USD', 100); COMMIT;")
        check("an entry that doesn't balance is refused at commit", False)
    except RuntimeError as err:
        check("an entry that doesn't balance is refused at commit", "does not balance" in str(err), str(err)[:160])
    a = acct(d1)
    check("... and the balance is untouched", a["balance_minor"] == 6_000, json.dumps(a)[:200])


def eastern_today():
    """Today at the Bank (US Eastern), as the Broker sees it: --today when given."""
    if FIXED_TODAY:
        return FIXED_TODAY
    return datetime.date.fromisoformat(psql(f"SELECT {bank_today_sql()}"))


def bank_today_sql():
    """Today at the Bank as an SQL expression: --today when given, else the US Eastern date."""
    if FIXED_TODAY:
        return f"DATE '{FIXED_TODAY.isoformat()}'"
    return "(now() AT TIME ZONE 'America/New_York')::date"


def last_weekday(d):
    """`d` if it's a weekday, else the Friday before: a date too early to pay on, that's
    refused for that and not for being a weekend."""
    return d if d.weekday() < 5 else add_weekdays(d, -1)


def add_weekdays(d, n):
    step = 1 if n >= 0 else -1
    while n:
        d += datetime.timedelta(days=step)
        if d.weekday() < 5:
            n -= step
    return d


def payment_date_tests(R):
    """Every payment has a date: the next weekday at the earliest (a check: 5 weekdays),
    sent the weekday before (a check: 5 before; book: on the day). The money is checked,
    and a payment abroad gets its rate, as it's sent."""
    start("Payment dates: when a payment is sent")
    today = eastern_today()
    first = add_weekdays(today, 1)
    s, js, text, _ = instr("payment", 1_001, "USD", R["Jane Doe"], R["Acme Supplies"], "no date")
    check("no date given: the earliest, the next weekday, sent from the weekday before",
          s == 201 and js["payment_date"] == str(first) and js["sends_on"] == str(add_weekdays(first, -1)),
          f"{s} {text[:200]}")
    later = add_weekdays(today, 8)
    body = lambda d, amount=1_002, c="Acme Supplies": {
        "amount_minor": amount, "currency": "USD", "debtor_account": R["Jane Doe"],
        "creditor_account": R[c], "reference": "dated", "payment_date": str(d)}
    s, future, text, _ = broker("POST", "/v1/payments", body(later))
    check("a later weekday: kept, and sent the weekday before it",
          s == 201 and future["payment_date"] == str(later) and future["sends_on"] == str(add_weekdays(later, -1))
          and future["status"] == "pending", f"{s} {text[:200]}")
    saturday = today + datetime.timedelta(days=(5 - today.weekday()) % 7 or 7)
    s, _, text, _ = broker("POST", "/v1/payments", body(saturday))
    check("a Saturday is refused (400: pick a weekday)", s == 400 and "pick a weekday" in text, f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", "/v1/payments", body(last_weekday(today)))
    check("today (on a weekend, the Friday before) is refused (400: the earliest is the next weekday)",
          s == 400 and str(first) in text, f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", "/v1/payments", body(add_weekdays(today + datetime.timedelta(days=399), 1)))
    check("... and more than a year away", s == 400 and "a year" in text, f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", "/v1/bill-payments", body(first, c="Water Co"))
    check("a check: 5 weekdays ahead at the earliest (400 before that)",
          s == 400 and "5 weekdays" in text and str(add_weekdays(today, 5)) in text, f"{s} {text[:160]}")
    s, chk, text, _ = broker("POST", "/v1/bill-payments", body(add_weekdays(today, 5), c="Water Co"))
    check("... on that day: sent (mailed) at once",
          s == 201 and chk["rail"] == "check" and chk["sends_on"] <= str(today), f"{s} {text[:160]}")

    # Only what's due goes in a file.
    s, q = write_file("ach")
    ids = [int(i) for i in psql(f"SELECT coalesce(string_agg(id::text, ','), '') FROM payment_instructions "
                                f"WHERE batch_id = {q.get('written') or 0}").split(",") if i]
    check("the ACH file takes what's due, not the later one",
          js["id"] in ids and future["id"] not in ids, f"{q} {ids}")
    check("... which stays pending, not held",
          broker("GET", f"/v1/transactions/{future['id']}")[1]["status"] == "pending")

    # Book: on its date.
    s, bk, text, _ = broker("POST", "/v1/transfers", {
        "amount_minor": 1_003, "currency": "USD", "debtor_account": R["Jane Doe"],
        "creditor_account": R["Sam Saver"], "reference": "book later", "payment_date": str(first)})
    check("a book transfer waits for its date (pending)", s == 201 and bk["rail"] == "book"
          and bk["status"] == "pending" and bk["sends_on"] == str(first), f"{s} {text[:160]}")
    books_due(bk["id"])
    got = broker("GET", f"/v1/transactions/{bk['id']}")[1]
    check("... and is posted on it, by the Broker", got["status"] == "completed", str(got)[:200])
    n = psql(f"SELECT actor || '|' || detail FROM audit_log WHERE target = 'instruction {bk['id']}' "
             "AND action = 'instruction.status'")
    check("... logged as the Broker's own", n.startswith("broker|pending → completed: booked on its date"), n)

    # The money is checked as it's sent.
    s, big, text, _ = instr("payment", 50_000_000_00, "USD", R["Jane Doe"], R["Acme Supplies"], "too much")
    check("a payment for more than the deposit has: made all the same (checked when it's sent)",
          s == 201 and big["status"] == "pending", f"{s} {text[:160]}")
    s, q = write_file("ach")
    got = broker("GET", f"/v1/transactions/{big['id']}")[1]
    check("... sent: failed, saying there wasn't the money",
          got["status"] == "failed" and "not enough money when it was sent" in got.get("failure_reason", ""),
          str(got)[:300])
    s, bk2, _, _ = broker("POST", "/v1/transfers", {
        "amount_minor": 50_000_000_00, "currency": "USD", "debtor_account": R["Jane Doe"],
        "creditor_account": R["Sam Saver"], "reference": "book too much", "payment_date": str(first)})
    books_due(bk2["id"])
    got = broker("GET", f"/v1/transactions/{bk2['id']}")[1]
    check("... a book transfer too, on its date", got["status"] == "failed"
          and "not enough money" in got.get("failure_reason", ""), str(got)[:300])

    # Abroad: the quote is an estimate, the rate fixed as it's sent.
    s, eur, text, _ = fx_instr("payment", 3_100, "EUR", R["Jane Doe"], R["Belgique SA"], "rate when sent")
    check("a payment abroad, made at its quote: the rate not fixed yet",
          s == 201 and eur["rate_fixed"] is False and eur["fx"]["quote_id"], f"{s} {text[:160]}")
    s, q = write_file("sepa")
    got = broker("GET", f"/v1/transactions/{eur['id']}")[1]
    check("... sent: its rate fixed then, from a quote of its own",
          got["rate_fixed"] is True and got["fx"]["quote_id"] != eur["fx"]["quote_id"]
          and got["status"] == "submitted" and got["fx"]["fee_minor"] == eur["fx"]["fee_minor"], str(got)[:300])
    n = psql(f"SELECT actor || '|' || detail FROM audit_log WHERE target = 'instruction {eur['id']}' "
             "AND action = 'instruction.rate'")
    check("... logged, with the estimate it replaced", n.startswith("broker|rate fixed as it's sent")
          and "estimated" in n, n)
    set_status(future["id"], "cancelled")


def cancel_change_tests(R):
    """Cancel or change (amount, date) a pending one until its window opens; it keeps its
    number, and the old and new values are logged."""
    start("Cancel and change, before it's sent")
    today = eastern_today()
    later = add_weekdays(today, 6)
    body = {"amount_minor": 1_000, "currency": "USD", "debtor_account": R["Jane Doe"],
            "creditor_account": R["Acme Supplies"], "reference": "to change", "payment_date": str(later)}
    s, p, text, _ = broker("POST", "/v1/payments", body)
    check("(a payment dated a week on)", s == 201, f"{s} {text[:160]}")
    if s != 201:
        return
    pid = p["id"]
    path = f"/v1/payments/{pid}/change"
    s, js, text, _ = broker("POST", path, {"amount_minor": 1_250})
    check("a new amount: changed in place, same number", s == 200 and js["id"] == pid
          and js["amount_minor"] == 1_250 and js["payment_date"] == str(later), f"{s} {text[:200]}")
    newer = add_weekdays(later, 2)
    s, js, text, _ = broker("POST", path, {"payment_date": str(newer)})
    check("a new date: and its window moves with it", s == 200 and js["payment_date"] == str(newer)
          and js["sends_on"] == str(add_weekdays(newer, -1)), f"{s} {text[:200]}")
    n = psql(f"SELECT string_agg(actor || '|' || detail, ' / ' ORDER BY id) FROM audit_log "
             f"WHERE target = 'instruction {pid}' AND action = 'instruction.change'")
    check("... each logged, old and new", n == f"regress-bot|amount 10.00 → 12.50 USD / "
          f"regress-bot|payment date {later} → {newer}", n)
    n = psql(f"SELECT string_agg(detail, ' / ' ORDER BY id) FROM audit_log "
             f"WHERE target = 'payment_instructions {pid}' AND action = 'database.change'")
    check("... and by the database itself, with the values", "amount_minor 1000 → 1250" in n
          and f"payment_date {later} → {newer}" in n, n)
    saturday = today + datetime.timedelta(days=(5 - today.weekday()) % 7 or 7)
    for what, change, word in (("nothing", {}, "amount_minor"),
                               ("the same again", {"amount_minor": 1_250}, "already"),
                               ("a Saturday", {"payment_date": str(saturday)}, "weekday"),
                               ("today", {"payment_date": str(last_weekday(today))}, "earliest"),
                               ("zero", {"amount_minor": 0}, "more than zero"),
                               ("over the ACH limit", {"amount_minor": 10_000_000_000}, "at most")):
        s, _, text, _ = broker("POST", path, change)
        check(f"... {what}: refused (400)", s == 400 and word in text, f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", path, {"amount_minor": 1_300, "creditor_account": R["Sam Saver"]})
    check("... anything else (its payee): refused (400)", s == 400, f"{s} {text[:160]}")
    s, _, _, _ = broker("POST", path, {"amount_minor": 1_300}, user="bob")
    check("... someone else's: 404", s == 404)
    s, _, _, _ = broker("POST", f"/v1/transfers/{pid}/change", {"amount_minor": 1_300})
    check("... at another type's path: 404", s == 404)

    # Through the Funds Transfer page's API (alice, an admin, may change anyone's).
    s, js, _, _ = req(P["instructions"], "GET", "/api/transfers?status=pending")
    row = next((r for r in (js or {}).get("rows", []) if r["id"] == str(pid)), None)
    check("the page: Change and Cancel offered, with the amount and date to start from",
          row and row["can_change"] and row["can_cancel"] and row["amount_plain"] == "12.50"
          and row["payment_date_iso"] == str(newer), str(row)[:300])
    s, js, _, _ = req(P["instructions"], "POST", f"/api/transfers/{pid}/change",
                      body={"amount": "13.00", "payment_date": str(newer)})
    check("... changed there", s == 200 and "changed: 13.00 USD" in js["message"], f"{s} {js}")
    s, js, _, _ = req(P["instructions"], "POST", f"/api/transfers/{pid}/change",
                      body={"amount": "13.00", "payment_date": str(newer)})
    check("... nothing different: a 400 that says so", s == 400 and "Nothing to change" in js["message"],
          f"{s} {js}")

    # Its window opens: it's being sent.
    psql(f"UPDATE payment_instructions SET sends_on = {bank_today_sql()} "
         f"WHERE id = {pid}")
    s, _, text, _ = broker("POST", path, {"amount_minor": 1_400})
    check("once its window opens: no change (409, being sent)", s == 409 and "being sent" in text,
          f"{s} {text[:160]}")
    s, _, text, _ = set_status(pid, "cancelled", keep_window=True)
    check("... nor cancel (409)", s == 409 and "being sent" in text, f"{s} {text[:160]}")
    s, js, _, _ = req(P["instructions"], "GET", "/api/transfers?status=pending")
    row = next((r for r in (js or {}).get("rows", []) if r["id"] == str(pid)), None)
    check("... the page offers neither", row and not row["can_change"] and not row["can_cancel"], str(row)[:200])
    write_file("ach")
    got = broker("GET", f"/v1/transactions/{pid}")[1]
    check("... and it goes in the file as changed (its binding made again)",
          got["status"] == "submitted" and got["amount_minor"] == 1_300, str(got)[:200])

    # A book transfer, cancelled before its date; a check, changed only to a date it can make.
    s, bk, text, _ = broker("POST", "/v1/transfers", {
        "amount_minor": 500, "currency": "USD", "debtor_account": R["Jane Doe"],
        "creditor_account": R["Sam Saver"], "reference": "book to cancel", "payment_date": str(later)})
    s, js, text, _ = set_status(bk["id"], "cancelled")
    check("a book transfer before its date: cancelled", s == 200 and js["status"] == "cancelled",
          f"{s} {text[:160]}")
    s, chk, text, _ = broker("POST", "/v1/bill-payments", {
        "amount_minor": 700, "currency": "USD", "debtor_account": R["Jane Doe"],
        "creditor_account": R["Water Co"], "reference": "check to change",
        "payment_date": str(add_weekdays(today, 10))})
    check("(a check, dated 10 weekdays on)", s == 201 and chk["rail"] == "check", f"{s} {text[:160]}")
    if s == 201:
        s, _, text, _ = broker("POST", f"/v1/bill-payments/{chk['id']}/change",
                               {"payment_date": str(add_weekdays(today, 3))})
        check("... moved to 3 weekdays on: refused, a check needs 5 (400)", s == 400 and "5 weekdays" in text,
              f"{s} {text[:160]}")
        set_status(chk["id"], "cancelled")

    # Abroad: the amount is what arrives; its dollar estimate moves with it.
    s, eur, text, _ = fx_instr("payment", 10_000, "EUR", R["Jane Doe"], R["Belgique SA"], "abroad to change")
    if s == 201:
        psql(f"UPDATE payment_instructions SET payment_date = '{later}', sends_on = '{add_weekdays(later, -1)}' "
             f"WHERE id = {eur['id']}")
        s, js, text, _ = broker("POST", f"/v1/payments/{eur['id']}/change", {"amount_minor": 20_000})
        before, after = eur["fx"]["source_amount_minor"], ((js or {}).get("fx") or {}).get("source_amount_minor", 0)
        check("abroad: twice the euros, about twice the dollar estimate, the same fee and rate",
              s == 200 and abs(after - 2 * before) <= 1 and js["fx"]["fee_minor"] == eur["fx"]["fee_minor"]
              and js["fx"]["rate"] == eur["fx"]["rate"], f"{s} {before} -> {after} {text[:160]}")
        set_status(eur["id"], "cancelled")

    # An account changes hands only once nobody else has a payment pending on it: its
    # submitter could still change it, and on its date it would spend the new owner's money.
    start("Cancel and change: an account given to someone else")
    jane_id = psql(f"SELECT id FROM bank_accounts WHERE account_ref = '{R['Jane Doe']}'")
    jane = {"account_ref": R["Jane Doe"], "id": jane_id}
    s, held, text, _ = broker("POST", "/v1/payments", {**body, "reference": "pending on a hand-over"})
    check("(regress-bot's payment from its deposit, a week on)", s == 201, f"{s} {text[:160]}")
    s, _, text, _ = broker("PUT", acct_path(jane) + "/owner", {"owner": "bob"}, user="alice")
    check("giving the deposit to bob meanwhile: refused (409), naming the payment",
          s == 409 and f"#{held['id']}" in text and "made by someone else" in text, f"{s} {text[:200]}")
    owner = psql(f"SELECT owner FROM bank_accounts WHERE id = {jane_id}")
    check("... and it's still regress-bot's", owner == "regress-bot", owner)
    # A row from before this rule: the account went to bob with the payment still pending.
    psql(f"UPDATE bank_accounts SET owner = 'bob' WHERE id = {jane_id}")
    s, _, text, _ = broker("POST", f"/v1/payments/{held['id']}/change", {"amount_minor": 9_000_000})
    check("... had it gone anyway: regress-bot can't change it (403), the deposit isn't theirs",
          s == 403 and "no longer yours" in text, f"{s} {text[:160]}")
    got = broker("GET", f"/v1/transactions/{held['id']}", user="alice")[1]
    check("... its amount untouched", got["amount_minor"] == body["amount_minor"], str(got)[:200])
    s, js, text, _ = set_status(held["id"], "cancelled")
    check("... but can still cancel it", s == 200 and js["status"] == "cancelled", f"{s} {text[:160]}")
    psql(f"UPDATE bank_accounts SET owner = 'regress-bot' WHERE id = {jane_id}")
    s, js, text, _ = broker("PUT", acct_path(jane) + "/owner", {"owner": "regress-bot"}, user="alice")
    check("(giving it to whom it already belongs is still the 409 it was)",
          s == 409 and "already belongs" in text, f"{s} {text[:160]}")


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
    s, _, text, _ = broker("POST", "/settlement/batches", {"rail": "ach"}, auth=True, user="bob")
    check("claim for someone who isn't an admin (403)", s == 403 and "only admins" in text, f"{s} {text[:120]}")
    s, _, text, _ = broker("POST", "/settlement/batches/1/release", {"error": "x"}, auth=True, user="bob")
    check("... and a release (403)", s == 403 and "only admins" in text, f"{s} {text[:120]}")
    # A check-only biller of its own: nothing else is waiting on the check rail by now.
    s, sb, _, _ = add_biller("Settlement Api Co", "other", addr("1 Api Way", "Boise", "ID", "83702"))
    s, api_bill, _, _ = open_bill(sb["id"], "SETTLEAPI42")
    PLAIN.add("SETTLEAPI42")
    api = api_bill["account_ref"]
    instr("bill_payment", 55, "USD", R["Jane Doe"], api, "pending-count")
    s, js, text, _ = broker("GET", "/settlement", auth=True)
    check("right token (200), with key id and pending counts",
          s == 200 and re.fullmatch(r"[0-9a-f]{16}", js["seal_key_id"])
          and {"rail": "check", "count": 1} in js["pending"], text[:200])
    set_status([i for i in broker("GET", "/v1/transactions?status=pending")[1] if i["reference"] == "pending-count"][0]["id"],
               "cancelled")

    start("Settlement API: batch rules")
    # Isolated checks, claimed directly through the API.
    s, a, _, _ = instr("bill_payment", 101, "USD", R["Jane Doe"], api, "api-1")
    s, b, _, _ = instr("bill_payment", 102, "USD", R["Sam Saver"], api, "api-2")
    s, js, text, _ = broker("POST", "/settlement/batches", {"rail": "check", "limit": 1}, auth=True)
    batch = js["batch"]
    check("claim with limit 1 takes one instruction (the oldest), 201", s == 201 and batch["instruction_count"] == 1
          and len(js["items"]) == 1 and js["items"][0]["instruction"]["id"] == a["id"],
          f"{s} count={batch and batch['instruction_count']} items={len(js['items'])} first={js['items'][0]['instruction']['id'] if js['items'] else None} a={a['id']}")
    item = js["items"][0]
    check("claim carries sealed numbers only (no plain text)",
          not any(p in text for p in PLAIN) and len(base64.b64decode(item["debtor"]["number_sealed"])) > 41)
    claimed_id = item["instruction"]["id"]
    s, ins, _, _ = broker("GET", f"/v1/transactions/{claimed_id}")
    check("claimed instruction is submitted, in the batch",
          ins["status"] == "submitted" and ins["batch_id"] == batch["id"])
    s, _, text, _ = set_status(claimed_id, "completed")
    check("complete while the batch is only claimed refused (409)", s == 409, text[:160])
    s, _, text, _ = set_status(claimed_id, "cancelled")
    check("cancel a submitted instruction refused (409)", s == 409, text[:160])
    bid = batch["id"]
    s, _, text, _ = broker("POST", f"/settlement/batches/{bid}/written",
                           {"file_name": "check-x.csv", "file_sha256": "nothex"}, auth=True)
    check("written with a bad hash refused (400)", s == 400, text[:120])
    s, _, text, _ = broker("POST", f"/settlement/batches/{bid}/written",
                           {"file_name": "../etc/passwd", "file_sha256": "a" * 64}, auth=True)
    check("written with a path in the file name refused (400)", s == 400, text[:120])
    s, js, text, _ = broker("POST", f"/settlement/batches/{bid}/written",
                            {"file_name": "check-api.csv", "file_sha256": "a" * 64}, auth=True)
    check("written", s == 200 and js["status"] == "written", text[:120])
    s, _, _, _ = broker("POST", f"/settlement/batches/{bid}/written",
                        {"file_name": "check-api.csv", "file_sha256": "a" * 64}, auth=True)
    check("written twice refused (409)", s == 409)
    s, _, _, _ = broker("POST", f"/settlement/batches/{bid}/release", {"error": "late"}, auth=True)
    check("release after written refused (409)", s == 409)
    s, _, text, _ = broker("POST", f"/v1/transactions/{claimed_id}/result", {"status": "completed"})
    check("a web app can't record a bank result (403)", s == 403 and "Settlement app" in text, f"{s} {text[:120]}")
    s, _, text, _ = broker("POST", f"/v1/transactions/{claimed_id}/result", {"status": "completed"}, auth=True,
                           user="regress-bot")
    check("with the Settlement token, a person who isn't an admin can't either: the Broker checks (403)",
          s == 403 and "only admins" in text, f"{s} {text[:120]}")
    s, _, text, _ = broker("POST", f"/v1/transactions/{claimed_id}/result", {"status": "completed"}, auth=True,
                           user=None)
    check("... nor the Settlement app with no one named: only a correspondent result comes unnamed (403)",
          s == 403 and "admin" in text, f"{s} {text[:120]}")
    s, _, _, _ = broker("POST", f"/v1/transactions/{claimed_id}/result", {"status": "completed"}, anon=True)
    check("nor can a caller without a token (401)", s == 401)
    s, js, _, _ = set_status(claimed_id, "completed")
    check("complete once written (Settlement token)", s == 200 and js["status"] == "completed")
    s, _, _, _ = set_status(claimed_id, "failed")
    check("completed -> failed refused (409)", s == 409)
    # The other one: claim and release.
    s, js, _, _ = broker("POST", "/settlement/batches", {"rail": "check", "limit": 1}, auth=True)
    other = js["items"][0]["instruction"]["id"]
    bid2 = js["batch"]["id"]
    s, js, _, _ = broker("POST", f"/settlement/batches/{bid2}/release", {"error": "test release"}, auth=True)
    check("release", s == 200 and js["status"] == "released")
    s, ins, _, _ = broker("GET", f"/v1/transactions/{other}")
    check("released instruction is pending again, out of the batch",
          ins["status"] == "pending" and ins["batch_id"] is None)
    s, _, _, _ = broker("POST", f"/settlement/batches/{bid2}/written",
                        {"file_name": "x.csv", "file_sha256": "a" * 64}, auth=True)
    check("written after release refused (409)", s == 409)
    s, _, _, _ = broker("POST", "/settlement/batches/999999/release", {"error": "x"}, auth=True)
    check("unknown batch (404)", s == 404)
    s, _, _, _ = broker("POST", "/settlement/batches", {"rail": "swift"}, auth=True)
    check("unknown rail (400)", s == 400)
    s, _, text, _ = broker("POST", "/settlement/batches", {"rail": "card"}, auth=True)
    check("the card rail has no file any more: cards are bills (400)",
          s == 400 and "cards are bills" in text, f"{s} {text[:120]}")
    s, _, _, _ = set_status(other, "cancelled")
    check("released instruction can be cancelled", s == 200)

    start("Bindings: what a file is made from can't be changed in the database alone")
    s, t, _, _ = instr("bill_payment", 103, "USD", R["Jane Doe"], api, "bind-1")
    tid = t["id"] if s == 201 else 0
    check("a new instruction is bound when it's made",
          psql(f"SELECT binding IS NOT NULL FROM payment_instructions WHERE id = {tid}") == "t")
    check("... and so is the bill it pays, and the account it's paid from",
          psql(f"SELECT count(*) FROM party_bindings WHERE account_ref IN ('{api}', '{R['Jane Doe']}')") == "2")
    check("everything from before bindings was bound once, at the first start",
          psql("SELECT count(*) FROM binding_backfills") == "1"
          and psql("SELECT count(*) FROM payment_instructions WHERE binding IS NULL") == "0")
    saved = psql(f"SELECT encode(binding, 'hex') FROM payment_instructions WHERE id = {tid}")

    def claim_check():
        s, js, text, _ = broker("POST", "/settlement/batches", {"rail": "check"}, auth=True)
        js = js if isinstance(js, dict) else {}
        taken = [i["instruction"]["id"] for i in js.get("items", [])]
        why = [k["reason"] for k in js.get("skipped", []) if k["instruction_id"] == tid]
        if js.get("batch"):
            broker("POST", f"/settlement/batches/{js['batch']['id']}/release", {"error": "bindings test"}, auth=True)
        return tid in taken, why

    for label, do, undo in (
            ("its amount", f"UPDATE payment_instructions SET amount_minor = 99999 WHERE id = {tid}",
             f"UPDATE payment_instructions SET amount_minor = 103 WHERE id = {tid}"),
            ("the account it's paid from", f"UPDATE payment_instructions SET debtor_account = '{R['Sam Saver']}' WHERE id = {tid}",
             f"UPDATE payment_instructions SET debtor_account = '{R['Jane Doe']}' WHERE id = {tid}"),
            ("the biller's mailing address", f"UPDATE billers SET address_line1 = '9 Thief Lane' WHERE id = {sb['id']}",
             f"UPDATE billers SET address_line1 = '1 Api Way' WHERE id = {sb['id']}"),
            ("its binding, taken away", f"UPDATE payment_instructions SET binding = NULL WHERE id = {tid}",
             f"UPDATE payment_instructions SET binding = decode('{saved}', 'hex') WHERE id = {tid}"),
            ("the bill's binding, taken away", f"UPDATE party_bindings SET binding = decode('00', 'hex') WHERE account_ref = '{api}'",
             None)):
        before = psql(f"SELECT encode(binding, 'hex') FROM party_bindings WHERE account_ref = '{api}'")
        psql(do)
        taken, why = claim_check()
        check(f"{label} changed in the database: the claim leaves it out, pending, and says why",
              not taken and why and "isn't as the Broker wrote it" in why[0]
              and psql(f"SELECT status FROM payment_instructions WHERE id = {tid}") == "pending", f"{taken} {why}")
        psql(undo or f"UPDATE party_bindings SET binding = decode('{before}', 'hex') WHERE account_ref = '{api}'")
        taken, why = claim_check()
        check("... and takes it again once it's put back", taken and not why, f"{taken} {why}")
    check("each one left out is in the audit log",
          psql(f"SELECT count(*) FROM audit_log WHERE action = 'settlement.binding_failed' "
               f"AND target = 'instruction {tid}'") == "5")
    first = psql(f"SELECT detail FROM audit_log WHERE action = 'database.change' AND target = "
                 f"'payment_instructions {tid}' AND actor = 'payments' ORDER BY id LIMIT 1")
    check("the database logs a change to who pays whom, whoever makes it (its columns; the amount "
          "and date with their values)", re.fullmatch(r"changed amount_minor \(amount_minor \d+ → \d+\)", first),
          first)
    # A change the Broker makes itself is bound again: the biller's new address.
    s, _, text, _ = broker("PATCH", f"/v1/billers/{sb['id']}", {"address": addr("2 Api Way", "Boise", "ID", "83702")},
                           user="alice")
    taken, why = claim_check()
    check("a biller changed through the Broker: its bills are bound again, and paid", s == 200 and taken and not why,
          f"{s} {text[:120]} {taken} {why}")
    # But not when it had already been changed behind its back: that stays for an admin.
    psql(f"UPDATE billers SET city = 'Elsewhere' WHERE id = {sb['id']}")
    s, _, text, _ = broker("PATCH", f"/v1/billers/{sb['id']}", {"category": "utility"}, user="alice")
    taken, why = claim_check()
    check("... but one changed in the database first isn't bound again by a later change", s == 200 and not taken and why,
          f"{s} {text[:120]} {taken} {why}")
    psql(f"UPDATE billers SET city = 'Boise' WHERE id = {sb['id']}")
    psql(f"UPDATE billers SET category = 'other' WHERE id = {sb['id']}")
    taken, why = claim_check()
    check("... until it's put back as it was", taken and not why, f"{taken} {why}")
    set_status(tid, "cancelled")

    start("Settlement API: concurrent claims")
    for n in range(6):
        fx_instr("payment", 200 + n, "EUR", R["Jane Doe"], R["Belgique SA"], f"race-{n}")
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
    s, js, _, _ = broker("GET", "/v1/transactions?status=submitted")
    check("after releasing, nothing is left submitted", s == 200 and js == [])
    race = [i for i in broker("GET", "/v1/transactions?status=pending&limit=200")[1] if i["reference"].startswith("race-")]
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
    # Batches: a PPD one (class 200), then a CIE one for bill payments (class 220, credits
    # only), each with its own control record that adds up.
    batches, cur = [], None
    for l in lines:
        if l[0] == "5":
            cur = {"head": l, "det": []}
        elif l[0] == "6" and cur is not None:
            cur["det"].append(l)
        elif l[0] == "8" and cur is not None:
            cur["control"] = l
            batches.append(cur)
            cur = None
    if int(fc[1:7]) != len(batches):
        problems.append("batch count wrong")
    if [b["head"][50:53] for b in batches] not in (["PPD"], ["CIE"], ["PPD", "CIE"]):
        problems.append(f"unexpected batches {[b['head'][50:53] for b in batches]}")
    for n, b in enumerate(batches, 1):
        h, c, sec = b["head"], b["control"], b["head"][50:53]
        want_class = "220" if sec == "CIE" else "200"
        if h[1:4] != want_class or c[1:4] != want_class:
            problems.append(f"{sec} batch isn't service class {want_class}")
        if int(h[87:94]) != n or int(c[87:94]) != n:
            problems.append(f"{sec} batch numbered wrong")
        d = sum(int(l[29:39]) for l in b["det"] if l[1:3] in ("27", "37"))
        cr = sum(int(l[29:39]) for l in b["det"] if l[1:3] in ("22", "32"))
        if sec == "CIE" and d:
            problems.append("a debit in the CIE batch")
        if (int(c[4:10]) != len(b["det"]) or int(c[10:20]) != sum(int(l[3:11]) for l in b["det"]) % 10**10
                or int(c[20:32]) != d or int(c[32:44]) != cr):
            problems.append(f"{sec} batch control doesn't add up")
    return problems, debit


def nacha_entries(text):
    """The entry detail records: (code, routing, account number, amount, individual id, name,
    SEC code). A CIE entry has the name first (15) and the ID after it (22)."""
    out, sec = [], ""
    for l in text.split("\n"):
        if l[:1] == "5":
            sec = l[50:53]
        elif l[:1] == "6":
            if sec == "CIE":
                ident, name = l[54:76].strip(), l[39:54].strip()
            else:
                ident, name = l[39:54].strip(), l[54:76].strip()
            out.append((l[1:3], l[3:12], l[12:29].strip(), int(l[29:39]), ident, name, sec))
    return out


def settlement_file_tests(R, I, outbox):
    start("Settlement app: skipped accounts")
    # An ACH pull whose debtor is frozen after creation.
    s, sally, _, _ = open_ext("Skip Sally", {"kind": "us_bank", "routing_number": "021000021",
                                             "account_number": "8642097531", "account_type": "checking"})
    PLAIN.add("8642097531")
    s, sk, _, _ = instr("transfer", 700, "USD", sally["account_ref"], R["Jane Doe"], "skip-frozen")
    acct_status(sally, "frozen")
    s, q = write_file("ach")
    check("ACH file written, frozen-account instruction left out",
          "written" in q and q.get("skipped") == "1", str(q))
    ach_batch = int(q["written"])
    s, ins, _, _ = broker("GET", f"/v1/transactions/{sk['id']}")
    check("left-out instruction is still pending", ins["status"] == "pending" and ins["batch_id"] is None)
    acct_status(sally, "active")
    s, q = write_file("ach")
    check("after unfreezing, it goes in the next file", "written" in q and q.get("skipped") == "0", str(q))
    ach_batch2 = int(q["written"])
    s, q = write_file("ach")
    check("nothing left: empty ACH redirect", q.get("empty") == "ach", str(q))
    s, js, _, _ = req(P["settlement"], "POST", "/api/files", body={"rail": "book"})
    check("there's no 'book' file to write (400)", s == 400, f"{s} {js}")

    start("Settlement app: every rail's file")
    path, text = outbox_file(outbox, "ach", ach_batch)
    probs, debit = verify_nacha(text, len(I["ach"]))
    check("NACHA: structure, counts, entry hash, totals, check digits", not probs, "; ".join(probs))
    check("NACHA: holds the edge amount $99,999,999.99", "9999999999" in text)
    check("NACHA: sent to the Bank's routing number, as the originating bank",
          text.split("\n")[0][3:13].strip() == BANK_ROUTING,
          text.split("\n")[0][:40])
    entries = nacha_entries(text)
    ours = [e for e in entries if e[1] == BANK_ROUTING]
    check("NACHA: the Bank's own accounts are entries at its own routing number, with their issued numbers",
          len(ours) == len(I["ach"]) and all(re.fullmatch(r"\d{10}|" + BANK_BIN + r"\d{8}", e[2]) for e in ours),
          str([(e[1], len(e[2])) for e in entries]))
    for e in ours:
        ISSUED.setdefault(e[5].lower(), e[2])
        PLAIN.add(e[2])
    deposits = [ISSUED.get(n) for n in ("jane doe", "sam saver")]
    check("NACHA: issued numbers are random, not counted up (two opened in a row aren't neighbours)",
          all(deposits) and abs(int(deposits[0]) - int(deposits[1])) > 1
          and not any(d.startswith("100000000") for d in deposits), str(len([d for d in deposits if d])))
    check("NACHA: outside accounts' numbers decrypted into the file",
          "5550001" in text and "00012345678901234" in text)
    check("NACHA: savings accounts use codes 32/37", {"32", "37"} <= {e[0] for e in entries},
          str({e[0] for e in entries}))
    bills = [e for e in entries if e[4] == "CP12345678"]
    check("NACHA: a bill payment credits the biller's bank account, with the customer number as the ID",
          len(bills) == 1 and all(e[0] == "22" and e[1] == "021000021" and e[2] == "7770001112" for e in bills),
          str(bills))
    check("NACHA: bill payments credit the biller in a CIE batch of their own, with the payer's name",
          bills and all(e[6] == "CIE" and e[5] for e in bills)
          and all(e[6] == "PPD" for e in entries if e not in bills), str([(e[0], e[6]) for e in entries]))
    check("NACHA: no card in it: the Bank's own cards are paid by book, never by ACH",
          not any(e[2].startswith(BANK_BIN) for e in entries), str([e[2][:8] for e in entries]))
    raw = open(path, "rb").read() if path else b""
    check("the ACH file is sealed on disk: <name>.sealed, no account number in it",
          path and path.endswith(".sealed") and b"5550001" not in raw and b"NACHA" not in raw
          and not any(n.encode() in raw for n in ISSUED.values()), path)
    path2, text2 = outbox_file(outbox, "ach", ach_batch2)
    check("NACHA: second file has the skipped one", text2 and verify_nacha(text2, 1)[0] == [] and "8642097531" in text2)
    if os.name != "nt":
        check("outbox file is owner-only", (os.stat(path).st_mode & 0o777) == 0o600)

    s, q = write_file("bacs")
    path, text = outbox_file(outbox, "bacs", int(q["written"]))
    check("a file abroad is deleted from the outbox once the correspondent has it",
          path and path.startswith(RECEIVED) and not any(
              f.startswith(f"bacs-{int(q['written']):06d}-") for f in os.listdir(os.path.join(outbox, "bacs"))
              if os.path.isdir(os.path.join(outbox, "bacs"))), str(path))
    got = broker("GET", "/settlement", auth=True)[1]
    check("... and its SHA-256 stays with its batch",
          any(b["id"] == int(q["written"]) and b.get("file_sha256") == hashlib.sha256(text.encode()).hexdigest()
              for b in got.get("batches", [])) if text else False)
    check("... logged", "outbox: deleted a file the correspondent has" in open(
        os.path.join(WORK, "settlement.log"), encoding="utf-8", errors="replace").read())
    lines = text.rstrip("\n").split("\n")
    data = [l for l in lines if len(l) == 100]
    labels = [l for l in lines if len(l) == 80]
    check("Bacs: 100-character data records and 80-character labels", len(data) + len(labels) == len(lines)
          and len(data) == len(I["bacs"]) + 1, f"{len(data)} data, {len(labels)} labels, {len(lines)} lines")
    check("Bacs: a credit (99) to each payee, with its sort code and decrypted account number",
          sorted(l[:17] for l in data if l[15:17] == "99") == ["12345631415926099", "20000055779911099"],
          str([l[:17] for l in data]))
    check("Bacs: paid from the GBP nostro (400000 12345678), not the ACC- accounts",
          all(l[17:31] == "40000012345678" for l in data) and not any(n in text for n in ISSUED.values()))
    contra = [l for l in data if l[15:17] == "17"]
    check("Bacs: one contra debits the nostro with the total",
          len(contra) == 1 and contra[0][:14] == "40000012345678"
          and int(contra[0][35:46]) == sum(i["amount_minor"] for i in I["bacs"]), str(contra))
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
        check("SEPA: decrypted IBANs present",
              {"DE89370400440532013000", "ES9121000418450200051332", "FR1420041010050500013M02606"} <= ibans,
              str(ibans))
        check("SEPA: paid from the EUR nostro, at the correspondent", "DE02120300000000202051" in ibans
              and "<BICFI>MOCKUS33XXX</BICFI>" in text and not any(n in text for n in ISSUED.values()))
        names = [e.text for e in root.iter(f"{{{ns['p']}}}Nm")]
        check("SEPA: names transliterated to the SEPA character set",
              "Jurgen Muller" in names and "Cafe Lumiere" in names and "Espana SL" in names, str(names))
    except ET.ParseError as e:
        check("SEPA: parses as XML", False, str(e))

    s, q = write_file("check")
    path, text = outbox_file(outbox, "check", int(q["written"])) if "written" in q else (None, "")
    rows = list(csv.DictReader(io.StringIO(text or "")))
    chk = I["check"][0]
    row = next((r for r in rows if r["check_number"] == str(chk["id"])), {})
    check("Check: a check file, one row per check", s == 303 and path and path.endswith(".csv.sealed")
          and len(rows) == len(I["check"]), f"{q} {len(rows)} rows")
    check("Check: made out to the biller and mailed to its address, the customer number as the memo",
          row.get("payee_name") == "Water Co" and row.get("address_line1") == "8 Reservoir Rd"
          and row.get("city") == "Lakeview" and row.get("state") == "OR" and row.get("postal_code") == "97630"
          and row.get("amount") == "60.50" and row.get("currency") == "USD" and row.get("memo") == "W998877"
          and row.get("debtor_ref") == R["Jane Doe"], str(row))
    check("Check: no account number of the payer's (the Bank writes it) nor anyone else's",
          ISSUED.get("jane doe") and not any(n in text for n in ISSUED.values()), "")
    s, ins, _, _ = broker("GET", f"/v1/transactions/{chk['id']}")
    check("Check: the payment is submitted, waiting for someone to record the result",
          ins.get("status") == "submitted" and ins.get("rail") == "check", str(ins)[:160])
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview")
    check("... and the Settlement overview offers to record it",
          any(a["id"] == str(chk["id"]) and a["file_written"] for a in js["awaiting"]), str(s))
    s, js, _, _ = req(P["settlement"], "POST", f"/api/results/{chk['id']}", body={"status": "completed"})
    s2, ins, _, _ = broker("GET", f"/v1/transactions/{chk['id']}")
    check("... recorded there as cashed: completed", s == 200 and ins.get("status") == "completed",
          f"{s} {js} {ins.get('status')}")

    start("Settlement app: a batch's page")
    s, js, text, _ = broker("GET", f"/settlement/batches/{ach_batch}", auth=True, user=None)
    ids = [e["instruction"]["id"] for e in js.get("entries", [])] if s == 200 else []
    check("the Broker gives the Settlement app one batch with its entries, by id",
          s == 200 and js["batch"]["id"] == ach_batch and js["batch"]["file_name"] and ids == sorted(ids)
          and len(ids) == js["batch"]["instruction_count"], f"{s} {text[:200]}")
    check("... each party named and masked, nothing sealed", s == 200 and all(
        e["debtor"].startswith(e["instruction"]["debtor_account"]) and " · " in e["creditor"]
        for e in js["entries"]) and "sealed" not in text and not any(n in text for n in PLAIN), text[:200])
    s, _, _, _ = broker("GET", f"/settlement/batches/{ach_batch}")
    check("... and only to it: a web app's token is refused", s in (401, 403), str(s))
    s, _, _, _ = broker("GET", "/settlement/batches/999999", auth=True, user=None)
    check("... a batch that isn't there is 404", s == 404, str(s))
    s, ov, _, _ = req(P["settlement"], "GET", "/api/overview")
    check("the overview lists each batch, to open its page",
          any(b["id"] == str(ach_batch) for b in ov["batches"]), str(s))
    s, bj, page, _ = req(P["settlement"], "GET", f"/api/batches/{ach_batch}")
    check("the batch page: its rail, file and hash, and every entry, masked",
          s == 200 and bj["batch"]["id"] == str(ach_batch) and bj["batch"]["file_name"] == js["batch"]["file_name"]
          and bj["batch"]["sha"] == js["batch"]["file_sha256"] and [e["id"] for e in bj["entries"]] == [str(i) for i in ids]
          and not any(n in page for n in PLAIN), str(s))
    s, fj, _, _ = req(P["instructions"], "GET", "/api/transfers")
    check("an admin's Funds Transfer list names each filed one's batch",
          s == 200 and any(r["batch"] for r in fj["rows"]), str(s))
    s, fj, _, _ = req(P["instructions"], "GET", "/api/transfers", headers={"authorization": BOB_AUTH})
    check("... a user's doesn't", s == 200 and not any(r["batch"] for r in fj["rows"]), str(s))
    s, _, _, _ = req(P["settlement"], "GET", "/api/batches/999999")
    check("... one that isn't there is 404", s == 404, str(s))
    s, chk2, text, _ = instr("bill_payment", 2_025, "USD", R["Jane Doe"], chk["creditor_account"], "batch page")
    s, q = write_file("check")
    cb = int(q["written"]) if "written" in q else 0
    s, bj, _, _ = req(P["settlement"], "GET", f"/api/batches/{cb}")
    check("a check batch's page offers to record each check's result there",
          s == 200 and bj["can_record"] and any(e["id"] == str(chk2["id"]) and e["awaiting"] for e in bj["entries"]),
          str(s))
    s, js, _, _ = req(P["settlement"], "POST", f"/api/results/{chk2['id']}", body={"status": "failed"})
    check("... recording one says so", s == 200 and js["message"] == f"Instruction #{chk2['id']} recorded as failed.",
          f"{s} {js}")
    s, bj, _, _ = req(P["settlement"], "GET", f"/api/batches/{cb}")
    check("... and the batch shows it failed", s == 200 and any(e["id"] == str(chk2["id"]) and e["status"] == "failed"
                                                               and not e["awaiting"] for e in bj["entries"]), str(s))
    s, js, _, _ = req(P["settlement"], "POST", f"/api/results/{chk2['id']}", body={"status": "completed"})
    check("... a second result is refused (400), saying why", s == 400 and js["error"] == "bad_request", f"{s} {js}")

    start("Settlement app: CSV formula injection")
    # The check file is the CSV one: a biller's name (anyone may add one) and the payer's
    # reference are free text in it.
    def check_rows(*ids):
        s, q = write_file("check")
        path, text = outbox_file(outbox, "check", int(q["written"])) if "written" in q else (None, "")
        rows = {r["check_number"]: r for r in csv.DictReader(io.StringIO(text or ""))}
        return [rows.get(str(i), {}) for i in ids]

    s, evil, text, _ = add_biller("=HYPERLINK(\"http://x\")", "other", addr("1 Formula St"))
    check("a biller may be named like a formula", s == 201, f"{s} {text[:120]}")
    s, evil_bill, _, _ = open_bill(evil["id"], "EVILFORMULA1")
    PLAIN.add("EVILFORMULA1")
    s, js, _, _ = instr("bill_payment", 50, "USD", R["Jane Doe"], evil_bill["account_ref"], "+cmd|' /C calc'!A0")
    row, = check_rows(js["id"])
    check("cells starting with = or + are neutralised",
          row.get("payee_name", "").startswith("'=") and row.get("reference", "").startswith("'+"),
          f"{row.get('payee_name')!r} {row.get('reference')!r}")

    # The less obvious ways in: leading spaces, a full-width "=" or "@", a leading minus.
    def neutral(cell):
        return cell.startswith("'") or not (cell[:1].isspace() or cell.lstrip()[:1] in "=+-@＝＋－＠")
    s, sly, _, _ = add_biller("－1+1 Services", "other", addr("2 Formula St"))
    s, sly_bill, _, _ = open_bill(sly["id"], "SLYFORMULA2")
    PLAIN.add("SLYFORMULA2")
    ids = [instr("bill_payment", 51, "USD", R["Jane Doe"], sly_bill["account_ref"], ref)[1]["id"]
           for ref in ("  @SUM(A1)", "＝SUM(A1)")]
    rows = check_rows(*ids)
    check("full-width signs and leading spaces are neutralised too",
          len(rows) == 2 and all(r and neutral(r["payee_name"]) and neutral(r["reference"]) for r in rows),
          str([(r.get("payee_name"), r.get("reference")) for r in rows]))

    start("Settlement app: tampered and mismatched keys")
    # Copy one account's sealed number onto another: it must not open (bound to the ref).
    s, t1, _, _ = open_ext("Tamper Target", {"kind": "us_bank", "routing_number": "021000021",
                                             "account_number": "5105105105", "account_type": "checking"})
    PLAIN.add("5105105105")
    untampered = psql(f"SELECT encode(number_sealed, 'hex') FROM external_accounts "
                      f"WHERE account_ref='{t1['account_ref']}'")
    psql(f"UPDATE external_accounts SET number_sealed=(SELECT number_sealed FROM external_accounts "
         f"WHERE account_ref='{R['Pat Payee']}') WHERE account_ref='{t1['account_ref']}'")
    s, tj, _, _ = instr("transfer", 60, "USD", t1["account_ref"], R["Jane Doe"], "tampered")
    s, q = write_file("ach")
    # Its binding no longer checks, so the Broker leaves it out before the Settlement app
    # even tries to open it (were it handed over, the seal wouldn't open either: it's
    # bound to its reference).
    check("a sealed number moved to another account: the claim leaves its instruction out (binding)",
          "written" not in q and "failed" not in q and q.get("skipped") == "1", str(q))
    s, ins, _, _ = broker("GET", f"/v1/transactions/{tj['id']}")
    check("its instruction is still pending", ins["status"] == "pending")
    s, js, _, _ = req(P["wrongkey"], "GET", "/api/overview")
    check("app with the wrong private key warns on its page",
          s == 200 and "seals account numbers with key" in (js["key_mismatch"] or ""), f"{s} {js and js['key_mismatch']}")
    s, q = write_file("ach", port=P["wrongkey"])
    check("wrong-key app can't write a file", "written" not in q, str(q))
    s, ins, _, _ = broker("GET", f"/v1/transactions/{tj['id']}")
    check("instruction still pending after the wrong-key attempt", ins["status"] == "pending")
    check("wrong-key outbox stays empty (but for its id)",
          not any([f for f in files if f != "outbox-id"] for _, _, files in os.walk(os.path.join(WORK, "outbox-wrong"))))
    set_status(tj["id"], "cancelled")
    # Put the number back: a key rotation would stop at one no one can open.
    psql(f"UPDATE external_accounts SET number_sealed=decode('{untampered}', 'hex') "
         f"WHERE account_ref='{t1['account_ref']}'")
    check("the Settlement app had nothing to re-seal on a fresh database",
          "re-sealed" not in open(os.path.join(WORK, "settlement.log"), encoding="utf-8", errors="replace").read())

    start("Instructions: lifecycle after settlement")
    # Payments abroad are answered by the correspondent (see correspondent_tests).
    sub = [i for i in broker("GET", "/v1/transactions?status=submitted&limit=200")[1]
           if i["rail"] not in ("bacs", "sepa", "wire")]
    check("everything settled is submitted", len(sub) >= 8, str(len(sub)))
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


# ---------------------------------------------------------------- migration

MIGRATIONS = os.path.join(REPO, "services", "broker", "migrations")
FAMILIES_MIGRATION = "20261128000000_account_families.sql"


def lpsql(sql, db="legacy"):
    """psql on the legacy database, as the admin."""
    return psql_in(db, sql)


def psql_in(db, sql=None, stdin=None):
    out = subprocess.run(["docker", "exec", "-i", DB_CONTAINER, "psql", "-U", "payments", db,
                          "-v", "ON_ERROR_STOP=1", "-tAq"] + (["-c", sql] if sql else []),
                         input=stdin, capture_output=True, text=True, encoding="utf-8")
    if out.returncode != 0:
        raise RuntimeError(out.stderr)
    return out.stdout.strip()


def past_migration_tests():
    """What the one-off data migrations left behind, checked on the database the suite
    ran on. (They converted bills from before the biller directory, closed external cards
    when cards became bills, and opened the ledger with balances; the cluster has run
    them, and a new database has nothing for them to convert, so their rules are what's
    left to keep.)"""
    start("Migration: what past migrations leave in force")
    want = {
        "billing_accounts_open_has_biller": "an open bill always has a biller",
        "external_accounts_cards_closed": "an external card is never open",
        "billers_private_until_electronic": "a biller is private exactly while it has no bank details",
        "fx_fee_with_fx": "a payment abroad always records its fee",
        "billers_merged_retired": "only a retired biller was merged into another",
        "entry_instruction": "a ledger entry for a payment names it",
    }
    have = set(psql("SELECT conname FROM pg_constraint").split())
    for name, rule in want.items():
        check(f"{rule} ({name})", name in have)
    trig = psql("SELECT count(*) FROM pg_trigger WHERE tgname = 'ledger_lines_balance'")
    check("every ledger entry must balance (ledger_lines_balance)", trig == "1", trig)
    off = psql("SELECT count(*) FROM (SELECT entry_id, currency FROM ledger_lines GROUP BY entry_id, currency "
               "HAVING sum(amount_minor) <> 0) x")
    check("... and every entry the suite posted does", off == "0", off)
    try:
        psql("UPDATE external_accounts SET status = 'active' WHERE kind = 'card'")
        n = psql("SELECT count(*) FROM external_accounts WHERE kind = 'card' AND status <> 'closed'")
        check("... the rules hold on the data too: no open external card", n == "0", n)
    except RuntimeError as e:
        check("... the rules hold on the data too: reopening a card is refused", "cards_closed" in str(e), str(e)[:160])
    n = psql("SELECT count(*) FROM billing_accounts WHERE biller_id IS NULL AND status <> 'closed'")
    check("... and no open bill without a biller", n == "0", n)


def migration_tests(keys, R):
    """A database from before the account families: its accounts become EXT-, keep their
    instructions, and the Settlement app re-seals their numbers under the new references."""
    import hashlib
    start("Migration: old accounts become EXT-")
    psql("CREATE DATABASE legacy")
    files = sorted(f for f in os.listdir(MIGRATIONS) if f.endswith(".sql"))
    older = files[:files.index(FAMILIES_MIGRATION)]
    # The migrations as `broker migrate` applied them before this one: the same SQL, and
    # sqlx's bookkeeping (a SHA-384 of each file), so only the new one is left to run.
    psql_in("legacy", stdin="""CREATE TABLE _sqlx_migrations (
        version BIGINT PRIMARY KEY, description TEXT NOT NULL,
        installed_on TIMESTAMPTZ NOT NULL DEFAULT now(), success BOOLEAN NOT NULL,
        checksum BYTEA NOT NULL, execution_time BIGINT NOT NULL);""")
    for f in older:
        sql = open(os.path.join(MIGRATIONS, f), "rb").read()
        psql_in("legacy", stdin=sql.decode("utf-8"))
        version, desc = f[:-4].split("_", 1)
        lpsql(f"INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) "
              f"VALUES ({version}, '{desc.replace('_', ' ')}', true, "
              f"'\\x{hashlib.sha384(sql).hexdigest()}', 1)")
    # Old accounts, ACC- under the old scheme. Their seals are real ones (bound to these
    # references) taken from the Bank's own accounts in the main database, so the
    # Settlement app can open them; the numbers they hold are known from the ACH file.
    lpsql("SELECT setval('account_ref_seq', 5000)")
    old = {}
    for name, kind, src in (("Legacy Lou", "us_bank", "Jane Doe"), ("Legacy Liz", "us_bank", "Sam Saver"),
                            ("Legacy Uma", "uk_bank", "Carla Card")):
        ref = R[src]
        seal = psql(f"SELECT encode(number_sealed, 'hex') FROM bank_accounts WHERE account_ref = '{ref}'")
        cols = ("routing_number, account_type", "'021000021', 'checking'") if kind == "us_bank" else \
            ("sort_code", "'123456'")
        lpsql(f"INSERT INTO accounts (account_ref, name, currency, kind, {cols[0]}, number_sealed, number_masked, "
              f"fingerprint) VALUES ('{ref}', '{name}', '{'USD' if kind == 'us_bank' else 'GBP'}', '{kind}', "
              f"{cols[1]}, decode('{seal}', 'hex'), 'XXXXXX0000', decode(repeat('{len(old):02x}', 32), 'hex'))")
        old[name] = (ref, "EXT-" + ref[4:], seal)
    lou, liz = old["Legacy Lou"], old["Legacy Liz"]
    lpsql(f"INSERT INTO payment_instructions (kind, amount_minor, currency, debtor_account, creditor_account, "
          f"reference, rail) VALUES ('payment', 1234, 'USD', '{lou[0]}', '{liz[0]}', 'legacy pending', 'ach')")
    legacy_url = ADMIN_URL.replace("/payments?", "/legacy?")
    out = broker_migrate(BROKER_DB_PASSWORD, url=legacy_url)
    check("`broker migrate` on a database with accounts but no owner for them is refused, saying "
          "EXISTING_DATA_OWNER is needed", out.returncode != 0 and "EXISTING_DATA_OWNER" in out.stderr + out.stdout,
          (out.stdout + out.stderr)[-300:])
    out = broker_migrate(BROKER_DB_PASSWORD, url=legacy_url, owner="not a name!")
    check("... and an owner that isn't a user name is refused", out.returncode != 0
          and "EXISTING_DATA_OWNER" in out.stderr + out.stdout, (out.stdout + out.stderr)[-300:])
    out = broker_migrate(BROKER_DB_PASSWORD, url=legacy_url, owner="regress-bot")
    check("`broker migrate` applies the account families and owners to an older database",
          out.returncode == 0, (out.stdout + out.stderr)[-400:])
    if out.returncode != 0:
        return
    check("... every old account now belongs to EXISTING_DATA_OWNER (regress-bot)",
          lpsql("SELECT string_agg(DISTINCT owner, ',') FROM external_accounts") == "regress-bot")
    check("... and so does the old instruction, which the audit log has no record of",
          lpsql("SELECT string_agg(DISTINCT submitted_by, ',') FROM payment_instructions") == "regress-bot")
    check("... the old accounts table is gone", lpsql("SELECT to_regclass('accounts') IS NULL") == "t")
    rows = lpsql("SELECT account_ref || '|' || kind || '|' || coalesce(scheme, '') || '|' || sealed_ref "
                 "FROM external_accounts ORDER BY id").splitlines()
    check("... each account is now EXT-, same number, still sealed under its old reference",
          rows == [f"{lou[1]}|us_bank||{lou[0]}", f"{liz[1]}|us_bank||{liz[0]}",
                   f"{old['Legacy Uma'][1]}|foreign_bank|bacs|{old['Legacy Uma'][0]}"], str(rows))
    ins = lpsql("SELECT debtor_account || '|' || creditor_account || '|' || status FROM payment_instructions")
    check("... and its instructions point at the new references", ins == f"{lou[1]}|{liz[1]}|pending", ins)
    check("... and no ACC- account is left behind",
          lpsql("SELECT count(*) FROM account_refs WHERE family <> 'external'") == "0")

    start("Migration: re-sealing under the new references")
    burl = f"https://127.0.0.1:{P['broker2']}"
    legacy_db = DB_URL.replace("/payments?", "/legacy?")
    tls = dict(TLS_CERT=os.path.join(CERTS, "broker.crt"), TLS_KEY=os.path.join(CERTS, "broker.key"))
    launch("broker2", "broker", dict(DATABASE_URL=legacy_db, PORT=str(P["broker2"]), **tls,
                                     SEAL_PUBLIC_KEY=keys["SEAL_PUBLIC_KEY"], FINGERPRINT_KEY=keys["FINGERPRINT_KEY"],
                                     SETTLEMENT_TOKEN=TOKEN, APP_TOKEN=APP_TOKEN,
                                     IDENTITY_PUBLIC_KEY=IKEYS["IDENTITY_PUBLIC_KEY"]))
    check("a Broker starts on the migrated database", wait_up(P["broker2"]))
    s, js, _, _ = broker("GET", "/settlement/reseal", auth=True, port=P["broker2"])
    check("it lists the three numbers waiting to be re-sealed (Settlement token)",
          s == 200 and len(js["items"]) == 3, f"{s} {str(js)[:200]}")
    s, _, _, _ = broker("GET", "/settlement/reseal", port=P["broker2"])
    check("... and only to the Settlement app (403)", s == 403, str(s))
    outbox2 = os.path.join(WORK, "outbox-legacy")
    os.makedirs(outbox2, exist_ok=True)
    launch("settlement2", "settlement-app", dict(
        BROKER_URL=burl, PORT=str(P["settlement2"]), SEAL_PRIVATE_KEY=keys["SEAL_PRIVATE_KEY"],
        SETTLEMENT_TOKEN=TOKEN, OUTBOX_DIR=outbox2, BROKER_CA=os.path.join(CERTS, "ca.crt"),
        RECOVER_STALE_MINUTES="0",
        IDENTITY_URL=f"http://127.0.0.1:{P['identity']}", SESSION_CHECK_TOKEN=IKEYS["SESSION_CHECK_TOKEN"]))
    check("its Settlement app starts", wait_up(P["settlement2"]))
    for _ in range(30):
        if lpsql("SELECT count(*) FROM external_accounts WHERE sealed_ref <> account_ref") == "0":
            break
        time.sleep(1)
    rows = lpsql("SELECT account_ref || '|' || sealed_ref || '|' || encode(number_sealed, 'hex') "
                 "FROM external_accounts ORDER BY id").splitlines()
    check("the Settlement app re-seals every number under its EXT- reference, at start-up",
          [r.split("|")[:2] for r in rows] == [[o[1], o[1]] for o in old.values()]
          and all(r.split("|")[2] != o[2] for r, o in zip(rows, old.values())), str([r[:40] for r in rows]))
    log = re.sub(r"\x1b\[[0-9;]*m", "", open(os.path.join(WORK, "settlement2.log"), encoding="utf-8",
                                             errors="replace").read())
    check("... and logs how many", "re-sealed account numbers" in log and "count=3" in log, log[-300:])
    s, js, _, _ = broker("GET", "/settlement/reseal", auth=True, port=P["broker2"])
    check("... leaving none waiting", s == 200 and js["items"] == [], str(js)[:120])
    s, _, text, _ = broker("POST", "/settlement/reseal", {"items": [{"account_ref": lou[1], "sealed_ref": lou[0],
                                                                      "number_sealed": "AAAA"}]},
                           auth=True, port=P["broker2"])
    check("a re-seal that no longer matches is refused (nothing changes)", s in (400, 409)
          and lpsql(f"SELECT sealed_ref FROM external_accounts WHERE account_ref = '{lou[1]}'") == lou[1],
          f"{s} {text[:160]}")

    # The new seal opens: pay the old account from a new ACC- account, and write the file.
    s, acc, text, _ = open_bank("Legacy Bank", {"kind": "deposit", "account_type": "checking"}, port=P["broker2"])
    check("a new Bank account opens on the migrated database, numbered after the old ones",
          s == 201 and int(acc["account_ref"][4:]) > 5000, f"{s} {text[:160]}")
    s, pay, text, _ = instr("payment", 4321, "USD", acc["account_ref"], lou[1], "to a migrated account",
                            port=P["broker2"])
    check("... and pays a migrated account by ACH", s == 201 and pay["rail"] == "ach", f"{s} {text[:160]}")
    s, q = write_file("ach", port=P["settlement2"])
    check("the ACH file is written; the old EXT -> EXT instruction is left out (the Bank no longer moves "
          "money between two outside accounts)", "written" in q and q.get("skipped") == "1", str(q))
    if "written" in q:
        _, text = outbox_file(outbox2, "ach", int(q["written"]))
        lou_entry = [e for e in nacha_entries(text) if e[1] == "021000021"]
        want = ISSUED.get("jane doe")
        check("... and the migrated account's number opened from its new seal",
              want and len(lou_entry) == 1 and lou_entry[0][2] == want and lou_entry[0][3] == 4321,
              str([(e[1], e[3]) for e in lou_entry]))
    s, js, _, _ = broker("GET", "/v1/transactions?status=pending", port=P["broker2"])
    left = [i for i in js if i["reference"] == "legacy pending"] if s == 200 else []
    check("the old instruction is still pending: dated the day it was made, so it's being sent "
          "(no cancel, 409)",
          len(left) == 1 and broker("POST", f"/v1/payments/{left[0]['id']}/cancel", port=P["broker2"])[0] == 409,
          str(left))


def access_tests(R):
    start("Broker: who may call what")
    for path in ("/v1/transactions", "/v1/transactions/1", "/v1/payments", "/v1/payments/1",
                 "/v1/bill-payments", "/v1/accounts", "/v1/bank-accounts", "/v1/bank-accounts/1",
                 "/v1/external-accounts", "/v1/billing-accounts/1", "/summary"):
        s, _, _, _ = broker("GET", path, anon=True)
        check(f"GET {path} without a token (401)", s == 401, str(s))
    s, _, _, _ = broker("GET", "/v1/transactions", token="x" * 44)
    check("an unknown token (401)", s == 401)
    s, _, _, _ = req(P["broker"], "GET", "/v1/transactions", headers={"authorization": f"Bearer{APP_TOKEN}"})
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
    s, _, _, _ = broker("POST", "/v1/external-accounts", {"name": "Nobody", "details": {"kind": "us_bank"}}, anon=True)
    check("opening an account without a token (401)", s == 401)
    s, _, _, _ = broker("POST", "/v1/bank-accounts", {"name": "Nobody", "details": {"kind": "deposit",
                                                                                    "account_type": "checking"}},
                        auth=True)
    check("the Settlement token can't open a Bank account (403)", s == 403)
    for path in ("/v1/accounts", "/v1/bank-accounts", "/v1/external-accounts", "/v1/billing-accounts"):
        s, _, _, _ = broker("GET", path, auth=True)
        check(f"the Settlement token can't list {path} (403)", s == 403)
    s, _, _, _ = broker("GET", "/summary", auth=True)
    check("the Settlement token can't read the summary (403)", s == 403)
    s, _, _, _ = broker("POST", "/v1/payments", {"amount_minor": 5, "currency": "USD",
                                                   "debtor_account": R["Jane Doe"],
                                                   "creditor_account": R["Acme Supplies"],
                                                   "reference": "as-settlement"}, auth=True)
    check("the Settlement token can't create instructions (403)", s == 403)
    s, pend, text, _ = instr("payment", 77, "USD", R["Jane Doe"], R["Acme Supplies"], "access-cancel")
    check("(a pending payment)", s == 201, f"{s} {text[:200]}")
    s, _, _, _ = broker("POST", f"/v1/payments/{pend['id']}/cancel", auth=True)
    check("the Settlement token can't cancel (403)", s == 403)
    s, js, _, _ = broker("GET", f"/v1/transactions/{pend['id']}", auth=True)
    check("but can read instructions", s == 200 and js["status"] == "pending")
    s, _, _, _ = broker("POST", f"/v1/payments/{pend['id']}/cancel", anon=True)
    check("cancel without a token (401)", s == 401)
    check("cancel with the web apps' token", set_status(pend["id"], "cancelled")[0] == 200)

    start("Web apps: sessions")
    for app in ("money", "instructions", "disbursements", "billpay", "accounts", "external", "settlement"):
        s, _, _, loc = req(P[app], "GET", "/", anon=True)
        check(f"{app}: a page without a session goes to sign in, and back",
              s == 303 and loc == f"/identity/sign-in?return={BASES[app]}", f"{s} {loc}")
    s, _, _, loc = req(P["instructions"], "GET", "/?status=pending", anon=True)
    check("... query string included", loc == "/identity/sign-in?return=/money/transfers%3Fstatus%3Dpending", loc)
    r = http_get_raw(P["instructions"], "/money/transfers", {"authorization": WEB_AUTH})
    check("a name and password (HTTP Basic) no longer sign anyone in", r[0] == 303 and "www-authenticate" not in r[1],
          str(r[0]))
    s, _, _, loc = req(P["instructions"], "GET", "/", headers={"cookie": "__Host-session=" + "A" * 43})
    check("a made-up session token: sign in", to_sign_in(s, loc), f"{s} {loc}")
    wrong = basic("alice", "not-the-password-at-all")
    s, _, _, loc = req(P["instructions"], "GET", "/", headers={"authorization": wrong})
    check("a wrong password gets no session", to_sign_in(s, loc), f"{s} {loc}")
    alice_pw = credentials(WEB_AUTH)[1]
    for label, name in (("someone who isn't a user", "admin"), ("bob, with alice's password", "bob")):
        s, _, _, loc = req(P["instructions"], "GET", "/", headers={"authorization": basic(name, alice_pw)})
        check(f"{label} gets no session", to_sign_in(s, loc), f"{s} {loc}")
    check("bob signs in with his own password",
          req(P["instructions"], "GET", "/api/transfers", headers={"authorization": BOB_AUTH})[0] == 200)
    for path in ("/connectivity", "/status", "/no-such-page"):
        s, _, _, loc = req(P["accounts"], "GET", path, anon=True)
        check(f"{path} needs a session too", to_sign_in(s, loc), f"{s} {loc}")
    check("/health stays open (probes, the Bank's home page)", req(P["accounts"], "GET", "/health", anon=True)[0] == 200)
    check("the Bank's stylesheet (for sign-in and error pages) stays open",
          req(P["bank"], "GET", "/static/style.css", anon=True)[0] == 200)
    before = psql("SELECT count(*) FROM payment_instructions")
    s, js, _, loc = req(P["instructions"], "POST", "/api/transfers", anon=True,
                        body={"amount": "1.00", "currency": "USD", "debtor_account": R["Jane Doe"],
                              "creditor_account": R["Acme Supplies"], "reference": "anon"})
    check("a payment sent without a session isn't carried out (401 sign_in, not a redirect)",
          s == 401 and not loc and (js or {}).get("error") == "sign_in", f"{s} {loc}")
    check("... nothing was created", psql("SELECT count(*) FROM payment_instructions") == before)
    s, js, _, loc = req(P["settlement"], "POST", "/api/files", body={"rail": "ach"}, anon=True)
    check("writing a file without a session isn't done either", s == 401, f"{s} {loc}")
    s, _, page, loc = req(P["noident"], "GET", "/")
    check("a component that can't reach Identity refuses (503), without sending anyone round to sign in",
          s == 503 and not loc and "Can't check your sign-in" in html.unescape(page), f"{s} {loc}")

    start("Web apps: cross-site forms")
    pay = {"amount": "1.00", "currency": "USD", "debtor_account": R["Jane Doe"],
           "creditor_account": R["Acme Supplies"], "reference": "csrf"}
    before = len(broker("GET", "/v1/transactions?status=pending&limit=200")[1])
    for label, h in [("Sec-Fetch-Site: cross-site", {"sec-fetch-site": "cross-site"}),
                     ("Sec-Fetch-Site: same-site (another app)", {"sec-fetch-site": "same-site"}),
                     ("Origin of another site", {"origin": "http://evil.example"}),
                     ("Origin of another app", {"origin": f"http://127.0.0.1:{P['accounts']}"}),
                     ("Origin: null", {"origin": "null"})]:
        h = dict(h, authorization=WEB_AUTH)
        s, _, _, _ = req(P["instructions"], "POST", "/api/transfers", body=pay, headers=h)
        check(f"{label}: refused (403)", s == 403, str(s))
    s, _, _, _ = req(P["settlement"], "POST", "/api/files", body={"rail": "ach"},
                     headers={"sec-fetch-site": "cross-site", "authorization": WEB_AUTH})
    check("a cross-site 'write file' is refused (403)", s == 403)
    after = len(broker("GET", "/v1/transactions?status=pending&limit=200")[1])
    check("nothing was created by the refused forms", before == after, f"{before} -> {after}")
    s, js, _, _ = req(P["instructions"], "POST", "/api/transfers", body=dict(pay, reference="same-origin"),
                      headers={"sec-fetch-site": "same-origin", "authorization": WEB_AUTH})
    check("the app's own page (Sec-Fetch-Site: same-origin) works", s == 200 and js.get("id"), f"{s} {js}")
    if s == 200:
        set_status(int(js["id"]), "cancelled")
    s, js, _, _ = req(P["instructions"], "POST", "/api/transfers", body=dict(pay, reference="same-origin-2"),
                      headers={"origin": f"http://127.0.0.1:{P['instructions']}", "authorization": WEB_AUTH})
    check("the app's own page (matching Origin) works", s == 200 and js.get("id"), f"{s} {js}")
    if s == 200:
        set_status(int(js["id"]), "cancelled")
    s, _, _, _ = req(P["instructions"], "GET", "/api/transfers", headers={"sec-fetch-site": "cross-site",
                                                                       "authorization": WEB_AUTH})
    check("a read from a link on another site isn't refused (only writes are)", s == 200, str(s))

    start("Bank results in the Settlement app")
    s, a, _, _ = instr("payment", 333, "USD", R["Jane Doe"], R["Acme Supplies"], "bank-result")
    s, q = write_file("ach")
    check("ACH file written for the bank-result check", "written" in q, str(q))
    s, js, _, _ = req(P["instructions"], "GET", "/api/transfers?status=submitted")
    row = next((r for r in (js or {}).get("rows", []) if r["id"] == str(a["id"])), {})
    check("Funds Transfer shows a submitted payment as awaiting the bank, without Cancel",
          s == 200 and row.get("awaiting_bank") is True and row.get("can_cancel") is False, str(row)[:200])
    s, _, _, _ = req(P["instructions"], "POST", f"/api/transfers/{a['id']}/cancel", body={})
    check("Funds Transfer can't change it (400), and it isn't changed",
          s in (400, 409) and broker("GET", f"/v1/transactions/{a['id']}")[1]["status"] == "submitted", str(s))
    s, js, _, _ = req(P["settlement"], "POST", f"/api/results/{a['id']}", body={"status": "completed"})
    check("Settlement records it", s == 200 and broker("GET", f"/v1/transactions/{a['id']}")[1]["status"] == "completed",
          f"{s} {js}")

    # Settlement's JSON API, as the frontend uses it (admins only).
    s, js, _, loc = req(P["settlement"], "GET", "/api/overview", anon=True)
    check("Settlement's API without a session: 401 sign_in", s == 401 and not loc and (js or {}).get("error") == "sign_in",
          f"{s} {loc} {js}")
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview", headers={"authorization": BOB_AUTH})
    check("... as bob (a user): 403 admins_only", s == 403 and (js or {}).get("error") == "admins_only", f"{s} {js}")
    s, a2, _, _ = instr("payment", 444, "USD", R["Jane Doe"], R["Acme Supplies"], "bank-result-api")
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview")
    ach = next((r for r in (js or {}).get("rails", []) if r["rail"] == "ach"), {})
    check("the overview: each rail with its pending count, the outbox, not kept",
          s == 200 and ach.get("pending", 0) >= 1 and ach.get("label") == "ACH" and js["outbox"]
          and LAST_HEADERS.get("cache-control") == "no-store", f"{s} {ach}")
    s, js, _, _ = req(P["settlement"], "POST", "/api/files", form={"rail": "ach"})
    check("... writing a file with a form post: 415", s == 415 and js["error"] == "json_only", f"{s} {js}")
    s, js, _, _ = req(P["settlement"], "POST", "/api/files", body={"rail": "nowhere"})
    check("... a rail that isn't one: 400", s == 400 and js["error"] == "bad_request", f"{s} {js}")
    s, js, _, _ = req(P["settlement"], "POST", "/api/files", body={"rail": "ach"})
    api_batch = (js or {}).get("batch_id")
    check("... the ACH file written, in the page's words",
          s == 200 and js["is_error"] is False and api_batch and js["message"].startswith(f"Batch #{api_batch}: ")
          and "written with" in js["message"], f"{s} {js}")
    s, js, _, _ = req(P["settlement"], "POST", "/api/files", body={"rail": "ach"})
    check("... again: nothing to send", s == 200 and js["message"].startswith("Nothing to send on ACH")
          and js["batch_id"] is None, f"{s} {js}")
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview")
    aw = next((x for x in (js or {}).get("awaiting", []) if x["id"] == str(a2["id"])), {})
    bt = next((x for x in (js or {}).get("batches", []) if x["id"] == api_batch), {})
    check("... it awaits the bank, its file written; the batch has a name and hash",
          aw.get("file_written") is True and aw.get("from_correspondent") is False and aw.get("batch_id") == api_batch
          and bt.get("status") == "written" and bt.get("file_name") and len(bt.get("sha", "")) == 64, f"{aw} {bt}")
    s, js, _, _ = req(P["settlement"], "GET", f"/api/batches/{api_batch}")
    e = next((x for x in (js or {}).get("entries", []) if x["id"] == str(a2["id"])), {})
    check("the batch: its entry masked, awaiting, with Complete / Fail allowed",
          s == 200 and js["can_record"] is True and js["abroad"] is False and e.get("awaiting") is True
          and e.get("status") == "submitted" and e.get("amount") == "4.44" and "XXX" in e.get("from", ""), f"{s} {js}")
    s, js, _, _ = req(P["settlement"], "GET", "/api/batches/999999")
    check("... no such batch: 404 not_found", s == 404 and js["error"] == "not_found", f"{s} {js}")
    s, js, _, _ = req(P["settlement"], "POST", f"/api/results/{a2['id']}", body={"status": "cancelled"})
    check("a bank result can't be 'cancelled' (400)", s == 400, f"{s} {js}")
    s, js, _, _ = req(P["settlement"], "POST", f"/api/results/{a2['id']}", body={"status": "completed"},
                      headers={"sec-fetch-site": "cross-site", "authorization": WEB_AUTH})
    check("... a cross-site one is refused (403)", s == 403, f"{s} {js}")
    s, js, _, _ = req(P["settlement"], "POST", f"/api/results/{a2['id']}", body={"status": "completed"})
    check("... recorded Complete", s == 200 and js["message"] == f"Instruction #{a2['id']} recorded as completed.",
          f"{s} {js}")
    check("... it's completed", broker("GET", f"/v1/transactions/{a2['id']}")[1]["status"] == "completed")
    s, js, _, _ = req(P["settlement"], "POST", f"/api/results/{a2['id']}", body={"status": "failed"})
    check("... again: a 400 that says why", s == 400 and "already completed" in js["message"].lower(), f"{s} {js}")


def tls_tests():
    start("TLS")
    # The mock correspondent bank too: HTTPS only, under its own certificate.
    try:
        c = http.client.HTTPConnection("127.0.0.1", P["correspondent"], timeout=10)
        c.request("GET", "/health")
        plain = c.getresponse().status
    except (OSError, http.client.HTTPException) as e:
        plain = type(e).__name__
    check("plain HTTP to the correspondent gets no answer", plain != 200, str(plain))
    for name in ("broker", "settlement"):
        with open(os.path.join(WORK, f"{name}.log"), encoding="utf-8", errors="replace") as f:
            log = f.read()
        check(f"the {name} reaches the correspondent over HTTPS (no plain-HTTP warning)",
              "correspondent bank at https://" in log and "CORRESPONDENT_URL http" not in log)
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
    # An app that trusts another CA can't reach the Broker: its connectivity check says so,
    # and its log says why.
    s, js, _, _ = req(P["othercak"], "GET", "/status")
    with open(os.path.join(WORK, "othercak.log"), encoding="utf-8") as f:
        log = f.read().lower()
    check("an app that trusts another CA can't reach the Broker",
          s == 200 and not js["broker"]["reachable"] and "certificate" in log, str(s))
    s, js, _, _ = req(P["instructions"], "GET", "/status")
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
    s, js, _, _ = req(P["tlsapp"], "GET", "/api/app")
    check("... and serves its API over HTTPS, trusted through our CA", s == 200 and js and js.get("name"), str(s))
    names = {}
    for name in ("instruction-app", "instruction-app.payment-system.svc", "account-app"):
        try:
            with socket.create_connection(("127.0.0.1", P["tlsapp"]), timeout=10) as raw:
                with ours.wrap_socket(raw, server_hostname=name):
                    names[name] = "ok"
        except ssl.SSLCertVerificationError:
            names[name] = "verify failed"
    check("each app's certificate carries its own name, not another app's",
          names == {"instruction-app": "ok", "instruction-app.payment-system.svc": "ok",
                    "account-app": "verify failed"},
          str(names))
    s, js, _, _ = req(P["tlshub"], "GET", "/api/overview")
    ups = [c["up"] for c in (js or {}).get("cards", [])]
    check("the Money hub checks the apps' /health over HTTPS", s == 200 and len(ups) == 6 and all(ups), str(ups))
    hub_env = dict(os.environ, BROKER_URL=f"https://127.0.0.1:{P['broker']}", PORT="13198", APP_TOKEN=APP_TOKEN,
                   BROKER_CA=os.path.join(CERTS, "ca.crt"),
                   INSTRUCTIONS_INTERNAL_URL=f"https://127.0.0.1:{P['tlsapp']}",
                   DISBURSEMENTS_INTERNAL_URL=f"http://127.0.0.1:{P['disbursements']}",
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
    check("the web apps tell browsers to use only HTTPS (HSTS), subdomains too",
          hsts.startswith("max-age=") and "includeSubDomains" in hsts, repr(hsts))

    # A web app told to use HTTPS without a CA won't start.
    e = dict(os.environ, BROKER_URL=f"https://127.0.0.1:{P['broker']}", PORT="13199", APP_TOKEN=APP_TOKEN)
    e.pop("BROKER_CA", None)
    out = subprocess.run([os.path.join(BIN, "instruction-app" + EXE)], env=e, capture_output=True, text=True,
                         timeout=30)
    check("an app with an https Broker URL but no BROKER_CA refuses to start",
          out.returncode != 0 and "BROKER_CA" in (out.stdout + out.stderr), (out.stdout + out.stderr)[-200:])


def audit_tests(R):
    start("Sign-ins and the audit log")
    # Changes made through the web apps are recorded with who made them.
    def pay(auth, ref, d=R["Jane Doe"], c=R["Acme Supplies"]):
        return req(P["instructions"], "POST", "/api/transfers", headers={"authorization": auth},
                   body={"amount": "2.50", "currency": "USD", "debtor_account": d,
                         "creditor_account": c, "reference": ref})[0]
    # bob pays only between his own accounts.
    _, bob_acc, _, _ = broker("POST", "/v1/bank-accounts", {"name": "Bob Audit", "owner": "bob",
                              "details": {"kind": "deposit", "account_type": "checking"}}, user="alice")
    _, bob_ext, _, _ = broker("POST", "/v1/external-accounts", {"name": "Bob Elsewhere", "details": {
        "kind": "us_bank", "routing_number": "021000021", "account_number": "5500550055",
        "account_type": "checking"}}, user="bob")
    s1 = pay(WEB_AUTH, "audit-alice")
    s2 = pay(BOB_AUTH, "audit-bob", bob_acc["account_ref"], bob_ext["account_ref"])
    rows = psql("SELECT actor || '|' || via || '|' || action || '|' || target || '|' || detail FROM audit_log "
                "WHERE action = 'instruction.create' ORDER BY id DESC LIMIT 2").splitlines()
    check("a payment made in the web app is logged with who made it",
          s1 == 200 and s2 == 200 and len(rows) == 2 and rows[1].startswith("alice|web apps|instruction.create|instruction ")
          and rows[0].startswith("bob|web apps|instruction.create|"), f"{s1} {s2} {rows}")
    check("... and what was done: kind, amount, and the accounts by reference",
          "USD" in rows[0] and bob_acc["account_ref"] in rows[0], rows[0] if rows else "")
    # Everything in the earlier tests was logged too: one row per change.
    for label, table, action in (("instruction", "payment_instructions", "instruction.create"),
                                 ("account", "account_refs", "account.open")):
        made, logged = psql(f"SELECT (SELECT count(*) FROM {table}) || ' ' || "
                            f"(SELECT count(*) FROM audit_log WHERE action = '{action}')").split()
        check(f"every {label} created has its audit row ({made})", made == logged, f"{made} vs {logged}")
    s = psql("SELECT count(*) FROM audit_log WHERE action = 'settlement.written' AND actor = 'alice' "
             "AND via = 'settlement'")
    check("files written in the Settlement app are logged as alice's", s.isdigit() and int(s) > 0, s)

    # The Broker refuses a change that doesn't say who it's for.
    b = {"amount_minor": 100, "currency": "USD", "debtor_account": R["Jane Doe"],
         "creditor_account": R["Acme Supplies"], "reference": "nobody"}
    before = psql("SELECT count(*) FROM payment_instructions")
    s, js, _, _ = broker("POST", "/v1/payments", b, user=None)
    check("a change without the person's identity token is refused (400)",
          s == 400 and "identity token" in str(js), f"{s} {js}")
    s, _, _, _ = broker("POST", "/v1/payments", b, user=None, headers={"x-acting-user": "not a name"})
    check("... and so is one naming someone the old way, garbled or not (400)", s == 400, str(s))
    check("... and neither was created", psql("SELECT count(*) FROM payment_instructions") == before)
    s, js, _, _ = broker("GET", "/v1/transactions?limit=1", user=None)
    check("... and so is a read: what may be seen depends on who's asking (400)", s == 400, str(s))

    # The Money hub's Activity page.
    s, js, _, _ = req(P["money"], "GET", "/api/activity")
    rows = (js or {}).get("rows", [])
    check("the hub's Activity page lists changes and who made them",
          s == 200 and any(r["action"] == "instruction.create" for r in rows)
          and {"alice", "bob"} <= {r["actor"] for r in rows}, str(s))
    s, js, _, _ = req(P["money"], "GET", "/api/activity?actor=bob")
    check("... and can show one person's", s == 200 and js["rows"] and {r["actor"] for r in js["rows"]} == {"bob"},
          str(s))
    s, js, _, _ = broker("GET", "/audit?limit=5", auth=True)
    check("only the web apps may read the log (the Settlement token gets 403)", s == 403, str(s))

    global R_GLOBAL
    R_GLOBAL = R
    users_tests()


GOOD_ID = re.compile(r"R-[0-9a-f]{16}")


def log_of(name):
    """A service's log so far, without colours."""
    with open(os.path.join(WORK, f"{name}.log"), encoding="utf-8", errors="replace") as f:
        return re.sub(r"\x1b\[[0-9;]*m", "", f.read())


def request_id_tests(R):
    start("Request IDs: one per browser request, through every service")
    b = P["bank"]
    mark = psql("SELECT coalesce(max(id), 0) FROM audit_log")

    def transfer(port, path, ref, headers=None):
        body = {"amount": "1.25", "currency": "USD", "debtor_account": R["Jane Doe"],
                "creditor_account": R["Acme Supplies"], "reference": ref,
                "idempotency_key": str(uuid.uuid4())}
        s, js, _, _ = req(port, "POST", path, body=body, exact=port == b,
                          headers=dict({"sec-fetch-site": "same-origin"}, **(headers or {})))
        return s, (js or {}).get("id"), LAST_HEADERS.get("x-request-id", "")

    def row_id(iid):
        return psql(f"SELECT coalesce(request_id, 'NULL') FROM audit_log "
                    f"WHERE action = 'instruction.create' AND target = 'instruction {iid}'")

    # The Bank makes its own, whatever the browser says.
    s, _, _, _ = req(b, "GET", "/money/api/app", headers={"x-request-id": "R-chosen-by-the-browser"})
    rid = LAST_HEADERS.get("x-request-id", "")
    check("every answer through the Bank names its request (X-Request-Id)",
          s == 200 and GOOD_ID.fullmatch(rid), f"{s} {rid!r}")
    check("... one the Bank made, not the one the browser sent", rid != "R-chosen-by-the-browser", rid)
    req(b, "GET", "/money/api/app")
    check("... and a new one each time", LAST_HEADERS.get("x-request-id") not in ("", rid))

    # A change made through the Bank: the same ID at the component, the Broker and the log.
    s, iid, rid = transfer(b, "/money/transfers/api/transfers", "request id via bank")
    check("a transfer through the Bank is made, with its request ID", s == 200 and iid and GOOD_ID.fullmatch(rid),
          f"{s} {iid} {rid!r}")
    check("... and its audit row keeps that ID", row_id(iid) == rid, f"{row_id(iid)} vs {rid}")
    broker_log = log_of("broker")
    check("... which names the Broker's log lines for it",
          re.search(rf"request_id={re.escape(rid)}.*audit.*instruction {iid}\b", broker_log) is not None, rid)
    s, js, _, _ = req(P["money"], "GET", "/api/activity")
    mine = [r for r in (js or {}).get("rows", []) if r["target"] == f"instruction {iid}"]
    check("the Activity page shows it with the change",
          s == 200 and mine and mine[0]["request_id"] == rid, str(mine))

    # Behind the Bank, a component keeps a well-formed ID and replaces anything else.
    s, iid, got = transfer(P["instructions"], "/api/transfers", "request id kept",
                           headers={"x-request-id": "R-regress.direct_01"})
    check("a component keeps the ID the Bank sent", s == 200 and got == "R-regress.direct_01", f"{s} {got!r}")
    check("... and it reaches the audit row", row_id(iid) == "R-regress.direct_01", row_id(iid))
    for bad in ("not ok!", "short", "x" * 65, "<b>R-12345678</b>"):
        s, iid, got = transfer(P["instructions"], "/api/transfers", "request id replaced",
                               headers={"x-request-id": bad})
        check(f"an ID that isn't one ({bad[:12]!r}) is replaced with a new one",
              s == 200 and GOOD_ID.fullmatch(got) and row_id(iid) == got, f"{s} {got!r} {row_id(iid)}")
    s, _, _, _ = broker("GET", "/v1/transactions?limit=1", headers={"x-request-id": "R-straight-to-broker"})
    check("the Broker answers with the caller's ID too",
          s == 200 and LAST_HEADERS.get("x-request-id") == "R-straight-to-broker", str(LAST_HEADERS.get("x-request-id")))

    # Error pages give it as a reference to quote.
    s, _, page, _ = req(b, "GET", "/money/no-such-page")
    rid = LAST_HEADERS.get("x-request-id", "")
    check("the Bank's error page gives the request ID as a reference",
          s == 404 and GOOD_ID.fullmatch(rid) and f"Reference: <code>{rid}</code>" in page, f"{s} {rid!r}")

    # Every change made over HTTP since: an ID on each row (the column checks its form).
    n = psql(f"SELECT count(*) FROM audit_log WHERE id > {mark} AND request_id IS NULL")
    check("every audit row made by a request has its ID", n == "0", n)
    try:
        psql("INSERT INTO audit_log (actor, via, action, target, request_id) "
             "VALUES ('alice', 'web apps', 'x.test', 'nothing', 'bad id')")
        refused = False
    except RuntimeError:
        refused = True
    check("... and the database refuses one that isn't well-formed", refused)

    # The Settlement app's background rounds name theirs, so a round's calls go together.
    ids = psql("SELECT request_id FROM audit_log WHERE actor = 'settlement-app' "
               "AND request_id IS NOT NULL GROUP BY request_id ORDER BY max(id) DESC LIMIT 20").split()
    nulls = psql("SELECT count(*) FROM audit_log WHERE actor = 'settlement-app' AND request_id IS NULL")
    settlement_log = log_of("settlement")
    check("the correspondent's results (a Settlement round) are logged with the round's ID",
          ids and nulls == "0" and any(f"round{{request_id={i}}}" in settlement_log for i in ids),
          f"{ids} nulls={nulls}")


def relaunch(name, **changes):
    """Stop a service and start it again with some settings changed (None removes one)."""
    exe, env = LAUNCHED[name]
    env = dict(env)
    for k, v in changes.items():
        if v is None:
            env.pop(k, None)
        else:
            env[k] = v
    LAUNCHED[name] = (exe, env)
    restart(name)


def stopped(name, seconds=30):
    """Whether a service's process has ended (it refused to start) within `seconds`."""
    p = next(p for n, p, _ in procs if n == name)
    try:
        p.wait(timeout=seconds)
        return True
    except subprocess.TimeoutExpired:
        return False


def seal_key_id(public_b64):
    return hashlib.sha256(base64.b64decode(public_b64)).digest()[:8].hex()


def binding_key_id(key_b64):
    """A binding key's id, as the Broker logs it (sealing::Binder::key_id_hex)."""
    return hmac.new(base64.b64decode(key_b64), b"payment-system/binding-key-id/v1",
                    hashlib.sha256).hexdigest()[:16]


def fingerprint_key_id(key_b64):
    return hmac.new(base64.b64decode(key_b64), b"payment-system/fingerprint-key-id/v1",
                    hashlib.sha256).digest()[:8].hex()


SEALED_NUMBERS = ("SELECT number_sealed AS n FROM bank_accounts UNION ALL SELECT number_sealed FROM external_accounts "
                  "UNION ALL SELECT number_sealed FROM billing_accounts "
                  "UNION ALL SELECT number_sealed FROM billers WHERE number_sealed IS NOT NULL")
FINGERPRINTS = ("SELECT fingerprint AS f FROM bank_accounts UNION ALL SELECT fingerprint FROM external_accounts "
                "UNION ALL SELECT book_fingerprint FROM external_accounts WHERE book_fingerprint IS NOT NULL "
                "UNION ALL SELECT fingerprint FROM billing_accounts "
                "UNION ALL SELECT fingerprint FROM billers WHERE fingerprint IS NOT NULL")


def rotation_tests(R, outbox):
    global SEAL_PRIVATE_KEY
    start("Key rotation: new seal, fingerprint and binding keys")
    broker_env, settle_env = LAUNCHED["broker"][1], LAUNCHED["settlement"][1]
    old_public, old_fp, old_private = (broker_env["SEAL_PUBLIC_KEY"], broker_env["FINGERPRINT_KEY"],
                                       settle_env["SEAL_PRIVATE_KEY"])
    old_binding = os.environ["BINDING_KEY"]
    old_seal_id, old_fp_id = seal_key_id(old_public), fingerprint_key_id(old_fp)
    check("before: the Broker records the fingerprint key it was started with",
          psql("SELECT active FROM fingerprint_key") == old_fp_id, old_fp_id)
    s, js, _, _ = broker("GET", "/settlement/rotation", auth=True, user=None)
    check("... and nothing waits for a rotation",
          s == 200 and js["items"] == [] and js["fingerprint_active"] == js["fingerprint_key"] == old_fp_id
          and js["seal_key"] == old_seal_id, f"{s} {str(js)[:200]}")
    s, _, _, _ = broker("GET", "/settlement/rotation")
    check("... a list only the Settlement app may have (the web apps' token: 403)", s == 403, str(s))

    # `keygen --rotate` makes the new keys and carries the current ones as *_OLD.
    out = subprocess.run([os.path.join(BIN, "settlement-app" + EXE), "keygen", "--rotate"], capture_output=True,
                         text=True, env={**os.environ, "SEAL_PRIVATE_KEY": old_private, "FINGERPRINT_KEY": old_fp})
    new = {}
    for line in out.stdout.splitlines():
        if "=" in line and not line.startswith("#"):
            k, v = line.strip().split("=", 1)
            new.setdefault(k, v)
    check("`keygen --rotate` prints new keys, with the current ones as *_OLD",
          out.returncode == 0 and new.get("SEAL_PRIVATE_KEY_OLD") == old_private
          and new.get("FINGERPRINT_KEY_OLD") == old_fp and new.get("FINGERPRINT_KEY") not in (None, old_fp)
          and new.get("SEAL_PUBLIC_KEY") not in (None, old_public)
          and new.get("BINDING_KEY_OLD") == old_binding and new.get("BINDING_KEY") not in (None, old_binding),
          out.stderr[-200:])
    out = subprocess.run([os.path.join(BIN, "settlement-app" + EXE), "keygen", "--rotate"], capture_output=True,
                         text=True, env={k: v for k, v in os.environ.items()
                                         if k not in ("SEAL_PRIVATE_KEY", "FINGERPRINT_KEY")})
    check("... and refuses without the current keys", out.returncode != 0 and "needs the current" in out.stderr,
          out.stderr[-200:])
    new_seal_id, new_fp_id = seal_key_id(new["SEAL_PUBLIC_KEY"]), fingerprint_key_id(new["FINGERPRINT_KEY"])
    new_bind_id = binding_key_id(new["BINDING_KEY"])

    old_fps = psql(f"SELECT string_agg(encode(f, 'hex'), ',') FROM ({FINGERPRINTS}) s").split(",")
    # A payee, to be added again later (a duplicate); and the book payee from earlier.
    payee = {"kind": "us_bank", "routing_number": "021000021", "account_number": "8800880088",
             "account_type": "checking"}
    s, rot_payee, _, _ = broker("POST", "/v1/external-accounts", {"name": "Rotation Payee", "details": payee})
    check("(a payee from before the rotation)", s == 201, str(s))
    sealed_before = psql(f"SELECT count(*) FROM ({SEALED_NUMBERS}) s")
    bob_dep = psql("SELECT account_ref FROM bank_accounts WHERE name = 'Bob Book'")
    sam_payee = psql("SELECT account_ref FROM external_accounts WHERE name = 'Sam at this Bank' AND status <> 'closed'")

    # A Broker given a fingerprint key that isn't the one the data uses refuses to start.
    relaunch("broker", FINGERPRINT_KEY=new["FINGERPRINT_KEY"])
    check("a Broker given a new FINGERPRINT_KEY without the old one doesn't start",
          stopped("broker") and f"made with fingerprint key {old_fp_id}" in log_of("broker"))

    # 1. The Broker: the new public key, the new fingerprint key, and the old one.
    relaunch("broker", SEAL_PUBLIC_KEY=new["SEAL_PUBLIC_KEY"], FINGERPRINT_KEY=new["FINGERPRINT_KEY"],
             FINGERPRINT_KEY_OLD=old_fp, BINDING_KEY=new["BINDING_KEY"], BINDING_KEY_OLD=old_binding)
    check("the Broker starts with the new keys and FINGERPRINT_KEY_OLD", wait_up(P["broker"]))
    # Bindings move to the new key at start-up, each one only if it checks with the old.
    not_new = psql("SELECT (SELECT count(*) FROM party_bindings "
                   f"WHERE encode(substring(binding from 1 for 8), 'hex') <> '{new_bind_id}') + "
                   "(SELECT count(*) FROM payment_instructions WHERE binding IS NOT NULL "
                   f"AND encode(substring(binding from 1 for 8), 'hex') <> '{new_bind_id}')")
    check("... and binds every account and instruction again with the new BINDING_KEY",
          not_new == "0" and "bindings made again with the new BINDING_KEY" in log_of("broker")
          and "check with no key held" not in log_of("broker"), not_new)
    s, js, _, _ = broker("GET", "/settlement/rotation", auth=True, user=None)
    check("... and lists every sealed number, the fingerprints moving from the old key to the new",
          s == 200 and js["seal_key"] == new_seal_id and js["fingerprint_active"] == old_fp_id
          and js["fingerprint_key"] == new_fp_id and str(len(js["items"])) == sealed_before
          and all(i["reseal"] for i in js["items"]), f"{s} {len(js.get('items', []))} vs {sealed_before}")
    check("... and an account's identity prefixes, never its number",
          all(i["prefixes"] for i in js["items"]) and "8800880088" not in json.dumps(js))
    s, _, text, _ = broker("POST", "/v1/external-accounts", {"name": "Rotation Payee again", "details": payee})
    check("meanwhile, duplicates are still found (fingerprints still use the old key)",
          s == 409 and rot_payee["account_ref"] in text, f"{s} {text[:160]}")
    s, mid, _, _ = broker("POST", "/v1/external-accounts", {"name": "Sam mid-rotation", "details": {
        "kind": "us_bank", "routing_number": BANK_ROUTING, "account_number": ISSUED.get("sam saver", "0"),
        "account_type": "checking"}})
    s2, js, text, _ = broker("POST", "/v1/instructions", {"amount_minor": 100, "currency": "USD",
                             "debtor_account": R["Jane Doe"], "creditor_account": mid.get("account_ref"),
                             "reference": "mid-rotation"})
    check("... and a payee at this Bank added meanwhile is paid by book",
          s == 201 and s2 == 201 and js["rail"] == "book", f"{s} {s2} {text[:160]}")
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview")
    check("the Settlement page (still on the old key) says the Broker seals with the new one",
          s == 200 and js["key_mismatch"] and not js["rotation"], f"{s} {str(js)[:200]}")

    # 2. The Settlement app: the new private key and both fingerprint keys, with the old ones.
    out = subprocess.run([os.path.join(BIN, "settlement-app" + EXE)], capture_output=True, text=True, timeout=30,
                         env={**os.environ, "SEAL_PRIVATE_KEY": new["SEAL_PRIVATE_KEY"],
                              "FINGERPRINT_KEY": new["FINGERPRINT_KEY"]})
    check("a Settlement app given FINGERPRINT_KEY without FINGERPRINT_KEY_OLD doesn't start",
          out.returncode != 0 and "FINGERPRINT_KEY_OLD" in out.stderr, out.stderr[-200:])
    relaunch("settlement", SEAL_PRIVATE_KEY=new["SEAL_PRIVATE_KEY"], SEAL_PRIVATE_KEY_OLD=old_private,
             FINGERPRINT_KEY=new["FINGERPRINT_KEY"], FINGERPRINT_KEY_OLD=old_fp,
             BINDING_KEY=new["BINDING_KEY"], BINDING_KEY_OLD=old_binding)
    check("the Settlement app starts with the new keys and the old ones", wait_up(P["settlement"]))
    done = False
    for _ in range(60):
        s, js, _, _ = broker("GET", "/settlement/rotation", auth=True, user=None)
        if s == 200 and not js["items"] and js["fingerprint_active"] == js["fingerprint_key"]:
            done = True
            break
        time.sleep(0.5)
    check("it moves everything to the new keys by itself, at start-up", done,
          " | ".join(l for l in log_of("settlement").splitlines() if "rotation" in l)[-1500:])
    check("... the stored fingerprints now use the new key",
          psql("SELECT active FROM fingerprint_key") == new_fp_id)
    left = psql(f"SELECT count(*) FROM ({SEALED_NUMBERS}) s "
                f"WHERE encode(substring(n from 2 for 8), 'hex') <> '{new_seal_id}'")
    check("... every sealed number is sealed with the new key", left == "0", left)
    still = psql(f"SELECT count(*) FROM ({FINGERPRINTS}) s WHERE encode(f, 'hex') = ANY('{{{','.join(old_fps)}}}')")
    check("... and no fingerprint is one made with the old key", still == "0", still)
    check("... in one audit row, as the Settlement app's",
          psql("SELECT count(*) FROM audit_log WHERE action = 'keys.rotate' AND actor = 'settlement-app' "
               f"AND detail LIKE '%sealed with key {new_seal_id}%' AND detail LIKE '%from key {old_fp_id} to {new_fp_id}%'")
          == "1")
    check("... and logged", "key rotation: moved to the current keys" in log_of("settlement"))
    s, _, text, _ = broker("POST", "/v1/external-accounts", {"name": "Rotation Payee again", "details": payee})
    check("after it, the same payee is still a duplicate", s == 409 and rot_payee["account_ref"] in text,
          f"{s} {text[:160]}")
    for name, debtor, creditor, user in (("from before", bob_dep, sam_payee, "bob"),
                                         ("added meanwhile", R["Jane Doe"], mid.get("account_ref"), "regress-bot")):
        s, js, text, _ = broker("POST", "/v1/instructions", {"amount_minor": 100, "currency": "USD",
                                "debtor_account": debtor, "creditor_account": creditor,
                                "reference": "after rotation"}, user=user)
        check(f"... and a payee at this Bank {name} is still paid by book", s == 201 and js["rail"] == "book",
              f"{s} {text[:160]}")
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview")
    check("the Settlement page says it's finished and the old keys may go",
          s == 200 and not js["key_mismatch"] and "finished" in (js["rotation"] or ""), f"{s} {str(js)[:200]}")

    # The outbox's files: sealed again with the new key when it's tidied (at start-up).
    files = [os.path.join(d, f) for d, _, fs in os.walk(outbox) for f in fs if f.endswith(".sealed")]
    SEAL_PRIVATE_KEY = new["SEAL_PRIVATE_KEY"]
    opened = []
    for f in files:
        try:
            open_sealed(f)
            opened.append(f)
        except RuntimeError:
            pass
    check(f"every file in the outbox ({len(files)}) opens with the new key alone",
          files and len(opened) == len(files), f"{len(opened)} of {len(files)}")
    check("... each logged as sealed again", "sealed a file again with the current key" in log_of("settlement"))

    # 3. The old keys go.
    relaunch("broker", FINGERPRINT_KEY_OLD=None, BINDING_KEY_OLD=None)
    check("the Broker starts without FINGERPRINT_KEY_OLD", wait_up(P["broker"]))
    relaunch("settlement", SEAL_PRIVATE_KEY_OLD=None, FINGERPRINT_KEY=None, FINGERPRINT_KEY_OLD=None,
             BINDING_KEY_OLD=None)
    check("... and the Settlement app without the old keys", wait_up(P["settlement"]))
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview")
    check("... whose page says nothing more about keys", s == 200 and not js["key_mismatch"] and not js["rotation"],
          f"{s} {str(js)[:200]}")
    s, js, _, _ = broker("POST", "/v1/payments", {"amount_minor": 1_234, "currency": "USD",
                         "debtor_account": R["Jane Doe"], "creditor_account": rot_payee["account_ref"],
                         "reference": "after rotation"})
    s2, q = write_file("ach")
    path, text = outbox_file(outbox, "ach", int(q["written"])) if q.get("written") else (None, "")
    check("an ACH file is written after the rotation, its numbers opened with the new key",
          s == 201 and s2 == 303 and "8800880088" in text, f"{s} {s2} {q}")
    check("... and its bindings checked with the new binding key alone",
          q.get("written") and "binding" not in json.dumps(q), str(q))
    # Anything launched from here on gets the new binding key, like the Broker has.
    os.environ["BINDING_KEY"] = new["BINDING_KEY"]


def fingerprint_recovery_tests(R):
    """A fingerprint key lost for good: the Broker starts only when FINGERPRINT_KEY_LOST
    names it, and an admin's `settlement-app recover-fingerprints` makes every fingerprint
    again from the sealed numbers."""
    start("Recovering a lost fingerprint key")
    lost = LAUNCHED["broker"][1]["FINGERPRINT_KEY"]
    lost_id = fingerprint_key_id(lost)
    check("before: the stored fingerprints use the Broker's key",
          psql("SELECT active FROM fingerprint_key") == lost_id, lost_id)
    out = subprocess.run([os.path.join(BIN, "settlement-app" + EXE), "keygen"], capture_output=True, text=True)
    new = next(l.split("=", 1)[1].strip() for l in out.stdout.splitlines() if l.startswith("FINGERPRINT_KEY="))
    new_id = fingerprint_key_id(new)
    payee = {"kind": "us_bank", "routing_number": "021000021", "account_number": "7700770077",
             "account_type": "checking"}
    s, before, _, _ = broker("POST", "/v1/external-accounts", {"name": "Recovery Payee", "details": payee})
    check("(a payee from before the key was lost)", s == 201, str(s))
    old_fps = psql(f"SELECT string_agg(encode(f, 'hex'), ',') FROM ({FINGERPRINTS}) s").split(",")
    count = psql(f"SELECT count(*) FROM ({FINGERPRINTS}) s")

    relaunch("broker", FINGERPRINT_KEY=new)
    check("a Broker given another FINGERPRINT_KEY, the old one lost, doesn't start",
          stopped("broker") and f"FINGERPRINT_KEY_LOST={lost_id}" in log_of("broker"))
    relaunch("broker", FINGERPRINT_KEY_LOST="00" * 8)
    check("... nor with FINGERPRINT_KEY_LOST naming some other key", stopped("broker"))
    relaunch("broker", FINGERPRINT_KEY_LOST=lost_id)
    check("with FINGERPRINT_KEY_LOST naming the active key, it starts",
          wait_up(P["broker"]) and "the fingerprint key is lost" in log_of("broker"))
    s, _, text, _ = broker("POST", "/v1/external-accounts", {"name": "Recovery Payee again", "details": payee})
    check("... but adds no account meanwhile (503: nothing can be checked for duplicates)",
          s == 503 and "recover-fingerprints" in text, f"{s} {text[:160]}")
    s, js, _, _ = broker("GET", "/settlement/rotation", auth=True, user=None)
    check("... and lists every fingerprint to recover, each with one identity",
          s == 200 and js["recover"] and js["fingerprint_active"] == lost_id and js["fingerprint_key"] == new_id
          and js["items"] and all(len(i["prefixes"]) == 1 for i in js["items"])
          and "7700770077" not in json.dumps(js), f"{s} {str(js)[:200]}")
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview")
    check("the Settlement page says the key is lost and how to recover",
          s == 200 and "recover-fingerprints" in (js["rotation"] or ""), f"{s} {str(js)[:200]}")
    time.sleep(1)
    check("... and the Settlement app doesn't recover them by itself",
          psql("SELECT active FROM fingerprint_key") == lost_id)

    cmd = lambda **env: subprocess.run(
        [os.path.join(BIN, "settlement-app" + EXE), "recover-fingerprints"], capture_output=True, text=True,
        timeout=60, env={k: v for k, v in {**os.environ, **LAUNCHED["settlement"][1], **env}.items() if v is not None})
    out = cmd(FINGERPRINT_KEY=None)
    check("`recover-fingerprints` needs the Broker's FINGERPRINT_KEY",
          out.returncode != 0 and "needs FINGERPRINT_KEY" in out.stderr, out.stderr[-200:])
    out = cmd(FINGERPRINT_KEY=lost)
    check("... and refuses any other", out.returncode != 0 and "give this command the Broker's" in out.stderr,
          out.stderr[-200:])
    out = cmd(FINGERPRINT_KEY=new)
    check("with it, every fingerprint is made again", out.returncode == 0 and "made again" in out.stdout,
          (out.stdout + out.stderr)[-300:])
    check("... the stored fingerprints now use the new key", psql("SELECT active FROM fingerprint_key") == new_id)
    still = psql(f"SELECT count(*) FROM ({FINGERPRINTS}) s WHERE encode(f, 'hex') = ANY('{{{','.join(old_fps)}}}')")
    check("... none is one made with the lost key, and none went missing",
          still == "0" and psql(f"SELECT count(*) FROM ({FINGERPRINTS}) s") == count, f"{still} {count}")
    check("... in one audit row (keys.recover)",
          psql("SELECT count(*) FROM audit_log WHERE action = 'keys.recover' AND actor = 'settlement-app' "
               f"AND detail LIKE '%key {lost_id} was lost%'") == "1")
    out = cmd(FINGERPRINT_KEY=new)
    check("running it again: nothing to recover", out.returncode != 0 and "nothing to recover" in out.stderr,
          out.stderr[-200:])

    relaunch("broker", FINGERPRINT_KEY_LOST=None)
    check("the Broker starts without FINGERPRINT_KEY_LOST", wait_up(P["broker"]))
    s, _, text, _ = broker("POST", "/v1/external-accounts", {"name": "Recovery Payee again", "details": payee})
    check("after it, the same payee is still a duplicate", s == 409 and before["account_ref"] in text,
          f"{s} {text[:160]}")
    bob_dep = psql("SELECT account_ref FROM bank_accounts WHERE name = 'Bob Book'")
    sam = psql("SELECT account_ref FROM external_accounts WHERE name = 'Sam at this Bank' AND status <> 'closed'")
    s, js, text, _ = broker("POST", "/v1/instructions", {"amount_minor": 100, "currency": "USD",
                            "debtor_account": bob_dep, "creditor_account": sam,
                            "reference": "after recovery"}, user="bob")
    check("... and a payee at this Bank is still paid by book", s == 201 and js["rail"] == "book",
          f"{s} {text[:160]}")


def token_overlap_tests():
    """Changing a shared token: whoever checks it accepts the old one too (`*_OLD`) until
    every caller has the new one. Everything is put back as it was afterwards."""
    start("Rotating tokens: the old one is accepted alongside the new")
    new_app, new_settle = secrets.token_urlsafe(32), secrets.token_urlsafe(32)
    corr = lambda t: {"authorization": f"Bearer {t}"}

    # The Broker: APP_TOKEN and SETTLEMENT_TOKEN.
    relaunch("broker", APP_TOKEN=new_app, APP_TOKEN_OLD=APP_TOKEN)
    check("the Broker starts with a new APP_TOKEN and the old one as APP_TOKEN_OLD", wait_up(P["broker"]))
    check("... and says the old one is still accepted", "APP_TOKEN_OLD" in log_of("broker"))
    for name, t in (("the old token (the web apps, not yet changed)", APP_TOKEN), ("the new one", new_app)):
        s, _, _, _ = broker("GET", "/v1/bank-accounts?limit=1", token=t)
        check(f"... {name} is accepted", s == 200, str(s))
    s, js, _, _ = req(P["instructions"], "GET", "/api/transfers")
    check("... so a web app still on the old token works throughout", s == 200, str(s))
    s, _, _, _ = broker("GET", "/v1/bank-accounts?limit=1", token=secrets.token_urlsafe(32))
    check("... and any other token isn't (401)", s == 401, str(s))
    s, _, _, _ = broker("GET", "/settlement", token=APP_TOKEN)
    check("... and the old web apps' token is still only theirs (no /settlement: 403)", s == 403, str(s))

    relaunch("broker", APP_TOKEN=new_app, APP_TOKEN_OLD=TOKEN)
    check("a Broker whose APP_TOKEN_OLD is the Settlement app's token doesn't start",
          stopped("broker") and "must be different" in log_of("broker"))
    relaunch("broker", APP_TOKEN=APP_TOKEN, APP_TOKEN_OLD=APP_TOKEN)
    check("... nor one whose APP_TOKEN_OLD is its APP_TOKEN",
          stopped("broker") and "APP_TOKEN_OLD is the same as APP_TOKEN" in log_of("broker"))

    relaunch("broker", APP_TOKEN_OLD=None, SETTLEMENT_TOKEN=new_settle, SETTLEMENT_TOKEN_OLD=TOKEN)
    check("the Broker starts with a new SETTLEMENT_TOKEN and SETTLEMENT_TOKEN_OLD", wait_up(P["broker"]))
    for name, t in (("old", TOKEN), ("new", new_settle)):
        s, _, _, _ = broker("GET", "/settlement", token=t, user=None)
        check(f"... the {name} Settlement token is accepted", s == 200, str(s))
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview")
    check("... and the Settlement app, still on the old one, works", s == 200, str(s))

    # Once every caller has the new one, *_OLD goes: the old token is refused.
    relaunch("broker", APP_TOKEN=new_app, SETTLEMENT_TOKEN=new_settle, SETTLEMENT_TOKEN_OLD=None)
    check("the Broker starts with only the new tokens", wait_up(P["broker"]))
    s, _, _, _ = broker("GET", "/v1/bank-accounts?limit=1", token=APP_TOKEN)
    check("... and the old APP_TOKEN is refused (401)", s == 401, str(s))
    s, _, _, _ = broker("GET", "/settlement", token=TOKEN, user=None)
    check("... and so is the old SETTLEMENT_TOKEN", s == 401, str(s))
    s, _, _, _ = broker("GET", "/v1/bank-accounts?limit=1", token=new_app)
    check("... the new one works", s == 200, str(s))
    relaunch("broker", APP_TOKEN=APP_TOKEN, SETTLEMENT_TOKEN=TOKEN)
    check("(the Broker back on the tokens the web apps have)", wait_up(P["broker"]))

    # Identity: SESSION_CHECK_TOKEN, sent by the Bank and every component.
    old_check, new_check = IKEYS["SESSION_CHECK_TOKEN"], secrets.token_urlsafe(32)
    session = session_for("alice", USER_PW["alice"])
    validate = lambda t: ident("POST", "/internal/sessions/validate", body={"session": session},
                               headers={"authorization": f"Bearer {t}"})[0]
    relaunch("identity", SESSION_CHECK_TOKEN=new_check, SESSION_CHECK_TOKEN_OLD=old_check)
    check("Identity starts with a new SESSION_CHECK_TOKEN and the old one",
          wait_up(P["identity"]) and "SESSION_CHECK_TOKEN_OLD" in log_of("identity"))
    check("... it checks sessions for callers with either", [validate(old_check), validate(new_check)] == [200, 200])
    s, _, _, _ = req(P["instructions"], "GET", "/api/transfers")
    check("... so components on the old token still let people in", s == 200, str(s))
    relaunch("identity", SESSION_CHECK_TOKEN_OLD=None)
    check("... and without SESSION_CHECK_TOKEN_OLD, only the new one",
          wait_up(P["identity"]) and [validate(old_check), validate(new_check)] == [401, 200])

    # The correspondent (here, the mock): CORRESPONDENT_TOKEN.
    new_corr = secrets.token_urlsafe(32)
    relaunch("correspondent", CORRESPONDENT_TOKEN=new_corr, CORRESPONDENT_TOKEN_OLD=CORRESPONDENT_TOKEN)
    check("the mock correspondent starts with a new token and the old one", wait_up(P["correspondent"]))
    got = [req(P["correspondent"], "GET", "/rates", headers=corr(t))[0] for t in (CORRESPONDENT_TOKEN, new_corr)]
    check("... and takes calls with either", got == [200, 200], str(got))
    relaunch("correspondent", CORRESPONDENT_TOKEN_OLD=None)
    up = wait_up(P["correspondent"])
    got = [req(P["correspondent"], "GET", "/rates", headers=corr(t))[0] for t in (CORRESPONDENT_TOKEN, new_corr)]
    check("... and without CORRESPONDENT_TOKEN_OLD, only the new one",
          up and got == [401, 200], str(got))

    # As it was, for the areas after this one.
    relaunch("correspondent", CORRESPONDENT_TOKEN=CORRESPONDENT_TOKEN)
    relaunch("identity", SESSION_CHECK_TOKEN=old_check)
    up = [wait_up(P[n]) for n in ("correspondent", "identity")]
    s, _, _, _ = req(P["instructions"], "GET", "/api/transfers")
    check("(everything back on the tokens it started with)", all(up) and s == 200, f"{up} {s}")


PRODUCTS_MIGRATION = "20261219000000_deposit_products.sql"


def deposit_product_tests(R):
    """Deposit products: a catalog admins keep, terms that are versioned (never changed
    once written), and every deposit on one version until an admin moves it."""
    start("Deposit products: catalog, versions, opening and moving")
    P_ = "/v1/deposit-products"

    def products(user="regress-bot", query=""):
        return broker("GET", P_ + query, user=user)

    def by_name(js, name):
        return next((p for p in js or [] if p.get("name") == name), None)

    # What every database starts with.
    s, js, text, _ = products()
    basic_c, basic_s = by_name(js, "Basic Checking"), by_name(js, "Basic Savings")
    check("everyone sees the active products: Basic Checking and Basic Savings to start",
          s == 200 and basic_c and basic_s and basic_c["kind"] == "checking" and basic_s["kind"] == "savings",
          f"{s} {text[:200]}")
    neutral = {"apy_bps": 0, "monthly_fee_minor": 0, "fee_waiver_balance_minor": None, "min_opening_minor": 0,
               "overdraft_limit_minor": 0, "monthly_withdrawal_limit": None}
    check("... v1, on neutral terms (no interest, fee, minimum, overdraft or limit)",
          basic_c and basic_c["current"]["version"] == 1
          and all(basic_c["current"].get(k) == v for k, v in neutral.items()), str(basic_c)[:300])
    check("... a user sees no version history and no account counts",
          basic_c and "versions" not in basic_c and "open_accounts" not in basic_c["current"], str(basic_c)[:200])
    s, js, text, _ = products(user="alice")
    a_basic = by_name(js, "Basic Checking")
    check("an admin sees every version, with how many open deposits are on it",
          s == 200 and a_basic and len(a_basic["versions"]) == 1
          and a_basic["versions"][0]["open_accounts"] >= 2, str(a_basic)[:300])
    s, js, text, _ = broker("GET", "/v1/bank-accounts?limit=200", user="alice")
    jane = next((a for a in js or [] if a["account_ref"] == R["Jane Doe"]), None)
    sam = next((a for a in js or [] if a["account_ref"] == R["Sam Saver"]), None)
    card = next((a for a in js or [] if a["account_ref"] == R["Carla Card"]), None)
    check("a deposit opened with just its type is on that type's default product",
          jane and jane.get("product", {}).get("name") == "Basic Checking" and jane["product"]["version"] == 1
          and sam and sam.get("product", {}).get("name") == "Basic Savings", f"{jane and jane.get('product')}")
    check("... and a card has none", card and "product" not in card, str(card)[:200])

    # Adding a product.
    hy = {"name": "Regress High-Yield Savings", "kind": "savings",
          "terms": {"apy_bps": 425, "min_opening_minor": 10_000, "monthly_withdrawal_limit": 6}}
    s, _, text, _ = broker("POST", P_, hy)
    check("a user can't add a product (403)", s == 403, f"{s} {text[:160]}")
    s, prod, text, _ = broker("POST", P_, hy, user="alice")
    check("an admin adds one: v1 with its terms, the rest neutral",
          s == 201 and prod["current"]["version"] == 1 and prod["current"]["apy_bps"] == 425
          and prod["current"]["monthly_withdrawal_limit"] == 6 and prod["current"]["monthly_fee_minor"] == 0
          and prod["status"] == "active" and prod["created_by"] == "alice", f"{s} {text[:300]}")
    if s != 201:
        return
    pid = prod["id"]
    s, _, text, _ = broker("POST", P_, dict(hy, name="  Regress High-Yield Savings "), user="alice")
    check("... a second one with the same name is refused (409)", s == 409 and "already" in text, f"{s} {text[:160]}")
    for label, body, contains in (
            ("an overdraft on savings", dict(hy, name="X1", terms={"overdraft_limit_minor": 100}), "only checking"),
            ("a withdrawal limit on checking", dict(hy, name="X2", kind="checking"), "only savings"),
            ("a fee waiver without a fee", dict(hy, name="X3", terms={"fee_waiver_balance_minor": 100}), "waiver"),
            ("an APY over 20%", dict(hy, name="X4", terms={"apy_bps": 2001}), "APY"),
            ("a fee over 100.00", dict(hy, name="X5", terms={"monthly_fee_minor": 10_001}), "fee"),
            ("no name", dict(hy, name="  "), "name"),
            ("a term it doesn't know", dict(hy, name="X6", terms={"apr_bps": 5}), "apr_bps"),
            ("a kind it doesn't know", dict(hy, name="X7", kind="business"), "")):
        s, _, text, _ = broker("POST", P_, body, user="alice")
        check(f"... {label} is refused (400)", s == 400 and contains in text, f"{s} {text[:160]}")

    # Opening on it.
    def open_on(name, details):
        # Its minimum opening deposit, in cash (funding_tests checks the other ways).
        if "product_id" in details and "opening_deposit" not in details:
            details = dict(details, opening_deposit={"source": "cash", "amount_minor": 10_000})
        return open_bank(name, dict({"kind": "deposit"}, **details))
    s, first, text, _ = open_on("Paula Product", {"product_id": pid})
    got = {k: (first.get("product") or {}).get(k) for k in ("product_id", "name", "version_id", "version",
                                                            "apy_bps", "monthly_withdrawal_limit")} if s == 201 else {}
    check("a deposit opens on a product by id: its version and its kind as the account type",
          s == 201 and got == {"product_id": pid, "name": hy["name"], "version_id": prod["current"]["id"],
                               "version": 1, "apy_bps": 425, "monthly_withdrawal_limit": 6}
          and first["details"]["account_type"] == "savings", f"{s} {text[:300]}")
    s, _, text, _ = open_on("X", {"product_id": pid, "account_type": "checking"})
    check("... a product and a type that disagree are refused (400)",
          s == 400 and "savings product, not checking" in text, f"{s} {text[:160]}")
    s, _, text, _ = open_on("X", {"product_id": 999_999})
    check("... and a product that doesn't exist (400)", s == 400 and "doesn't exist" in text, f"{s} {text[:160]}")
    s, _, text, _ = open_on("X", {})
    check("... and neither a product nor a type (400)", s == 400 and "product_id" in text, f"{s} {text[:160]}")
    a = psql(f"SELECT detail FROM audit_log WHERE action = 'account.open' "
             f"AND target = 'account {first['account_ref']}'")
    check("the audit log says what it was opened on", f"on {hy['name']} v1" in a, a)

    # New terms: a new version, for new deposits only.
    v2_terms = dict(hy["terms"], apy_bps=450)
    s, _, text, _ = broker("POST", f"{P_}/{pid}/versions", {"terms": v2_terms})
    check("a user can't change the terms (403)", s == 403, f"{s} {text[:160]}")
    s, prod2, text, _ = broker("POST", f"{P_}/{pid}/versions", {"terms": v2_terms}, user="alice")
    check("an admin's new terms are v2, and current",
          s == 201 and prod2["current"]["version"] == 2 and prod2["current"]["apy_bps"] == 450
          and [v["version"] for v in prod2["versions"]] == [2, 1]
          and prod2["versions"][1]["apy_bps"] == 425, f"{s} {text[:300]}")
    v1_id, v2_id = prod["current"]["id"], (prod2 or {}).get("current", {}).get("id")
    s, _, text, _ = broker("POST", f"{P_}/{pid}/versions", {"terms": v2_terms}, user="alice")
    check("... the same terms again are refused (409)", s == 409 and "already the terms of" in text,
          f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", f"{P_}/{pid}/versions", {"terms": {"overdraft_limit_minor": 1}}, user="alice")
    check("... and terms that don't suit its kind (400)", s == 400 and "only checking" in text, f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", f"{P_}/999999/versions", {"terms": v2_terms}, user="alice")
    check("... and a product that doesn't exist is 404", s == 404, f"{s} {text[:160]}")
    s, again, _, _ = broker("GET", acct_path(first), user="alice")
    check("a deposit already open keeps v1", again.get("product", {}).get("version") == 1, str(again)[:200])
    s, second, text, _ = open_on("Quentin Product", {"product_id": pid})
    check("... and a new one gets v2", s == 201 and second["product"]["version"] == 2, f"{s} {text[:200]}")
    s, js, _, _ = broker("GET", f"{P_}/{pid}", user="alice")
    counts = {v["version"]: v["open_accounts"] for v in (js or {}).get("versions", [])}
    check("an admin sees one open deposit on each version", counts == {2: 1, 1: 1}, str(counts))

    # Moving a deposit.
    move = lambda acct, vid, user="alice": broker("PUT", f"/v1/bank-accounts/{acct['id']}/product",
                                                  {"version_id": vid}, user=user)
    s, _, text, _ = move(first, v2_id, user="regress-bot")
    check("a user can't move a deposit (403)", s == 403, f"{s} {text[:160]}")
    s, moved, text, _ = move(first, v2_id)
    check("an admin moves it to v2", s == 200 and moved["product"]["version"] == 2, f"{s} {text[:200]}")
    a = psql(f"SELECT detail FROM audit_log WHERE action = 'account.product' "
             f"AND target = 'account {first['account_ref']}'")
    check("... logged: from which version to which", a == f"from {hy['name']} v1 to {hy['name']} v2", a)
    s, _, text, _ = move(first, v2_id)
    check("... again is refused (409)", s == 409 and "already on that version" in text, f"{s} {text[:160]}")
    s, back, text, _ = move(first, v1_id)
    check("... and back to v1 is allowed", s == 200 and back["product"]["version"] == 1, f"{s} {text[:160]}")
    s, onto_basic, text, _ = move(first, basic_s["current"]["id"])
    check("... and to another savings product", s == 200 and onto_basic["product"]["name"] == "Basic Savings",
          f"{s} {text[:160]}")
    s, _, text, _ = move(first, basic_c["current"]["id"])
    check("... but not to a checking one (400)", s == 400 and "is a checking product" in text, f"{s} {text[:160]}")
    s, _, text, _ = move(card, basic_c["current"]["id"])
    check("... and a card has no product to move (400)", s == 400 and "only deposits" in text, f"{s} {text[:160]}")
    s, _, text, _ = move(first, 999_999)
    check("... nor to a version that doesn't exist (400)", s == 400, f"{s} {text[:160]}")
    s, _, text, _ = broker("PUT", "/v1/bank-accounts/999999/product", {"version_id": v1_id}, user="alice")
    check("... and an account that doesn't exist is 404", s == 404, f"{s} {text[:160]}")
    move(first, v1_id)

    # Retiring it.
    s, _, text, _ = broker("PATCH", f"{P_}/{pid}", {"status": "retired"})
    check("a user can't retire a product (403)", s == 403, f"{s} {text[:160]}")
    s, js, text, _ = broker("PATCH", f"{P_}/{pid}", {"status": "retired"}, user="alice")
    check("an admin retires it", s == 200 and js["status"] == "retired", f"{s} {text[:160]}")
    s, _, text, _ = broker("PATCH", f"{P_}/{pid}", {"status": "retired"}, user="alice")
    check("... again is refused (409)", s == 409 and "already retired" in text, f"{s} {text[:160]}")
    s, js, _, _ = products()
    check("... users no longer see it", s == 200 and not by_name(js, hy["name"]), str([p["name"] for p in js or []]))
    s, _, _, _ = broker("GET", f"{P_}/{pid}")
    check("... nor fetch it (404)", s == 404, str(s))
    s, js, _, _ = products(user="alice", query="?status=retired")
    check("... admins still list it, with ?status=retired",
          s == 200 and [p["name"] for p in js] == [hy["name"]], str([p["name"] for p in js or []]))
    s, _, text, _ = open_on("X", {"product_id": pid})
    check("... new deposits can't open on it (409)", s == 409 and "retired" in text, f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", f"{P_}/{pid}/versions", {"terms": hy["terms"]}, user="alice")
    check("... nor can it get new terms (409)", s == 409 and "retired" in text, f"{s} {text[:160]}")
    s, _, text, _ = move(second, v1_id)
    check("... nor can deposits move to it (409)", s == 409 and "retired" in text, f"{s} {text[:160]}")
    s, js, _, _ = broker("GET", acct_path(first), user="alice")
    check("... but deposits on it keep it", js.get("product", {}).get("product_id") == pid, str(js)[:200])
    s, js, text, _ = broker("PATCH", f"{P_}/{pid}", {"status": "active"}, user="alice")
    check("... and it can be offered again", s == 200 and js["status"] == "active", f"{s} {text[:160]}")

    # The default for a type is its oldest active product.
    broker("PATCH", f"{P_}/{basic_s['id']}", {"status": "retired"}, user="alice")
    try:
        s, js, text, _ = open_on("Default Dora", {"account_type": "savings", "opening_deposit": {
            "source": "cash", "amount_minor": 10_000}})
        check("with Basic Savings retired, a savings deposit opened by type gets the next one",
              s == 201 and js["product"]["name"] == hy["name"], f"{s} {text[:200]}")
    finally:
        broker("PATCH", f"{P_}/{basic_s['id']}", {"status": "active"}, user="alice")

    # What the database holds to, whoever writes to it.
    for label, sql, contains in (
            ("a savings version with an overdraft",
             f"INSERT INTO deposit_product_versions (product_id, version, apy_bps, monthly_fee_minor, "
             f"min_opening_minor, overdraft_limit_minor, created_by) VALUES ({pid}, 9, 0, 0, 0, 100, 'x')",
             "only checking"),
            ("a deposit with no product",
             f"UPDATE bank_accounts SET product_version_id = NULL WHERE id = {first['id']}", "deposit_product"),
            ("a savings deposit on a checking product",
             f"UPDATE bank_accounts SET product_version_id = {basic_c['current']['id']} WHERE id = {first['id']}",
             "its product isn't"),
            ("a card on a product",
             f"UPDATE bank_accounts SET product_version_id = {v1_id} WHERE id = {card['id']}", "deposit_product")):
        try:
            psql(sql)
            check(f"the database refuses {label}", False, "accepted")
        except RuntimeError as e:
            check(f"the database refuses {label}", contains in str(e), str(e)[:160])

    # Existing deposits move to the Basic products when the migration runs.
    db = "products_migration"
    psql(f"DROP DATABASE IF EXISTS {db}")
    psql(f"CREATE DATABASE {db}")
    files = sorted(f for f in os.listdir(MIGRATIONS) if f.endswith(".sql"))
    for f in files[:files.index(PRODUCTS_MIGRATION)]:
        psql_in(db, stdin=open(os.path.join(MIGRATIONS, f), encoding="utf-8").read())
    for n, (kind, typ, card_cols) in enumerate((("deposit", "checking", None), ("deposit", "savings", None),
                                                ("credit_card", None, "500000, 1, 2030"))):
        ref = f"ACC-9000000{n}"
        psql_in(db, f"INSERT INTO account_refs (account_ref, family) VALUES ('{ref}', 'bank');"
                    f"INSERT INTO bank_accounts (account_ref, name, kind, routing_number, account_type, "
                    f"credit_limit_minor, card_exp_month, card_exp_year, number_sealed, number_masked, "
                    f"fingerprint, owner) VALUES ('{ref}', 'Old {n}', '{kind}', '123456789', "
                    f"{repr(typ) if typ else 'NULL'}, {card_cols or 'NULL, NULL, NULL'}, "
                    f"decode(repeat('00', 48), 'hex'), 'XXXXXX000{n}', decode(repeat('0{n}', 32), 'hex'), 'regress-bot')")
    psql_in(db, stdin=open(os.path.join(MIGRATIONS, PRODUCTS_MIGRATION), encoding="utf-8").read())
    got = psql_in(db, "SELECT a.account_ref || ':' || COALESCE(p.name, '-') FROM bank_accounts a "
                      "LEFT JOIN deposit_product_versions v ON v.id = a.product_version_id "
                      "LEFT JOIN deposit_products p ON p.id = v.product_id ORDER BY a.account_ref").splitlines()
    check("the migration puts each existing deposit on the Basic product of its type, and no card on one",
          got == ["ACC-90000000:Basic Checking", "ACC-90000001:Basic Savings", "ACC-90000002:-"], str(got))
    n = psql_in(db, "SELECT count(*) FROM audit_log WHERE action = 'account.product' AND actor = 'migration'")
    check("... and logs each one", n == "2", n)
    psql(f"DROP DATABASE {db}")


def first_weekday_of_next_month(d):
    nxt = (d.replace(day=1) + datetime.timedelta(days=32)).replace(day=1)
    while nxt.weekday() >= 5:
        nxt += datetime.timedelta(days=1)
    return nxt


def web_product_tests(b, am, bob_h, nonce):
    """Deposit products as the frontend reads and writes them: the catalog, an admin's
    product and versions, a deposit opened on one with its opening deposit, moved, and
    the product retired and offered again."""
    pa = "/accounts/api/products"
    s, js, _, _ = req(b, "GET", "/accounts/api/app")
    check("Account Management's header links to Products",
          s == 200 and {"label": "Products", "href": "/accounts/products"} in js["nav"], f"{s} {js}")
    s, js, _, _ = req(b, "GET", am, headers=bob_h)
    names = [p["name"] for p in (js or {}).get("products", [])]
    check(f"GET {am}: the products a deposit opens on come with it",
          s == 200 and "Basic Checking" in names and "Basic Savings" in names, f"{s} {names}")
    rows = [r for r in js.get("rows", []) if r["product"]]
    check("... each deposit with its product, version and terms; a user moves none",
          rows and all(re.fullmatch(r".+ v\d+", r["product"]) and "APY" in r["terms"] and r["version_id"]
                       and not r["can_move"] for r in rows), str(rows)[:300])
    s, js, _, _ = req(b, "GET", pa, headers=bob_h)
    check(f"GET {pa} as bob: the active products, without versions",
          s == 200 and js["admin"] is False and js["rows"]
          and all(p["status"] == "active" and p["versions"] == [] and p["current"]["summary"] for p in js["rows"]),
          f"{s} {str(js)[:300]}")
    form = {"apy": "2.50", "monthly_fee": "", "fee_waiver": "", "min_opening": "10", "overdraft": "",
            "withdrawals": "3"}
    name = f"API Savings {nonce}"
    s, js, _, _ = req(b, "POST", pa, body={"name": name, "kind": "savings", **form}, headers=bob_h)
    check("... and can't add one", s in (400, 403) and "admin" in js["message"].lower(), f"{s} {js}")
    s, js, _, _ = req(b, "POST", pa, body={"name": name, "kind": "savings", **form, "apy": "lots"})
    check("... an APY that isn't a number: a 400 that says so", s == 400 and "apy" in js["message"].lower(),
          f"{s} {js}")
    s, js, _, _ = req(b, "POST", pa, body={"name": name, "kind": "savings", **form})
    pid = (js or {}).get("id")
    check(f"POST {pa} as alice: added, with its terms in words",
          s == 200 and pid and js["message"] == f"{name} added: 2.50% APY · no monthly fee · opens with 10.00 · "
                                                "3 withdrawals a month.", f"{s} {js}")
    if not pid:
        return
    s, js, _, _ = req(b, "POST", f"{pa}/{pid}/versions", body={**form, "overdraft": "50"})
    check("... new terms with an overdraft on savings: a 400 that says why",
          s == 400 and "overdraft" in js["message"].lower(), f"{s} {js}")
    s, js, _, _ = req(b, "POST", f"{pa}/{pid}/versions", body={**form, "apy": "3%"})
    check("... new terms: v2, and deposits already open keep theirs",
          s == 200 and js["message"].startswith(f"{name} v2 added"), f"{s} {js}")
    s, js, _, _ = req(b, "GET", pa)
    mine = next((p for p in (js or {}).get("rows", []) if p["id"] == pid), None)
    check("... alice's catalog: every version, newest first, with what it was given and its accounts",
          mine and [v["version"] for v in mine["versions"]] == [2, 1] and mine["current"]["apy"] == "3.00%"
          and mine["current"]["form"]["apy"] == "3.00" and mine["current"]["form"]["withdrawals"] == "3"
          and mine["versions"][1]["open_accounts"] == "0", str(mine)[:400])
    v1 = mine["versions"][1]["id"] if mine else ""
    opening = {"kind": "deposit", "name": "API Product Deposit", "account_type": "", "product_id": pid,
               "opening_source": "cash", "credit_limit": "", "owner": "bob"}
    s, js, _, _ = req(b, "POST", am, body={**opening, "opening_amount": "5"})
    check("... a deposit on it with too little to open: a 400 naming the minimum",
          s == 400 and "at least 10.00" in js["message"], f"{s} {js}")
    s, js, _, _ = req(b, "POST", am, body={**opening, "opening_amount": "5", "opening_source": "somewhere"})
    check("... from somewhere that isn't an account: a 400", s == 400, f"{s} {js}")
    s, js, _, _ = req(b, "POST", am, body={**opening, "opening_amount": "12.00"})
    acc = (js or {}).get("id")
    check("... 12.00 cash: opened on v2, active at once",
          s == 200 and acc and re.fullmatch(rf"Account ACC-\d+ on {name} v2 opened\.", js["message"]), f"{s} {js}")
    if acc:
        s, js, _, _ = req(b, "GET", f"{am}/{acc}")
        check("... its statement names the product and its terms, and the cash is in it",
              s == 200 and js["account"]["product"] == f"{name} v2" and "3.00% APY" in js["account"]["terms"]
              and js["account"]["status"] == "active" and js["account"]["balance"] == "12.00", f"{s} {str(js)[:300]}")
        basic = next((p for p in req(b, "GET", pa)[1]["rows"] if p["name"] == "Basic Checking"), None)
        s, js, _, _ = req(b, "POST", f"{am}/{acc}/product", body={"version_id": basic["current"]["id"]})
        check("... moved to a checking product: a 400", s == 400, f"{s} {js}")
        s, js, _, _ = req(b, "POST", f"{am}/{acc}/product", body={"version_id": v1}, headers=bob_h)
        check("... bob can't move it", s in (400, 403), f"{s} {js}")
        s, js, _, _ = req(b, "POST", f"{am}/{acc}/product", body={"version_id": v1})
        check("... alice moves it to v1: it says so",
              s == 200 and js["message"].endswith(f" is now on {name} v1."), f"{s} {js}")
        s, js, _, _ = req(b, "GET", am + "?status=active")
        row = next((r for r in (js or {}).get("rows", []) if r["id"] == acc), None)
        check("... the list shows it on v1, movable by alice",
              row and row["product"] == f"{name} v1" and row["version_id"] == v1 and row["can_move"], str(row))
    s, js, _, _ = req(b, "POST", f"{pa}/{pid}/status", body={"status": "retired"})
    check("... the product retired: those on it keep it",
          s == 200 and js["message"].startswith(f"{name} is retired"), f"{s} {js}")
    s, js, _, _ = req(b, "GET", am)
    check("... and it's no longer offered to open on", s == 200 and pid not in [p["id"] for p in js["products"]],
          str([p["name"] for p in (js or {}).get("products", [])]))
    s, js, _, _ = req(b, "GET", pa + "?status=retired")
    check(f"GET {pa}?status=retired: it's there", s == 200 and js["filter"] == "retired"
          and pid in [p["id"] for p in js["rows"]], f"{s} {str(js)[:200]}")
    s, js, _, _ = req(b, "POST", f"{pa}/{pid}/status", body={"status": "active"})
    check("... offered again", s == 200 and js["message"] == f"{name} is offered again.", f"{s} {js}")
    s, js, _, _ = req(b, "POST", f"{pa}/{pid}/status", body={"status": "gone"})
    check("... a status that isn't one: a 400", s == 400, f"{s} {js}")


def deposit_funding_tests(R):
    """Opening deposits (cash now, or a transfer that funds a pending deposit when it's
    posted), overdrafts, and savings withdrawal limits."""
    global FUND_NEW_DEPOSITS
    start("Deposit products: opening deposits, overdrafts and withdrawal limits")
    P_ = "/v1/deposit-products"

    def add(name, kind, terms):
        s, js, text, _ = broker("POST", P_, {"name": name, "kind": kind, "terms": terms}, user="alice")
        assert s == 201, f"adding {name}: {s} {text}"
        return js

    def acct(a):
        return broker("GET", acct_path(a), user="alice")[1]

    def cancel(iid, user="alice"):
        """Cancel pending transfer `iid` as whoever made it (an opening deposit: the admin)."""
        not_sent_yet(iid)
        return broker("POST", f"/v1/transfers/{iid}/cancel", user=user)

    def opening(a):
        """The instruction made to fund deposit `a`."""
        iid = psql(f"SELECT id FROM payment_instructions WHERE creditor_account = '{a['account_ref']}' "
                   f"AND reference = 'opening deposit'")
        return broker("GET", f"/v1/transactions/{iid}", user="alice")[1] if iid else {}

    plus = add("Regress Plus Checking", "checking", {"min_opening_minor": 10_000, "overdraft_limit_minor": 50_000})
    saver = add("Regress Limited Savings", "savings", {"monthly_withdrawal_limit": 2})
    FUND_NEW_DEPOSITS = False
    try:
        def open_on(name, product, deposit=None, owner="regress-bot"):
            details = {"kind": "deposit", "product_id": product["id"]}
            if deposit:
                details["opening_deposit"] = deposit
            return broker("POST", "/v1/bank-accounts", {"name": name, "details": details, "owner": owner},
                          user="alice")

        # A product with a minimum needs an opening deposit of at least that.
        s, _, text, _ = open_on("Xfund", plus)
        check("a product with a minimum refuses a deposit without an opening deposit (400)",
              s == 400 and "needs an opening deposit of at least 100.00 USD" in text, f"{s} {text[:200]}")
        s, _, text, _ = open_on("Xfund", plus, {"source": "cash", "amount_minor": 9_999})
        check("... and one below the minimum (400)", s == 400 and "at least 100.00" in text, f"{s} {text[:200]}")
        for label, dep, contains in (
                ("a bill as the source", {"source": "BIL-00001001", "amount_minor": 10_000}, "cash"),
                ("no amount", {"source": "cash", "amount_minor": 0}, "between"),
                ("a source that doesn't exist", {"source": "ACC-99999999", "amount_minor": 10_000}, "doesn't exist"),
                ("someone else's account", {"source": R["Jane Doe"], "amount_minor": 10_000}, "own accounts"),
                ("a credit card", {"source": R["Carla Card"], "amount_minor": 10_000}, "comes from a deposit")):
            owner = "bob" if label == "someone else's account" else "regress-bot"
            s, _, text, _ = open_on("Xfund", plus, dep, owner=owner)
            check(f"... {label} as its opening deposit is refused (400)", s == 400 and contains in text,
                  f"{s} {text[:200]}")
        n = psql("SELECT count(*) FROM bank_accounts WHERE name = 'Xfund'")
        check("... and nothing refused was opened", n == "0", n)

        # Cash: posted as it opens.
        s, cashed, text, _ = open_on("Cass Cash", plus, {"source": "cash", "amount_minor": 10_000})
        check("cash: it opens active with the money in it",
              s == 201 and cashed["status"] == "active" and cashed["balance_minor"] == 10_000, f"{s} {text[:300]}")
        a = psql(f"SELECT detail FROM audit_log WHERE action = 'ledger.cash_deposit' "
                 f"AND target = 'account {cashed['account_ref']}'") if s == 201 else ""
        check("... logged as its opening deposit", a == "100.00 USD paid in: opening deposit", a)
        check("... and it may spend its balance plus its overdraft (100.00 + 500.00)",
              s == 201 and cashed["product"]["overdraft_limit_minor"] == 50_000, str(cashed.get("product")))

        # A transfer from the owner's own deposit: pending until it's posted.
        s, booked, text, _ = open_on("Bea Booked", plus, {"source": R["Jane Doe"], "amount_minor": 20_000})
        check("from the owner's deposit: it opens pending funding, at 0.00",
              s == 201 and booked["status"] == "pending_funding" and booked["balance_minor"] == 0, f"{s} {text[:300]}")
        if s != 201:
            return
        fund = opening(booked)
        check("... with a transfer into it, by book, pending, made by the admin who opened it",
              fund.get("kind") == "transfer" and fund.get("rail") == "book" and fund.get("status") == "pending"
              and fund.get("amount_minor") == 20_000 and fund.get("debtor_account") == R["Jane Doe"]
              and fund.get("submitted_by") == "alice", str(fund)[:300])
        s, _, text, _ = instr("payment", 100, "USD", booked["account_ref"], R["Jane Doe"], "too soon")
        check("a pending deposit can't pay anything out (400)",
              s == 400 and "waiting for its opening deposit" in text, f"{s} {text[:200]}")
        s, _, text, _ = acct_status(booked, "active")
        check("... nobody makes it active by hand (409)", s == 409, f"{s} {text[:160]}")
        s, _, text, _ = acct_status(booked, "frozen")
        check("... nor freezes it (409)", s == 409, f"{s} {text[:160]}")
        s, _, text, _ = acct_status(booked, "closed")
        check("... nor closes it while its opening deposit is on its way (409)",
              s == 409 and "pending" in text, f"{s} {text[:160]}")
        s, js, _, _ = broker("GET", "/v1/bank-accounts?status=pending_funding", user="alice")
        check("... and it's listed under ?status=pending_funding",
              s == 200 and booked["account_ref"] in [x["account_ref"] for x in js], str(s))
        books_due(fund["id"])
        a = acct(booked)
        check("once the transfer is posted, it's active with the money in it",
              a["status"] == "active" and a["balance_minor"] == 20_000, json.dumps(a)[:300])
        a = psql(f"SELECT actor || ': ' || detail FROM audit_log WHERE action = 'account.status' "
                 f"AND target = 'account {booked['account_ref']}'")
        check("... the Broker logged it", a == "broker: now active: its opening deposit (at least 100.00 USD) arrived", a)

        # A transfer from the owner's US bank account: an ACH pull.
        s, pulled, text, _ = open_on("Paul Pulled", plus, {"source": R["Pat Payee"], "amount_minor": 15_000})
        fund = opening(pulled) if s == 201 else {}
        check("from the owner's US bank account: pending funding, with an ACH pull into it",
              s == 201 and pulled["status"] == "pending_funding" and fund.get("rail") == "ach"
              and fund.get("status") == "pending", f"{s} {text[:200]} {str(fund)[:200]}")
        if fund:
            cancel(fund["id"])
            a = acct(pulled)
            check("... if the pull is cancelled, it stays pending", a["status"] == "pending_funding", a["status"])
            s, js, text, _ = broker("POST", f"/v1/bank-accounts/{pulled['id']}/deposits",
                                    {"amount_minor": 9_000, "memo": "part"}, user="alice")
            check("... cash below the minimum leaves it pending",
                  s == 200 and js["status"] == "pending_funding", f"{s} {text[:200]}")
            s, js, text, _ = broker("POST", f"/v1/bank-accounts/{pulled['id']}/deposits",
                                    {"amount_minor": 1_000, "memo": "rest"}, user="alice")
            check("... and once it reaches the minimum, it's active", s == 200 and js["status"] == "active",
                  f"{s} {text[:200]}")

        s, empty, text, _ = open_on("Ellie Empty", plus, {"source": R["Jane Doe"], "amount_minor": 10_000})
        if s == 201:
            cancel(opening(empty)["id"])
            s, js, text, _ = acct_status(empty, "closed")
            check("a pending deposit with nothing on its way and nothing in it can be closed",
                  s == 200 and js["status"] == "closed", f"{s} {text[:160]}")

        # No minimum: a transfer funds it, but it's active from the start.
        s, basic, text, _ = open_bank("Nina NoMin", {"kind": "deposit", "account_type": "checking",
                                                     "opening_deposit": {"source": R["Jane Doe"],
                                                                         "amount_minor": 500}})
        check("with no minimum, a deposit opened with a transfer is active at once",
              s == 201 and basic["status"] == "active" and opening(basic).get("status") == "pending",
              f"{s} {text[:200]}")

        # Overdraft: a checking product's limit counts towards what it may spend.
        s, od, text, _ = open_on("Olly Overdraft", plus, {"source": "cash", "amount_minor": 10_000})
        s, t1, text, _ = instr("transfer", 55_000, "USD", od["account_ref"], cashed["account_ref"], "into overdraft")
        check("with 100.00 and a 500.00 overdraft, 550.00 goes",
              s == 201 and t1["status"] == "completed", f"{s} {text[:200]}")
        a = acct(od)
        check("... leaving it 450.00 overdrawn", a["balance_minor"] == -45_000, json.dumps(a)[:200])
        s, t2, text, _ = instr("transfer", 5_001, "USD", od["account_ref"], cashed["account_ref"], "past overdraft")
        check("... and 50.01 more is past its overdraft: failed on its date",
              s == 201 and t2["status"] == "failed" and "had 50.00 USD available" in (t2.get("failure_reason") or ""),
              f"{s} {text[:300]}")
        check("... and its available shows the overdraft left (50.00)",
              acct(od)["balance_minor"] - acct(od)["held_minor"] + 50_000 == 5_000, str(acct(od))[:200])
        s, _, text, _ = acct_status(od, "closed")
        check("... and while overdrawn it can't close (409)", s == 409 and "overdrawn" in text, f"{s} {text[:160]}")

        # Withdrawal limits: savings payments out, counted by their payment date's month.
        s, sv, text, _ = open_on("Sid Saver", saver, {"source": "cash", "amount_minor": 100_000})
        check("(a savings deposit allowing 2 payments out a month)",
              s == 201 and sv["product"]["monthly_withdrawal_limit"] == 2, f"{s} {text[:200]}")
        s2, sv2, _, _ = open_on("Sue Sender", saver, {"source": "cash", "amount_minor": 100_000})
        if s != 201 or s2 != 201:
            return

        def out(ref, date=None, frm=sv):
            body = {"amount_minor": 100, "currency": "USD", "debtor_account": frm["account_ref"],
                    "creditor_account": cashed["account_ref"], "reference": ref}
            if date:
                body["payment_date"] = date.isoformat()
            return broker("POST", "/v1/transfers", body)
        when = first_weekday_of_next_month(TODAY)
        s, w1, text, _ = out("w1", when)
        s, w2, text, _ = out("w2", when)
        check("two payments out in a month are fine", s == 201 and w1.get("id"), f"{s} {text[:200]}")
        s, _, text, _ = out("w3", when)
        check("... a third dated that month is refused (409)",
              s == 409 and "may make 2 payments out a month" in text and when.strftime("%B %Y") in text,
              f"{s} {text[:200]}")
        later = first_weekday_of_next_month(when)
        s, w3, text, _ = out("w3", later)
        check("... but one dated next month is fine", s == 201, f"{s} {text[:200]}")
        if s == 201:
            s, _, text, _ = broker("POST", f"/v1/transfers/{w3['id']}/change", {"payment_date": when.isoformat()})
            check("... and moving it into the full month is refused (409)",
                  s == 409 and "may make 2" in text, f"{s} {text[:200]}")
            cancel(w3["id"], user="regress-bot")
        # Checked again as it's sent: two made under a limit of 2, then the deposit moves to
        # a version allowing 1. (Posting re-dates each to today: both count in one month.)
        s, a1, _, _ = out("a1", later, frm=sv2)
        s, a2, _, _ = out("a2", later, frm=sv2)
        check("(two payments out made from another savings deposit, for one month)",
              a1.get("status") == "pending" and a2.get("status") == "pending", f"{a1} {a2}"[:200])
        s, v2, text, _ = broker("POST", f"{P_}/{saver['id']}/versions",
                                {"terms": {"monthly_withdrawal_limit": 1}}, user="alice")
        s, _, text, _ = broker("PUT", f"/v1/bank-accounts/{sv2['id']}/product",
                               {"version_id": v2["current"]["id"]}, user="alice")
        check("(it moves to a version allowing 1 a month)", s == 200, f"{s} {text[:160]}")
        s, _, text, _ = out("a3", later, frm=sv2)
        check("... a third that month is refused when made (409)",
              s == 409 and "may make 1 payment out a month" in text, f"{s} {text[:200]}")
        if a1.get("id") and a2.get("id"):
            books_due(a1["id"])
            books_due(a2["id"])
            st = psql(f"SELECT status || ':' || coalesce(failure_reason, '') FROM payment_instructions "
                      f"WHERE id IN ({a1['id']}, {a2['id']}) ORDER BY id").split("\n")
            check("... and of the two already made, the one over the new limit fails as it's sent",
                  st[0].startswith("completed") and st[1].startswith("failed:not sent:")
                  and "may make 1 payment out a month" in st[1], str(st))
    finally:
        FUND_NEW_DEPOSITS = True


def deposit_close_tests(R):
    """A deposit closes only once it holds nothing, and nothing is on its way from or into
    it: its money is never left in a closed account."""
    global FUND_NEW_DEPOSITS
    start("Accounts: closing a deposit that still holds money")
    FUND_NEW_DEPOSITS = False
    try:
        s, dep, text, _ = open_bank("Clara Closer", {"kind": "deposit", "account_type": "checking"})
        s2, od, _, _ = open_bank("Oscar Overdrawn", {"kind": "deposit", "account_type": "checking"})
    finally:
        FUND_NEW_DEPOSITS = True
    check("(a new deposit, at 0.00)", s == 201, f"{s} {text[:160]}")
    if s != 201:
        return
    ref = dep["account_ref"]
    s, _, text, _ = instr("payment", 2_500, "USD", R["Jane Doe"], ref, "fill it")
    check("(25.00 paid into it, on the book)", s == 201, f"{s} {text[:160]}")
    s, _, text, _ = acct_status(dep, "closed")
    check("closing it while it holds 25.00 is refused (409), saying how much",
          s == 409 and "still holds 25.00 USD" in text, f"{s} {text[:200]}")

    s, out, text, _ = instr("payment", 1_000, "USD", ref, R["Acme Supplies"], "on its way")
    check("(10.00 on its way out, pending)", s == 201 and out.get("status") == "pending", f"{s} {text[:160]}")
    s, _, text, _ = acct_status(dep, "closed")
    check("... and while an instruction from it is pending, refused naming it",
          s == 409 and "while 1 instruction from or into it is still pending" in text, f"{s} {text[:200]}")
    set_status(out.get("id"), "cancelled")

    s, _, text, _ = instr("payment", 2_500, "USD", ref, R["Jane Doe"], "empty it")
    check("(all 25.00 moved back out, on the book)", s == 201, f"{s} {text[:160]}")
    s, js, text, _ = acct_status(dep, "closed")
    check("at 0.00 with nothing in flight, it closes", s == 200 and js.get("status") == "closed", f"{s} {text[:160]}")
    s, _, text, _ = instr("payment", 100, "USD", R["Jane Doe"], ref, "too late")
    check("... and takes no more money", s in (400, 409), f"{s} {text[:160]}")

    # Overdrawn (only possible by hand here): refused too.
    if s2 == 201:
        psql("WITH e AS (INSERT INTO ledger_entries (kind, actor, memo) VALUES ('cash_deposit', 'regression', "
             "'overdraw') RETURNING id) INSERT INTO ledger_lines (entry_id, account, currency, amount_minor) "
             f"SELECT id, '{od['account_ref']}', 'USD', -700 FROM e UNION ALL SELECT id, 'GL:cash', 'USD', 700 FROM e")
        s, _, text, _ = acct_status(od, "closed")
        check("an overdrawn one is refused, saying by how much",
              s == 409 and "overdrawn by 7.00 USD" in text, f"{s} {text[:200]}")


def stuck_batch_tests(R):
    """A batch claimed by an outbox that's gone for good: an admin finishes it by hand on
    the Settlement batch page (released, or marked written), never by guessing abroad."""
    start("Settlement: finishing another outbox's batch by hand")
    gone = "O-00000000deadbeef"   # no Settlement app has this outbox

    def claim(rail, iid, stale=True):
        s, js, text, _ = broker("POST", "/settlement/batches", {"rail": rail, "outbox": gone}, auth=True)
        b = (js or {}).get("batch") or {}
        ok = s == 201 and [it["instruction"]["id"] for it in js.get("items", [])] == [iid]
        if ok and stale:
            psql(f"UPDATE settlement_batches SET updated_at = now() - interval '11 minutes' WHERE id = {b['id']}")
        return ok, b, f"{s} {text[:200]}"

    page = lambda bid: req(P["settlement"], "GET", f"/api/batches/{bid}")
    finish = lambda bid, **body: req(P["settlement"], "POST", f"/api/batches/{bid}/finish", body=body)

    # At home: checks, a rail nothing else is waiting on here (each claim takes only ours).
    s, sb, _, _ = add_biller("Stuck Check Co", "other", addr("4 Stall St", "Salem", "OR", "97301"))
    s, bill, _, _ = open_bill(sb["id"], "STUCK0042")
    PLAIN.add("STUCK0042")
    s, p1, text, _ = instr("bill_payment", 444, "USD", R["Jane Doe"], bill.get("account_ref"), "stuck, at home")
    ok, b1, why = claim("check", p1.get("id"))
    check("(a check batch claimed by an outbox that's gone, backdated)", ok, why)
    if not ok:
        return
    s, js, _, _ = page(b1["id"])
    f = js.get("finish") or {}
    check("its page offers release or written, once you've checked whether the file was sent",
          s == 200 and f.get("claimed_by") == gone and f.get("can_release") and f.get("can_write")
          and f.get("needs_confirm") and "isn't this app's" in f.get("note", ""), f"{s} {f}")
    s, js, text, _ = finish(b1["id"], action="release", reason="its pod is gone")
    check("... not without that check (400)", s == 400 and "Confirm you checked" in text, f"{s} {text[:160]}")
    s, js, text, _ = finish(b1["id"], action="release", reason="  ", confirmed=True)
    check("... nor without a reason", s == 400 and "Say why" in text, f"{s} {text[:160]}")
    s, js, text, _ = broker("POST", f"/settlement/batches/{b1['id']}/finish",
                            {"action": "release", "claimed_by": gone, "reason": "x"}, auth=True, user="bob")
    check("the Broker lets only an admin finish one by hand (bob: 403)", s == 403, f"{s} {text[:160]}")
    s, js, text, _ = finish(b1["id"], action="release", reason="its pod is gone", confirmed=True)
    check("alice releases it", s == 200 and "released by hand" in js.get("message", ""), f"{s} {text[:160]}")
    row = psql(f"SELECT status || '|' || by_hand || '|' || error FROM settlement_batches WHERE id = {b1['id']}")
    check("... released, by hand, with her reason", row == "released|true|released by hand: its pod is gone", row)
    s, ins, _, _ = broker("GET", f"/v1/transactions/{p1['id']}")
    check("... and its payment is pending again", ins.get("status") == "pending", str(ins.get("status")))
    audit = psql("SELECT actor || '|' || detail FROM audit_log WHERE action = 'settlement.finish_by_hand' "
                 f"AND target = 'batch {b1['id']}'")
    check("... in one audit row, as alice's, naming the outbox and why",
          audit.startswith("alice|released, 1 instructions back to pending, for outbox " + gone)
          and audit.endswith("its pod is gone"), audit)
    s, js, _, _ = page(b1["id"])
    check("... and its page offers nothing more", s == 200 and js.get("finish") is None, str(js.get("finish")))

    # Marked written: it was sent, so the bank's answers are recorded as usual.
    ok, b2, why = claim("check", p1.get("id"))
    check("(claimed again by the gone outbox)", ok, why)
    if ok:
        s, js, text, _ = finish(b2["id"], action="written", reason="sent by hand on Monday", confirmed=True)
        check("alice marks one written", s == 200 and "marked written" in js.get("message", ""), f"{s} {text[:160]}")
        row = psql("SELECT status || '|' || by_hand || '|' || (file_name IS NULL) || '|' || (file_sha256 IS NULL) "
                   f"FROM settlement_batches WHERE id = {b2['id']}")
        check("... written, by hand, with no file details (no one has them)", row == "written|true|true|true", row)
        s, _, text, _ = req(P["settlement"], "POST", f"/api/results/{p1['id']}", body={"status": "completed"})
        check("... and its payment takes a bank result", s == 200, f"{s} {text[:160]}")

    # Too fresh: its outbox may still be at work.
    s, p3, _, _ = instr("bill_payment", 555, "USD", R["Jane Doe"], bill.get("account_ref"), "stuck, fresh")
    ok, b3, why = claim("check", p3.get("id"), stale=False)
    check("(another, claimed just now)", ok, why)
    if ok:
        s, js, _, _ = page(b3["id"])
        f = js.get("finish") or {}
        check("one claimed just now can't be finished yet", not f.get("can_release") and not f.get("can_write")
              and "may still be at work" in f.get("note", ""), str(f))
        s, _, text, _ = broker("POST", f"/settlement/batches/{b3['id']}/finish",
                               {"action": "release", "claimed_by": gone, "reason": "x"}, auth=True, user="alice")
        check("... and the Broker refuses it too (409)", s == 409 and "minutes" in text, f"{s} {text[:160]}")
        s, _, text, _ = broker("POST", f"/settlement/batches/{b3['id']}/finish",
                               {"action": "release", "claimed_by": "O-0000000000000001", "reason": "x"},
                               auth=True, user="alice")
        check("... as it does one naming the wrong outbox", s == 409 and "isn't claimed by" in text, f"{s} {text[:160]}")
        psql(f"UPDATE settlement_batches SET updated_at = now() - interval '11 minutes' WHERE id = {b3['id']}")
        finish(b3["id"], action="release", reason="tidy up", confirmed=True)

    # Abroad: the correspondent is asked; it never got this one, so it can only be released.
    s, p4, text, _ = fx_instr("payment", 1_234, "EUR", R["Jane Doe"], R["Belgique SA"], "stuck, abroad")
    ok, b4, why = claim("sepa", p4.get("id"))
    check("(a SEPA batch claimed by the gone outbox)", ok, why)
    if ok:
        s, js, _, _ = page(b4["id"])
        f = js.get("finish") or {}
        check("abroad, the correspondent never got its file: release only, no tick needed",
              f.get("can_release") and not f.get("can_write") and not f.get("needs_confirm")
              and "never got a file" in f.get("note", ""), str(f))
        s, _, text, _ = finish(b4["id"], action="written", reason="I think it went")
        check("... so it can't be marked written (400)", s == 400 and "can't be marked written" in text,
              f"{s} {text[:160]}")
        s, _, text, _ = broker("POST", f"/settlement/batches/{b4['id']}/finish",
                               {"action": "written", "claimed_by": gone, "reason": "x"}, auth=True, user="alice")
        check("... and the Broker wants the correspondent's file for one abroad (400)",
              s == 400 and "goes to the correspondent" in text, f"{s} {text[:160]}")
        s, js, text, _ = finish(b4["id"], action="release", reason="never reached the correspondent")
        check("alice releases it", s == 200, f"{s} {text[:160]}")
    s, js, _, _ = req(P["correspondent"], "GET", "/files?prefix=sepa-",
                      headers={"authorization": f"Bearer {CORRESPONDENT_TOKEN}"})
    check("the correspondent lists its files by how their names start",
          s == 200 and js["files"] and all(x["file_name"].startswith("sepa-") for x in js["files"]), f"{s} {str(js)[:160]}")
    for iid in (p3.get("id"), p4.get("id")):
        if iid:
            set_status(iid, "cancelled")


R_GLOBAL = {}


def users_tests():
    start("Users across the Bank")
    carol_pw = secrets.token_urlsafe(18)
    s, h, text = ident("POST", "/identity/api/users", cookie=SESSION,
                       body={"name": "carol", "role": "user", "password": carol_pw, "confirm_password": carol_pw})
    check("an admin adds carol at Identity", s == 200 and "carol added." in text, f"{s} {text[:120]}")
    carol = session_for("carol", carol_pw)
    # Her own accounts, opened for her by an admin: she pays only from and to her own.
    _, c_acc, _, _ = broker("POST", "/v1/bank-accounts", {"name": "Carol Checking", "owner": "carol",
                                                         "details": {"kind": "deposit", "account_type": "checking"}},
                            user="alice")
    _, c_ext, _, _ = broker("POST", "/v1/external-accounts", {"name": "Carol Elsewhere", "owner": "carol", "details": {
        "kind": "us_bank", "routing_number": "021000021", "account_number": "4400440044", "account_type": "checking"}},
        user="alice")
    pay = {"amount": "3.00", "currency": "USD", "debtor_account": c_acc["account_ref"],
           "creditor_account": c_ext["account_ref"], "reference": "carol"}
    bank = lambda method, path, who, **kw: req(P["bank"], method, path, headers={"cookie": f"__Host-session={who}"}, **kw)
    codes = {path: bank("GET", path, carol)[0] for path in
             ("/", "/money", "/money/transfers", "/money/disbursements", "/money/bill-payments",
              "/accounts/external", "/accounts", "/identity/account")}
    check("carol signs in once and opens every function's page through the Bank", set(codes.values()) == {200},
          str(codes))
    moved = {path: bank("GET", path, carol)[:4:3] for path in
             ("/money/payments", "/money/instructions", "/money/instructions/?status=pending",
              "/money/payments/connectivity")}
    check("the old Payments and Instructions paths go to Funds Transfer (308)",
          all(r == (308, "/money/transfers") for r in moved.values()), str(moved))
    s = bank("GET", "/money/settlement/api/overview", carol)[0]
    check("... but Settlement works for the whole Bank: admins only (403)", s == 403, str(s))
    s, js, _, _ = bank("GET", "/accounts/api/accounts", carol)
    refs = [x["account_ref"] for x in (js or {}).get("rows", [])]
    check("... her Accounts page lists only hers, offering no freeze or close and no owners",
          s == 200 and c_acc["account_ref"] in refs and R_GLOBAL["Jane Doe"] not in refs and not js["admin"]
          and not any(x["can_freeze"] or x["can_close"] or x["head"] for x in js["rows"]), str(s))
    s, js, _, _ = bank("GET", "/accounts/api/accounts", SESSION)
    mine = next((x for x in (js or {}).get("rows", []) if x["account_ref"] == c_acc["account_ref"]), {})
    check("... while an admin's lists everyone's, with owners and the admin's actions",
          s == 200 and js["admin"] and mine.get("owner") == "carol" and mine.get("can_freeze"), str(s))
    check("... and the Broker keeps no users of its own", psql("SELECT to_regclass('public.users') IS NULL") == "t")
    s, js, _, _ = bank("POST", "/money/transfers/api/transfers", carol, body=pay)
    check("a payment carol makes is created: the Broker takes her name from Identity's token",
          s == 200 and js.get("id"), f"{s} {js}")
    row = psql("SELECT actor || '|' || via FROM audit_log WHERE action = 'instruction.create' ORDER BY id DESC LIMIT 1")
    check("... and logged as hers", row == "carol|web apps", row)
    if s == 200:
        set_status(int(js["id"]), "cancelled")
    s, _, _, _ = bank("GET", "/identity/api/users", carol)
    check("carol (role user) can't manage users (403)", s == 403, str(s))

    # The Broker and identity tokens.
    s, _, text = ident("POST", "/internal/sessions/validate", body={"session": carol},
                       headers={"authorization": f"Bearer {IKEYS['SESSION_CHECK_TOKEN']}"})
    token = json.loads(text)["token"] if s == 200 else ""
    b = {"amount_minor": 100, "currency": "USD", "debtor_account": c_acc["account_ref"],
         "creditor_account": c_ext["account_ref"], "reference": "token"}
    tampered = token[:-4] + ("AAAA" if not token.endswith("AAAA") else "BBBB")
    s, _, _, _ = broker("POST", "/v1/payments", b, user=None, headers={"x-identity-token": tampered})
    check("the Broker refuses a tampered identity token (401)", s == 401, str(s))
    s, _, _, _ = broker("POST", "/v1/payments", b, user=None, headers={"x-identity-token": "v4.public.nonsense"})
    check("... and a made-up one (401)", s == 401, str(s))
    s, js, _, _ = broker("POST", "/v1/payments", b, user=None, headers={"x-identity-token": token,
                                                                         "x-acting-user": "carol"})
    check("... and one that still sends the old X-Acting-User (400, saying so)",
          s == 400 and "X-Acting-User" in str(js), f"{s} {js}")
    s, js, _, _ = broker("POST", "/v1/payments", b, user=None, headers={"x-acting-user": "alice"})
    check("X-Acting-User alone names no one any more (400)", s == 400, f"{s} {js}")
    s, js, _, _ = broker("POST", "/v1/payments", b, user=None)
    check("a change without an identity token is refused, saying what's missing (400)",
          s == 400 and "identity token" in str(js), f"{s} {js}")
    gone = [broker(m, path, {"name": "alice", "password": "x" * 20} if m == "POST" else None, user=None)[0]
            for m, path in (("POST", "/auth/sign-in"), ("POST", "/auth/password"), ("GET", "/users"))]
    check("the Broker's own sign-in and users endpoints are gone (404)", gone == [404] * 3, str(gone))
    s, js, _, _ = broker("POST", "/v1/payments", b, user=None, headers={"x-identity-token": token})
    check("Identity's own token is enough on its own", s == 201, f"{s} {js}")
    if s == 201:
        set_status(js["id"], "cancelled")

    # A disabled user is refused everywhere within 10 s (each component remembers a good
    # session for at most that long).
    carol_id = ipsql("SELECT id FROM users WHERE name = 'carol'")
    ft = "/money/transfers/api/transfers"
    check("carol's session is good at Funds Transfer", bank("GET", ft, carol)[0] == 200)
    s, _, _ = ident("POST", f"/identity/api/users/{carol_id}", cookie=SESSION, body={"to": "disable"})
    started = time.monotonic()
    while True:
        s, _, _, _ = bank("GET", ft, carol)
        if s == 401 or time.monotonic() - started > 20:
            break
        time.sleep(0.5)
    took = time.monotonic() - started
    check("a disabled user's session is refused by a component within 10 s", s == 401 and took <= 11,
          f"{s} after {took:.1f} s")
    s, _, _, _ = bank("POST", ft, carol, body=pay)
    check("... and her payments aren't carried out (401)", s == 401, str(s))
    check("... and she can't sign in", session_for("carol", carol_pw) is None)
    s, _, _ = ident("POST", f"/identity/api/users/{carol_id}", cookie=SESSION, body={"to": "enable"})
    carol = session_for("carol", carol_pw)
    check("re-enabled, she signs in and carries on", carol and bank("GET", ft, carol)[0] == 200)

    # Signing out reaches every component within 10 s too.
    dis = "/money/disbursements/api/disbursements"
    bank("GET", dis, carol)
    s, _, _, _ = bank("POST", "/identity/sign-out", carol)
    started = time.monotonic()
    while True:
        s, _, _, _ = bank("GET", dis, carol)
        if s == 401 or time.monotonic() - started > 20:
            break
        time.sleep(0.5)
    took = time.monotonic() - started
    check("signing out at the Bank ends the session at every component within 10 s",
          s == 401 and took <= 11, f"{s} after {took:.1f} s")
    check("passwords never appear in any app's log",
          not any(carol_pw in open(os.path.join(WORK, f), encoding="utf-8", errors="replace").read()
                  for f in os.listdir(WORK) if f.endswith(".log")))
    password_rule_tests()
    sign_in_limit_tests()


def password_rule_tests():
    start("Password rules")
    for pw, why in (("aaaaaaaaaaaaaaaaaaaa", "different characters"),
                    ("horsebatteryhorsebattery", "repeated"),
                    ("MyPassword is plenty long", '"password"'),
                    ("qwertyuiop horse battery", "qwerty"),
                    ("frank horse battery staple", "the user's name")):
        s, _, text = ident("POST", "/identity/api/users", cookie=SESSION,
                           body={"name": "frank", "role": "user", "password": pw, "confirm_password": pw})
        check(f"Identity refuses a password that's {why}", s == 400 and why in json.loads(text)["message"],
              f"{s} {text[:160]}")
    out = identity_cmd(["add-admin", "grace"], dict(DATABASE_URL=IDENT_URL), stdin="letmein letmein letmein\n")
    check("`identity add-admin` refuses a common password", out.returncode != 0 and "letmein" in out.stderr,
          (out.stdout + out.stderr)[-200:])
    check("none of them was added", ipsql("SELECT count(*) FROM users WHERE name IN ('frank', 'grace')") == "0")


def sign_in_limit_tests():
    start("Sign-in limits")

    # Through the Bank: it says who the browser is. A made-up X-Forwarded-For is replaced,
    # so it can't be used to get around Identity's limits.
    codes = []
    for i in range(5):
        codes.append(req(P["bank"], "POST", "/identity/sign-in", anon=True,
                         form={"name": "henry", "password": f"not henry's password {i}"},
                         headers={"x-forwarded-for": f"198.51.100.{i}"})[0])
    check("five wrong passwords through the Bank, each from a made-up address: just wrong (401)",
          codes == [401] * 5, str(codes))
    s, _, page, _ = req(P["bank"], "POST", "/identity/sign-in", anon=True,
                        form={"name": "henry", "password": "not henry's password 6"},
                        headers={"x-forwarded-for": "198.51.100.99"})
    check("... then 'Too many sign-in attempts' (429): the made-up addresses didn't get around it",
          s == 429 and "Too many sign-in attempts" in page, str(s))
    ilog = open(os.path.join(WORK, "identity.log"), encoding="utf-8", errors="replace").read()
    check("... Identity saw the Bank's address for them, not the made-up ones", "198.51.100" not in ilog)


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
    out = as_broker("SELECT count(*) FROM external_accounts")
    check("... and can read its tables", out.returncode == 0 and out.stdout.strip().isdigit(), out.stderr.strip())
    for label, sql in (
            ("delete rows", "DELETE FROM bank_accounts WHERE false"),
            ("delete an account reference", "DELETE FROM account_refs WHERE false"),
            ("create a table", "CREATE TABLE intruder (i int)"),
            ("change a table", "ALTER TABLE external_accounts ADD COLUMN intruder int"),
            ("drop a table", "DROP TABLE settlement_batches"),
            ("rewrite the migration history", "UPDATE _sqlx_migrations SET success = success WHERE false"),
            ("rewrite the audit log", "UPDATE audit_log SET actor = 'mallory' WHERE false"),
            ("delete from the audit log", "DELETE FROM audit_log WHERE false"),
            ("rewrite the ledger", "UPDATE ledger_lines SET amount_minor = 1 WHERE false"),
            ("rewrite a ledger entry", "UPDATE ledger_entries SET actor = 'mallory' WHERE false"),
            ("delete from the ledger", "DELETE FROM ledger_lines WHERE false"),
            ("rewrite a deposit product's terms", "UPDATE deposit_product_versions SET apy_bps = 0 WHERE false"),
            ("rename a deposit product", "UPDATE deposit_products SET name = 'x' WHERE false"),
            ("change a deposit product's kind", "UPDATE deposit_products SET kind = 'savings' WHERE false"),
            ("delete a deposit product version", "DELETE FROM deposit_product_versions WHERE false"),
            ("change who an instruction pays", "UPDATE payment_instructions SET creditor_account = 'x' WHERE false"),
            ("change an instruction's currency", "UPDATE payment_instructions SET currency = 'x' WHERE false"),
            ("change an account's routing number", "UPDATE external_accounts SET routing_number = 'x' WHERE false"),
            ("undo the bindings backfill", "UPDATE binding_backfills SET version = 0 WHERE false"),
            ("delete a binding", "DELETE FROM party_bindings WHERE false"),
            ("read the retired users' password hashes", "SELECT password_hash FROM retired_users"),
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
             FINGERPRINT_KEY=keys["FINGERPRINT_KEY"], SETTLEMENT_TOKEN=TOKEN, APP_TOKEN=APP_TOKEN,
             IDENTITY_PUBLIC_KEY=IKEYS["IDENTITY_PUBLIC_KEY"])
    out = subprocess.run([os.path.join(BIN, "broker" + EXE)], env=e, capture_output=True, text=True,
                         encoding="utf-8", timeout=60)
    check("the Broker refuses to start as the database admin",
          out.returncode != 0 and "administer" in out.stdout + out.stderr, (out.stdout + out.stderr)[-200:])
    out = broker_migrate("short/pass")
    check("`broker migrate` refuses an unsafe password",
          out.returncode != 0 and "BROKER_DB_PASSWORD" in out.stdout + out.stderr, (out.stdout + out.stderr)[-200:])


def grouped_by_owner(label, port, path, noun, totals=False):
    """An admin's list puts each owner's rows together, the first under a heading; a user's isn't grouped."""
    s, js, _, _ = req(port, "GET", path)
    rows = (js or {}).get("rows", [])
    heads = [r["head"] for r in rows if r.get("head")]
    owners = [h["owner"] for h in heads]
    check(f"{label} (an admin): grouped by owner, by name, each with how many",
          s == 200 and len(owners) >= 2 and owners == sorted(owners, key=lambda o: (o.lower(), o))
          and len(set(owners)) == len(owners) and {"bob", "regress-bot"} <= set(owners)
          and all(re.fullmatch(rf"\d+ {noun}s?", h["count"]) for h in heads), str(heads)[:300])
    if totals:
        check("... with what each owner's deposits hold", any(h["totals"].startswith("Balance ") for h in heads),
              str(heads)[:300])
    # Each owner's rows follow their heading, none of anyone else's in between.
    mixed, cur = [], None
    for r in rows:
        if r.get("head"):
            cur = r["head"]["owner"]
        elif r["owner"] != cur:
            mixed.append(r["owner"])
    check("... each owner's rows together", not mixed and all(r["head"] is None or r["head"]["owner"] == r["owner"]
                                                             for r in rows), str(mixed))
    s, js, _, _ = req(port, "GET", path, headers={"authorization": BOB_AUTH})
    check("... bob's own list isn't grouped", s == 200 and not any(r.get("head") for r in js["rows"]), str(s))


def no_plain(text):
    return not any(p in text for p in PLAIN)


def web_tests(R):
    start("Web apps: Account Management (the Bank's own accounts)")
    s, js, text, _ = req(P["accounts"], "GET", "/api/accounts")
    refs = [r["account_ref"] for r in (js or {}).get("rows", [])]
    check("lists the Bank's accounts with masked numbers only",
          s == 200 and R["Jane Doe"] in refs and R["Acme Supplies"] not in refs and R["City Power"] not in refs
          and no_plain(text), str([p for p in PLAIN if p in text]))
    grouped_by_owner("Accounts", P["accounts"], "/api/accounts", "account", totals=True)
    s, js, _, _ = req(P["accounts"], "POST", "/api/accounts",
                      body={"kind": "credit_card", "name": "Web Card", "credit_limit": "0"})
    check("a card with no limit is refused, saying why", s == 400 and js["error"] == "bad_request", f"{s} {js}")
    s, js, _, _ = req(P["accounts"], "POST", "/api/accounts",
                      body={"kind": "credit_card", "name": "Web Card", "credit_limit": "2,500.00"})
    newid = int(js["id"]) if s == 200 else 0
    check("issue a credit card", s == 200 and newid, f"{s} {js}")
    s, js, _, _ = broker("GET", f"/v1/bank-accounts/{newid}", user="alice")
    check("... with its limit in cents", s == 200 and js["details"]["credit_limit_minor"] == 250000, str(js)[:160])
    s, js, _, _ = req(P["accounts"], "POST", "/api/accounts",
                      body={"kind": "deposit", "name": "Ångström Savings", "account_type": "savings"})
    depid = int(js["id"]) if s == 200 else 0
    check("open a deposit (UTF-8 name)", s == 200 and depid, f"{s} {js}")
    s, js, _, _ = broker("GET", f"/v1/bank-accounts/{depid}", user="alice")
    check("... its name stored exactly", s == 200 and js["name"] == "Ångström Savings")
    s, _, _, _ = req(P["accounts"], "POST", f"/api/accounts/{depid}/status", body={"status": "frozen"})
    check("freeze it", s == 200 and broker("GET", f"/v1/bank-accounts/{depid}", user="alice")[1]["status"] == "frozen")
    req(P["accounts"], "POST", f"/api/accounts/{depid}/status", body={"status": "active"})

    start("Web apps: External accounts")
    s, js, text, _ = req(P["external"], "GET", "/api/accounts")
    rows = (js or {}).get("rows", [])
    check("lists outside accounts with masked numbers only",
          s == 200 and any(r["number"] == "XXXXX6789" for r in rows) and R["Acme Supplies"] in text
          and R["Jane Doe"] not in text and no_plain(text), str([p for p in PLAIN if p in text]))
    check("... and no cards: they're bills, in Bill Payment", not any(r["kind"] == "card" for r in rows),
          str({r["kind"] for r in rows}))
    for old, new in (("/bills?q=water", "/money/bill-payments/bills?q=water"),
                     ("/billers", "/money/bill-payments/billers"),
                     ("/bills/7/status", "/money/bill-payments/bills/7/status")):
        s, _, _, loc = req(P["external"], "GET", old)
        check(f"the old {old} goes to Bill Payment (308)", s == 308 and loc == new, f"{s} {loc}")
    s, js, text, _ = req(P["external"], "POST", "/api/accounts",
                         body={"kind": "card", "name": "Web Tester", "card_number": "4000000000000077"})
    check("a card is refused (400), its number not echoed", s == 400 and "4000000000000077" not in text, str(s))
    s, js, text, _ = req(P["external"], "POST", "/api/accounts",
                         body={"kind": "uk_bank", "name": "Web Tester", "sort_code": "12-34-5",
                               "account_number": "40000000"})
    check("a refusal doesn't echo the account number", s == 400 and "40000000" not in text, f"{s} {text[:120]}")
    s, js, text, _ = req(P["external"], "POST", "/api/accounts",
                         body={"kind": "us_bank", "name": "Web Tester", "currency": "USD",
                               "routing_number": "021000022", "account_number": "987654321",
                               "account_type": "checking"})
    check("... nor a US one's", s == 400 and "987654321" not in text, f"{s} {text[:120]}")
    s, js, _, _ = req(P["external"], "POST", "/api/accounts",
                      body={"kind": "eu_bank", "name": "Ångström AB", "currency": "EUR",
                            "iban": "FI2112345600000785"})
    check("open one (UTF-8 name)", s == 200 and js.get("id"), f"{s} {js}")
    PLAIN.add("FI2112345600000785")
    newid = int(js["id"]) if s == 200 else 0
    s, js, _, _ = broker("GET", f"/v1/external-accounts/{newid}", user="alice")
    check("... its name stored exactly", js["name"] == "Ångström AB")
    s, js, _, _ = req(P["external"], "POST", "/api/accounts",
                      body={"kind": "other_bank", "name": "Kiwi Wire", "currency": "AUD", "country": "AU",
                            "bic": "ANZBAU3M", "account_number": "0123456789"})
    check("open a wire account", s == 200 and js.get("id"), f"{s} {js}")
    PLAIN.add("0123456789")
    s, _, _, _ = req(P["external"], "POST", f"/api/accounts/{newid}/status", body={"status": "frozen"})
    check("freeze one",
          s == 200 and broker("GET", f"/v1/external-accounts/{newid}", user="alice")[1]["status"] == "frozen")
    req(P["external"], "POST", f"/api/accounts/{newid}/status", body={"status": "active"})
    grouped_by_owner("External accounts", P["external"], "/api/accounts", "account")

    start("Web apps: Bill Payment's My bills and Billers tabs")
    grouped_by_owner("My bills", P["billpay"], "/api/bills", "bill")
    s, js, text, _ = req(P["billpay"], "GET", "/api/bills")
    rows = (js or {}).get("rows", [])
    check("My bills lists bills with their billers, masked",
          s == 200 and R["City Power"] in text and any(r["number"] == "XXXXXX5678" for r in rows)
          and any(r["biller"].startswith("Biller · City Power · ") for r in rows) and no_plain(text),
          str([(r["biller"], r["number"]) for r in rows][:6]))
    cp, wc = B["City Power"], B["Water Co"]
    s, js, _, _ = req(P["billpay"], "GET", "/api/billers?q=water")
    hits = js if isinstance(js, list) else []
    check("search the directory: each match with its city and how it's paid",
          s == 200 and any(h["city"] == "Lakeview, OR" or "Lakeview" in h["city"] for h in hits)
          and any(str(h["id"]) == str(wc["id"]) and "check" in h["paid_by"] for h in hits), str(hits)[:300])
    s, js, _, _ = req(P["billpay"], "GET", "/api/billers?q=w")
    check("... too short a search says so", s == 400 and "at least 2" in js["message"], f"{s} {js}")
    s, js, _, _ = req(P["billpay"], "GET", "/api/billers?q=zzzz")
    check("... no match: an empty list", s == 200 and js == [], f"{s} {js}")
    s, js, _, _ = req(P["billpay"], "GET", f"/api/billers/{wc['id']}")
    check("choosing one gives its address", s == 200 and "8 Reservoir Rd" in json.dumps(js), f"{s} {js}")
    s, js, _, _ = req(P["billpay"], "GET", "/api/billers/999999")
    check("... a biller that isn't there: 404", s == 404, f"{s} {js}")
    s, js, text, _ = req(P["billpay"], "POST", "/api/bills",
                         body={"biller_id": wc["id"], "nickname": "Web water",
                               "customer_number": "WG7770017777777A0123456"})
    check("a refused bill doesn't echo the customer number", s == 400 and "WG7770017777777A0123456" not in text,
          f"{s} {text[:120]}")
    s, js, _, _ = req(P["billpay"], "POST", "/api/bills",
                      body={"biller_id": wc["id"], "nickname": "Web water", "customer_number": "WG777001",
                            "owner": "regress-bot"})
    check("add a bill, for regress-bot (the admin's owner field)", s == 200 and js.get("id"), f"{s} {js}")
    PLAIN.add("WG777001")
    bid = int(js["id"]) if s == 200 else 0
    s, js, _, _ = req(P["billpay"], "POST", f"/api/bills/{bid}/status", body={"status": "frozen"})
    check("freeze a bill",
          s == 200 and broker("GET", f"/v1/billing-accounts/{bid}", user="alice")[1]["status"] == "frozen", f"{s} {js}")
    s, js, text, _ = req(P["billpay"], "GET", "/api/directory")
    names = [r["name"] for r in (js or {}).get("rows", [])]
    check("Billers (an admin): the whole directory, bank details masked",
          s == 200 and "City Power" in names and "Erstwhile Cards" in names and "XXXXXX1112" in text
          and "7770001112" not in text, str(s))
    s, js, text, _ = req(P["billpay"], "GET", "/api/directory", headers={"authorization": BOB_AUTH})
    check("... bob (a user) gets no list, only a search", s == 200 and not js["admin"] and not js["rows"], str(s))
    s, js, text, _ = req(P["billpay"], "GET", "/api/directory?q=power", headers={"authorization": BOB_AUTH})
    check("... and finds a biller by name, without its bank details",
          s == 200 and any(r["name"] == "City Power" for r in js["rows"]) and "XXXXXX1112" not in text
          and "1 Grid Way" in text, str(s))
    form = {"name": "Web Sewer", "category": "utility", "line1": "5 Drain St", "city": "Reno", "state": "NV",
            "postal_code": "8950"}
    s, js, _, _ = req(P["billpay"], "POST", "/api/billers", body=form, headers={"authorization": BOB_AUTH})
    check("a biller with a bad ZIP is refused, saying why", s == 400 and "ZIP" in js["message"], f"{s} {js}")
    s, js, _, _ = req(P["billpay"], "POST", "/api/billers", body=dict(form, postal_code="89501"),
                      headers={"authorization": BOB_AUTH})
    sid = int(js["id"]) if s == 200 else 0
    check("bob adds one: for him only, paid by check, and it says where to go next",
          s == 200 and "Web Sewer is added for you only, paid by check" in js["message"], f"{s} {js}")
    s, js, _, _ = req(P["billpay"], "GET", "/api/directory", headers={"authorization": BOB_AUTH})
    check("... it's listed as his, waiting for review", s == 200 and any(r["name"] == "Web Sewer" for r in js["mine"]),
          str(s))
    s, js, _, _ = req(P["billpay"], "GET", "/api/directory?q=sewer")
    check("... and an admin finds it too", s == 200 and any(r["name"] == "Web Sewer" for r in js["rows"]), str(s))
    s, js, _, _ = req(P["billpay"], "GET", "/api/directory?status=review")
    check("the admin's Waiting for review list has it, with who added it",
          s == 200 and js["reviewing"] and any(r["name"] == "Web Sewer" and r["added_by"] == "bob" for r in js["rows"]),
          str(s))
    s, js, text, _ = req(P["billpay"], "POST", "/api/billers", headers={"authorization": BOB_AUTH},
                         body=dict(form, name="Web Pipes", postal_code="89501", routing_number="021000021",
                                   account_number="31313131", account_type="checking"))
    check("... but bob can't give one bank details (the number isn't echoed)",
          s in (400, 403) and "Only admins" in js["message"] and "31313131" not in text, f"{s} {js}")
    edit = dict(form, name="Web Sewer Co", postal_code="89501", routing_number="011000015",
                account_number="31313131", account_type="checking", status="active")
    s, js, _, _ = req(P["billpay"], "POST", f"/api/billers/{sid}", body=edit, headers={"authorization": BOB_AUTH})
    check("... nor change one", s in (400, 403) and "Only admins" in js["message"], f"{s} {js}")
    s, js, _, _ = req(P["billpay"], "POST", f"/api/billers/{sid}", body=edit)
    s2, b, _, _ = broker("GET", f"/v1/billers/{sid}", user="alice")
    check("an admin edits it: renamed, paid by ACH, and it says so",
          s == 200 and js["message"] == "Web Sewer Co saved: paid electronically (ACH), shared with everyone."
          and b.get("name") == "Web Sewer Co" and b.get("paid_by") == "ach", f"{s} {js} {b}")
    PLAIN.add("31313131")
    s, js, _, _ = req(P["billpay"], "GET", "/api/directory", headers={"authorization": BOB_AUTH})
    check("... so it's no longer bob's, waiting for review", not any("Web Sewer" in r["name"] for r in js["mine"]),
          str(s))
    s, js, _, _ = req(P["billpay"], "POST", "/api/billers", headers={"authorization": BOB_AUTH},
                      body=dict(form, name="Web Drains", postal_code="89502"))
    did = int(js["id"]) if s == 200 else 0
    s, js, _, _ = req(P["billpay"], "POST", f"/api/billers/{did}/clear",
                      body={"routing_number": "011000015", "account_number": "32323232", "account_type": "savings"})
    PLAIN.add("32323232")
    _, b, _, _ = broker("GET", f"/v1/billers/{did}", user="bob")
    check("an admin clears one from the review list: shared, paid by ACH",
          s == 200 and b.get("paid_by") == "ach", f"{s} {js} {str(b)[:120]}")
    s, js, _, _ = req(P["billpay"], "POST", f"/api/billers/{did}/clear",
                      body={"routing_number": "", "account_number": ""})
    check("... clearing without bank details is refused", s == 400 and "routing and account number" in js["message"],
          f"{s} {js}")

    start("Web apps: Funds Transfer (payments and transfers)")
    s, js, text, _ = req(P["instructions"], "GET", "/api/transfers")
    frm = [c["account_ref"] for c in js["from_choices"]]
    to = [c["account_ref"] for c in js["to_choices"]]
    check("Funds Transfer: the pickers list active deposit accounts, the Bank's and outside, not bills",
          R["Jane Doe"] in frm and R["Acme Supplies"] in to and R["Frozen Fred"] not in frm
          and R["Close Me UK"] not in to and R["City Power"] not in to + frm, f"{frm} {to}")
    check("... nor the Bank's cards: they're only paid, from Bill Payment",
          R["Carla Card"] not in to + frm, f"{frm} {to}")
    check("... no full numbers", no_plain(text))
    check("... it points to adding an outside account, and sends bills to Bill Payment",
          (js["add_account"] or {}).get("href") == "/accounts/external" and "Bill Payment" in js["form_note"],
          f"{js['add_account']} {js['form_note']}")
    check("... and its rows say which kind each one is", js["mixed"] and all(r["kind"] for r in js["rows"]))
    pay = {"amount": "12.34", "currency": "USD", "debtor_account": R["Jane Doe"],
           "creditor_account": R["Acme Supplies"], "reference": "web"}
    s, js, _, _ = req(P["instructions"], "POST", "/api/transfers", body=pay)
    pid = int(js["id"]) if s == 200 and js.get("step") == "created" else 0
    check("one form: between two accounts of one person (regress-bot's) it's a transfer, and it says so",
          pid and js["message"].startswith(f"Transfer #{pid} scheduled for"), f"{s} {js}")
    b = broker("GET", f"/v1/transactions/{pid}")[1]
    check("12.34 stored as 1234 minor units, as a transfer",
          b["amount_minor"] == 1234 and b["kind"] == "transfer", str(b)[:160])
    _, other, _, _ = broker("POST", "/v1/external-accounts", {"name": "Bob's Plumber", "details": {
        "kind": "us_bank", "routing_number": "021000021", "account_number": "6600660066",
        "account_type": "checking"}}, user="bob")
    s, js, _, _ = req(P["instructions"], "POST", "/api/transfers",
                      body=dict(pay, amount="2.00", creditor_account=other["account_ref"], reference="web pay"))
    oid = int(js["id"]) if s == 200 else 0
    check("... and to someone else's account (alice, an admin, paying bob's payee) a payment",
          oid and js["message"].startswith(f"Payment #{oid}")
          and broker("GET", f"/v1/transactions/{oid}")[1]["kind"] == "payment", f"{s} {js}")
    if oid:
        set_status(oid, "cancelled")
    not_sent_yet(pid)
    s, js, _, _ = req(P["instructions"], "GET", "/api/transfers?status=pending")
    row = next((r for r in js["rows"] if r["id"] == str(pid)), None)
    check("a pending one can be cancelled", row and row["can_cancel"] and not row["awaiting_bank"], str(row)[:200])
    s, js, _, _ = req(P["disbursements"], "GET", "/api/disbursements")
    check("Disbursements doesn't list payments or transfers",
          s == 200 and not any(r["reference"] in ("web", "web pay") for r in js["rows"]), str(s))
    s, js, _, _ = req(P["disbursements"], "POST", f"/api/disbursements/{pid}/cancel", body={})
    check("... and can't cancel one", s != 200 and broker("GET", f"/v1/transactions/{pid}")[1]["status"] == "pending",
          f"{s} {js}")
    s, js, _, _ = req(P["instructions"], "POST", "/api/transfers",
                      body=dict(pay, amount="1.00", debtor_account=R["Pat Payee"]))
    check("a payment between two outside accounts is refused, saying why",
          s == 400 and "one side must be one of its own" in js["message"], f"{s} {js}")
    s, js, _, _ = req(P["instructions"], "POST", f"/api/transfers/{pid}/cancel", body={})
    check("cancel one", s == 200 and broker("GET", f"/v1/transactions/{pid}")[1]["status"] == "cancelled", f"{s} {js}")
    s, js, _, _ = req(P["instructions"], "POST", "/api/transfers",
                      body=dict(pay, amount="5.00", creditor_account=R["Sam Saver"], reference="web book"))
    tid = int(js["id"]) if s == 200 else 0
    check("a transfer between two Bank accounts is booked on its date, and says so",
          tid and "booked that day" in js["message"], f"{s} {js}")
    if tid:
        books_due(tid)
    check("... and is, that day", broker("GET", f"/v1/transactions/{tid}")[1]["status"] == "completed")
    s, js, _, _ = req(P["disbursements"], "POST", "/api/disbursements",
                      body={"amount": "75.00", "currency": "USD", "debtor_account": R["Jane Doe"],
                            "creditor_account": R["Sid Savings"], "reference": "web refund"})
    did = int(js["id"]) if s == 200 else 0
    b = broker("GET", f"/v1/transactions/{did}")[1] if did else {}
    check("create a disbursement", b.get("kind") == "disbursement" and b.get("rail") == "ach", f"{s} {js}")
    if did:
        set_status(did, "cancelled")
    s, js, text, _ = req(P["billpay"], "GET", "/api/bill-payments")
    frm = [c["account_ref"] for c in js["from_choices"]]
    to = [c["account_ref"] for c in js["to_choices"]]
    check("Bill Payment: pay from the Bank's own deposits (never a card), to active bills and the Bank's cards",
          R["Jane Doe"] in frm and R["Carla Card"] not in frm and R["Acme Supplies"] not in frm
          and to and all(r.startswith("BIL-") or (r.startswith("ACC-") and r not in frm) for r in to)
          and R["City Power"] in to and R["Carla Card"] in to and R["City Power 2"] not in to,
          f"{frm} {to}")
    check("... and never an account at another bank (EXT-): those move money in Funds Transfer",
          not any(r.startswith("EXT-") for r in frm + to), f"{frm} {to}")
    check("... no full numbers (nor customer numbers)", no_plain(text))
    check("... and an Add a bill link beside the Bill picker",
          (js["add_account"] or {}).get("href") == "/money/bill-payments/bills?add=1#open", str(js["add_account"]))
    s, js, _, _ = req(P["billpay"], "POST", "/api/bill-payments",
                      body={"amount": "88.10", "currency": "USD", "debtor_account": R["Jane Doe"],
                            "creditor_account": R["City Power"], "reference": "web bill"})
    bp = int(js["id"]) if s == 200 else 0
    b = broker("GET", f"/v1/transactions/{bp}")[1] if bp else {}
    check("pay a bill", b.get("kind") == "bill_payment" and b.get("amount_minor") == 8810, f"{s} {js}")
    s, js, _, _ = req(P["billpay"], "POST", "/api/bill-payments",
                      body={"amount": "1.00", "currency": "USD", "debtor_account": R["Jane Doe"],
                            "creditor_account": R["Acme Supplies"], "reference": "not a bill"})
    check("a payee who isn't a biller is refused", s == 400, f"{s} {js}")
    s, js, _, _ = req(P["instructions"], "GET", "/api/transfers")
    check("the bill payment doesn't show in Funds Transfer", not any(r["reference"] == "web bill" for r in js["rows"]))
    if bp:
        not_sent_yet(bp)
        s, js, _, _ = req(P["billpay"], "POST", f"/api/bill-payments/{bp}/cancel", body={})
        check("cancel a bill payment", broker("GET", f"/v1/transactions/{bp}")[1]["status"] == "cancelled",
              f"{s} {js}")
    s, js, text, _ = req(P["settlement"], "GET", "/api/overview")
    check("Settlement's overview lists batches without numbers", s == 200 and "released" in text and no_plain(text),
          str(s))
    check("... and offers no 'book' file", "book" not in [r.get("rail") for r in js.get("rails", [])],
          str([r.get("rail") for r in js.get("rails", [])]))

    start("Money hub")
    s, summ, _, _ = broker("GET", "/summary", user="alice")  # the hub is alice's: everyone's
    s2, hub, _, _ = req(P["money"], "GET", "/api/overview")
    cards = {c["name"]: c for c in (hub or {}).get("cards", [])}
    check("hub loads, all six components up", s2 == 200 and sum(c["up"] for c in cards.values()) >= 6,
          str({n: c["up"] for n, c in cards.items()}))
    for name in ("Funds Transfer", "Disbursements", "Bill Payment", "External accounts"):
        check(f"... with a card for {name}", name in cards)
    written = summ["files_written"]
    check("hub shows files written from the Broker",
          any(st["label"] == "Files written" and st["value"] == str(written)
              for c in cards.values() for st in c["stats"]), str(written))
    comp = sum(c["count"] for c in summ["instructions"]
               if c["kind"] in ("payment", "transfer") and c["status"] == "completed")
    ft = {st["label"]: st["value"] for st in cards.get("Funds Transfer", {}).get("stats", [])}
    check("the Funds Transfer card counts payments and transfers together, as the Broker does",
          ft.get("Completed") == str(comp), f"{ft} vs {comp}")
    fams = {c["family"] for c in summ["accounts"]}
    check("the Broker's summary counts accounts by family", fams == {"bank", "external", "billing"}, str(fams))


def bank_tests():
    start("Bank: the front door")
    b = P["bank"]
    s, _, _, loc = req(b, "GET", "/", anon=True)
    check("the home page without a session: sign in, then back to it", s == 303 and loc == "/identity/sign-in?return=/",
          f"{s} {loc}")
    s, _, page, _ = req(b, "GET", "/")
    check("signed in: the frontend's page shell (its cards come from /api/home)", s == 200 and is_shell(page), str(s))
    for path in ("/money", "/money/transfers", "/money/disbursements", "/money/bill-payments",
                 "/money/bill-payments/bills", "/money/bill-payments/billers", "/accounts/external",
                 "/money/settlement", "/money/settlement/batches/7", "/accounts", "/accounts/accounts/3",
                 "/accounts/products",
                 "/identity/account", "/identity/users", "/money/activity", "/money/transfers/connectivity"):
        s, _, page, _ = req(b, "GET", path)
        check(f"{path} is the frontend's page", s == 200 and is_shell(page), str(s))
    for path, owner in (("/money/api/app", "Money"), ("/money/transfers/api/app", "Funds Transfer"),
                        ("/money/disbursements/api/app", "Disbursements"),
                        ("/money/bill-payments/api/app", "Bill Payment"),
                        ("/accounts/external/api/app", "External accounts"),
                        ("/money/settlement/api/app", "Settlement"), ("/accounts/api/app", "Account Management"),
                        ("/identity/api/app", "Identity")):
        s, js, _, _ = req(b, "GET", path)
        check(f"{path} reaches {owner} (the longest prefix wins)", s == 200 and (js or {}).get("name") == owner,
              f"{s} {js}")
    s, _, page, _ = req(b, "GET", "/money/no-such-page")
    check("a path no one draws: the Bank's 404 page, not the shell", s == 404 and not is_shell(page), str(s))
    s, _, page, _ = req(b, "GET", "/assets/index-x.css", anon=True)
    check("/assets/… comes from the frontend, without a session", s == 200 and "an asset" in page, str(s))
    s, _, _, loc = req(b, "GET", "/money/transfers/", anon=True)
    check("a trailing slash is the same page", s == 308 and loc == "/money/transfers", f"{s} {loc}")
    for old in ("/money/payments", "/money/instructions/", "/money/payments/connectivity",
                "/money/instructions/instructions"):
        s, _, _, loc = req(b, "GET", old, anon=True)
        check(f"{old}, from an app that was replaced or renamed: to Funds Transfer (308)",
              s == 308 and loc == "/money/transfers", f"{s} {loc}")
    s, _, _, _ = req(b, "POST", "/money/payments/payments", form={"amount": "1.00"})
    check("... but a form sent to the old path isn't carried anywhere (404)", s in (404, 405), str(s))
    s, _, _, _ = req(b, "GET", "/money/paymentsx")
    check("... only that path: /money/paymentsx is still Money's (404)", s == 404, str(s))

    # Deep links come back after signing in.
    s, _, _, loc = req(b, "GET", "/money/transfers?status=pending", anon=True)
    check("a deep link without a session goes to sign in",
          loc == "/identity/sign-in?return=/money/transfers%3Fstatus%3Dpending", loc)
    alice_pw = credentials(WEB_AUTH)[1]
    s, _, _, loc = req(b, "POST", "/identity/sign-in", anon=True,
                       form={"name": "alice", "password": alice_pw, "return": "/money/transfers?status=pending"})
    check("... and signing in through the Bank goes back to it",
          s == 303 and loc == "/money/transfers?status=pending", f"{s} {loc}")

    # What the Bank won't pass on.
    for path, want in (("/internal/sessions/validate", 404), ("/no-such-function", 404), ("/moneybags", 404),
                       ("/money/../identity/users", 400), ("/money/%2e%2e/identity/users", 400),
                       ("/money//payments", 400)):
        s, _, _, _ = req(b, "GET", path)
        check(f"{path}: {want}", s == want, str(s))
    s, _, _, _ = req(b, "POST", "/internal/sessions/validate", body={"session": SESSION},
                     headers={"authorization": f"Bearer {IKEYS['SESSION_CHECK_TOKEN']}"})
    check("Identity's session check isn't reachable through the Bank", s == 404, str(s))
    for host in ("payments.localhost", "transfers.localhost"):
        s, _, _, loc = req(b, "GET", "/", anon=True, headers={"host": host})
        check(f"the old app host {host} is sent to Funds Transfer on the Bank",
              s == 308 and loc == "https://bank.localhost/money/transfers", f"{s} {loc}")
    s, _, _, loc = req(b, "GET", "/", anon=True, headers={"host": "users.localhost:443"})
    check("... the old Users app's to Identity", s == 308 and loc == "https://bank.localhost/identity", f"{s} {loc}")
    s, _, page, _ = req(b, "POST", "/money/transfers/transfers", raw=b"x" * (1024 * 1024 + 1),
                        headers={"content-type": "application/x-www-form-urlencoded", "sec-fetch-site": "same-origin"})
    check("a body over 1 MiB isn't passed on (413)", s == 413, str(s))
    s, _, _, _ = req(b, "POST", "/money/transfers/api/transfers", headers={"sec-fetch-site": "cross-site"},
                     body={"amount": "1.00"})
    check("a cross-site write through the Bank is still refused by the component (403)", s == 403, str(s))
    sessions = ipsql("SELECT count(*) FROM sessions WHERE client_ip = '6.6.6.6'")
    req(b, "POST", "/identity/sign-in", anon=True, form={"name": "bob", "password": BOB_PW},
        headers={"x-forwarded-for": "6.6.6.6"})
    check("Identity records the address the Bank saw, not one the browser made up",
          ipsql("SELECT count(*) FROM sessions WHERE client_ip = '6.6.6.6'") == sessions
          and ipsql("SELECT client_ip FROM sessions ORDER BY id DESC LIMIT 1") == "127.0.0.1")


def api_tests():
    """The JSON API the React frontend uses, through the Bank: the Bank's /api/shell and
    each component's {base}/api/app, on the same session as the pages."""
    start("API: the frontend's JSON, through the Bank")
    b = P["bank"]
    s, js, _, loc = req(b, "GET", "/api/shell", anon=True)
    check("/api/shell without a session: 401 sign_in, not a redirect",
          s == 401 and not loc and (js or {}).get("error") == "sign_in", f"{s} {loc} {js}")
    check("... and never kept by the browser", LAST_HEADERS.get("cache-control") == "no-store",
          LAST_HEADERS.get("cache-control"))
    s, js, _, _ = req(b, "GET", "/api/shell")
    names = [f["name"] for f in (js or {}).get("functions", [])]
    check("signed in as alice (an admin): who, and the home page's functions",
          s == 200 and js["user"] == "alice" and js["is_admin"] is True
          and names == ["Identity", "Account Management", "Funds Transfer", "Bill Payment", "Money"], f"{s} {js}")
    money = next((f for f in (js or {}).get("functions", []) if f["name"] == "Money"), {})
    check("... each with its path and links", money.get("href") == "/money"
          and {"label": "Activity", "href": "/money/activity"} in money.get("links", []), str(money))
    check("... not kept either", LAST_HEADERS.get("cache-control") == "no-store", LAST_HEADERS.get("cache-control"))
    bob = session_for("bob", BOB_PW)
    s, js, _, _ = req(b, "GET", "/api/shell", headers={"cookie": f"__Host-session={bob}"})
    check("as bob (a user): not an admin", s == 200 and js["user"] == "bob" and js["is_admin"] is False, f"{s} {js}")

    for path, name, base in (("/money/api/app", "Money", "/money"),
                             ("/money/transfers/api/app", "Funds Transfer", "/money/transfers"),
                             ("/accounts/api/app", "Account Management", "/accounts"),
                             ("/money/settlement/api/app", "Settlement", "/money/settlement")):
        s, js, _, _ = req(b, "GET", path)
        check(f"{path}: {name}'s header, for alice", s == 200 and js["name"] == name and js["base"] == base
              and js["user"] == "alice" and js["is_admin"] is True, f"{s} {js}")
    s, js, _, _ = req(b, "GET", "/money/api/app")
    hrefs = [l["href"] for l in js["nav"]]
    check("... its links are whole paths", hrefs[:2] == ["/money", "/money/activity"], str(hrefs))
    s, js, _, loc = req(b, "GET", "/money/api/app", anon=True)
    check("a component's API without a session: 401 sign_in", s == 401 and not loc and js["error"] == "sign_in",
          f"{s} {loc} {js}")
    s, js, _, _ = req(b, "GET", "/money/settlement/api/app", headers={"cookie": f"__Host-session={bob}"})
    check("Settlement's API is for admins only, as its pages are (403 admins_only)",
          s == 403 and js["error"] == "admins_only", f"{s} {js}")
    s, js, _, _ = req(b, "GET", "/money/api/no-such-thing")
    check("an unknown API path: 404 not_found, in JSON", s == 404 and js["error"] == "not_found", f"{s} {js}")
    s, js, _, _ = req(b, "POST", "/money/api/app", body={}, headers={"sec-fetch-site": "same-origin"})
    check("the wrong method: 405 method_not_allowed, in JSON", s == 405 and js["error"] == "method_not_allowed",
          f"{s} {js}")
    s, js, _, _ = req(b, "POST", "/money/api/app", form={"x": "1"}, headers={"sec-fetch-site": "same-origin"})
    check("a write that isn't JSON: 415 json_only", s == 415 and js["error"] == "json_only", f"{s} {js}")
    s, js, _, _ = req(b, "POST", "/money/api/app", body={}, headers={"sec-fetch-site": "cross-site"})
    check("a write from another site: 403 forbidden", s == 403 and js["error"] == "forbidden", f"{s} {js}")

    # Money's Activity, as the frontend reads it.
    s, js, _, _ = req(b, "GET", "/money/api/activity")
    rows = (js or {}).get("rows", [])
    check("/money/api/activity for alice (an admin): everyone's changes, newest first",
          s == 200 and js["admin"] is True and js["actor"] is None and len({r["actor"] for r in rows}) > 1
          and [int(r["id"]) for r in rows] == sorted((int(r["id"]) for r in rows), reverse=True), f"{s} {len(rows)}")
    check("... each with when (UTC), who, from where, what and to what",
          rows and re.fullmatch(r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d", rows[0]["at"])
          and all(rows[0][k] for k in ("actor", "via", "action", "target")), str(rows[:1]))
    s, js, _, _ = req(b, "GET", "/money/api/activity?actor=bob")
    check("... ?actor=bob: only bob's", s == 200 and js["actor"] == "bob" and js["rows"]
          and all(r["actor"] == "bob" for r in js["rows"]), f"{s} {js and js.get('actor')}")
    s, js, _, _ = req(b, "GET", "/money/api/activity?actor=alice", headers={"cookie": f"__Host-session={bob}"})
    check("as bob (a user): none of it (Money is admins')", s == 403 and js["error"] == "admins_only",
          f"{s} {js}")
    # Money's overview, as the frontend reads it.
    s, js, _, _ = req(b, "GET", "/money/api/overview")
    cards = (js or {}).get("cards", [])
    check("/money/api/overview for alice: a card per component, Settlement too (an admin)",
          s == 200 and [c["name"] for c in cards] == ["Funds Transfer", "Disbursements", "Bill Payment", "Accounts",
                                                      "External accounts", "Settlement"], f"{s} {[c['name'] for c in cards]}")
    check("... each up, with numbers", all(c["up"] and c["health"].startswith("Up") and c["stats"] for c in cards),
          str([(c["name"], c["health"], len(c["stats"])) for c in cards]))
    check("... Funds Transfer's completed volume, per currency", any(v.endswith(" USD") for v in cards[0]["volumes"]),
          str(cards[:1] and cards[0]["volumes"]))
    check("... and the Broker and its database", js["broker"] and js["broker"]["database_connected"] is True
          and js["broker_error"] is None, str(js.get("broker")))
    s, js, _, _ = req(b, "GET", "/money/api/overview", headers={"cookie": f"__Host-session={bob}"})
    check("as bob (a user): no overview (403)", s == 403 and js["error"] == "admins_only", f"{s} {js}")
    s, js, _, _ = req(b, "GET", "/money/api/app")
    check("/money/api/app has Money's description", js["description"] == "Every part of moving money in one place.",
          str(js.get("description")))

    # Every component's connectivity check, as the frontend reads it.
    for base, name in (("/accounts", "Account Management"), ("/money", "Money"),
                       ("/money/transfers", "Funds Transfer"), ("/money/disbursements", "Disbursements"),
                       ("/money/bill-payments", "Bill Payment"), ("/accounts/external", "External accounts"),
                       ("/money/settlement", "Settlement")):
        s, js, _, _ = req(b, "GET", f"{base}/api/connectivity")
        check(f"{base}/api/connectivity: {name} → Broker → database, every hop up",
              s == 200 and js["app"]["name"] == name and js["app"]["hostname"] and js["broker"]["reachable"] is True
              and js["broker"]["hostname"] and js["broker"]["latency_ms"] is not None
              and js["database"]["state"] == "ok" and js["database"]["target"]
              and js["checked_at"].endswith(" UTC"), f"{s} {js}")
    s, js, _, _ = req(b, "GET", "/money/settlement/api/connectivity", headers={"cookie": f"__Host-session={bob}"})
    check("... Settlement's only for admins (403 for bob)", s == 403 and js["error"] == "admins_only", f"{s} {js}")

    # The Bank's home page, as the frontend reads it: the same cards as the askama page.
    s, js, _, _ = req(b, "GET", "/api/home", anon=True)
    check("/api/home without a session: 401 sign_in", s == 401 and (js or {}).get("error") == "sign_in", f"{s} {js}")
    s, js, _, _ = req(b, "GET", "/api/home")
    cards = (js or {}).get("cards", [])
    check("/api/home for alice: who, and a card per function in order, each up",
          s == 200 and js["user"] == "alice" and js["is_admin"] is True
          and [c["href"] for c in cards] == ["/identity", "/accounts", "/money/transfers", "/money/bill-payments", "/money"]
          and all(c["up"] and c["health"].startswith("Up ·") for c in cards), f"{s} {str(js)[:300]}")
    money = next((c for c in cards if c["href"] == "/money"), {})
    check("... Money's numbers, from Money itself, and its links",
          {l["label"] for l in money.get("lines", [])} >= {"Awaiting a file", "At the bank"}
          and {"label": "Activity", "href": "/money/activity"} in money.get("links", []), str(money)[:300])
    check("... and never kept by the browser", LAST_HEADERS.get("cache-control") == "no-store",
          LAST_HEADERS.get("cache-control"))
    s, js, _, _ = req(b, "GET", "/api/home", headers={"cookie": f"__Host-session={bob}"})
    check("... bob (a user): not an admin", s == 200 and js["user"] == "bob" and js["is_admin"] is False, f"{s} {js}")
    check("... and no Money card for him (it's admins')",
          [c["href"] for c in js["cards"]] == ["/identity", "/accounts", "/money/transfers", "/money/bill-payments"],
          str([c["href"] for c in js.get("cards", [])]))
    for path in ("/money/api/app", "/money/api/activity", "/money/disbursements/api/disbursements"):
        s, js, _, _ = req(b, "GET", path, headers={"cookie": f"__Host-session={bob}"})
        check(f"... {path} is admins' only (403 for bob)", s == 403 and (js or {}).get("error") == "admins_only",
              f"{s} {str(js)[:160]}")
    s, js, text, _ = broker("POST", "/v1/disbursements", {"amount_minor": 100, "currency": "USD",
                            "debtor_account": "ACC-00000001", "creditor_account": "ACC-00000002",
                            "reference": "x"}, user="bob")
    check("... and the Broker refuses a disbursement from a user (403)", s == 403 and "disbursements" in text,
          f"{s} {text[:160]}")
    for old in ("/money/accounts", "/money/accounts/connectivity"):
        s, _, _, loc = req(b, "GET", old, anon=True)
        check(f"{old}, where External accounts were: to Account Management's (308)",
              s == 308 and loc == "/accounts/external", f"{s} {loc}")

    # External accounts, as the frontend reads and writes them.
    ext = "/accounts/external/api/accounts"
    bob_h = {"cookie": f"__Host-session={bob}"}
    s, js, _, _ = req(b, "POST", ext, body={"kind": "us_bank", "name": "API Check", "routing_number": "021000021",
                                            "account_number": "987654321", "account_type": "savings",
                                            "currency": "USD"}, headers=bob_h)
    new_id = (js or {}).get("id")
    check(f"POST {ext} as bob: opened, and it says so",
          s == 200 and new_id and re.fullmatch(r"Account EXT-\d+ opened\.", js["message"]), f"{s} {js}")
    s, js, _, _ = req(b, "GET", ext, headers=bob_h)
    mine = [r for r in (js or {}).get("rows", []) if r["id"] == new_id]
    check("... bob's list has it, masked (never the number), with no admin actions",
          s == 200 and js["admin"] is False and len(mine) == 1 and mine[0]["number"].endswith("4321")
          and "987654321" not in json.dumps(js) and mine[0]["bank_code"] == "021000021"
          and not (mine[0]["can_freeze"] or mine[0]["can_close"]) and all(r["owner"] == "bob" for r in js["rows"]),
          f"{s} {str(js)[:300]}")
    s, js, _, _ = req(b, "POST", ext, body={"kind": "us_bank", "name": "API Check", "routing_number": "021000022",
                                            "account_number": "987654321", "account_type": "checking",
                                            "currency": "USD"}, headers=bob_h)
    check("... a bad routing number: a 400 that says why",
          s == 400 and js["error"] == "bad_request" and "routing" in js["message"].lower(), f"{s} {js}")
    s, js, _, _ = req(b, "GET", ext + "?status=frozen")
    check("as alice (an admin): ?status=frozen, everyone's",
          s == 200 and js["admin"] is True and js["filter"] == "frozen"
          and all(r["status"] == "frozen" for r in js["rows"]), f"{s} {str(js)[:200]}")
    if new_id:
        s, js, _, _ = req(b, "POST", f"{ext}/{new_id}/status", body={"status": "frozen"})
        check("... alice freezes bob's: it says so", s == 200 and js["message"].endswith(" is now frozen."), f"{s} {js}")
        s, js, _, _ = req(b, "POST", f"{ext}/{new_id}/status", body={"status": "frozen"})
        check("... again: a 400, already frozen", s == 400 and "already frozen" in js["message"], f"{s} {js}")
        s, js, _, _ = req(b, "POST", f"{ext}/{new_id}/owner", body={"owner": "alice"})
        check("... and gives it to herself", s == 200 and js["message"].endswith(" now belongs to alice."), f"{s} {js}")
        s, js, _, _ = req(b, "POST", f"{ext}/{new_id}/status", body={"status": "closed"})
        check("... and closes it", s == 200 and js["message"].endswith(" is now closed."), f"{s} {js}")

    # My bills, as the frontend reads and writes them.
    bp = "/money/bill-payments/api"
    row = psql("SELECT id || '|' || name FROM billers WHERE status = 'active' AND added_by IS NULL ORDER BY id LIMIT 1")
    if row:
        biller_id, biller_name = row.split("|", 1)
        s, js, _, _ = req(b, "GET", f"{bp}/billers?q={urllib.parse.quote(biller_name[:4])}", headers=bob_h)
        check(f"{bp}/billers?q=: the directory search finds {biller_name}",
              s == 200 and any(h["id"] == biller_id and h["paid_by"] for h in js), f"{s} {str(js)[:200]}")
        s, js, _, _ = req(b, "GET", f"{bp}/billers?q=x", headers=bob_h)
        check("... one letter: a 400 that says why", s == 400 and js["error"] == "bad_request", f"{s} {js}")
        s, js, _, _ = req(b, "GET", f"{bp}/billers/{biller_id}", headers=bob_h)
        check("... and one biller, to add a bill with", s == 200 and js["name"] == biller_name, f"{s} {js}")
        s, js, _, _ = req(b, "POST", f"{bp}/bills", body={"biller_id": int(biller_id), "customer_number": "55012345",
                                                          "nickname": "API bill", "owner": ""}, headers=bob_h)
        bill_id = (js or {}).get("id")
        check(f"POST {bp}/bills as bob: opened, and it says so",
              s == 200 and bill_id and re.fullmatch(r"Bill BIL-\d+ opened\.", js["message"]), f"{s} {js}")
        s, js, _, _ = req(b, "GET", f"{bp}/bills", headers=bob_h)
        mine = [r for r in (js or {}).get("rows", []) if r["id"] == bill_id]
        check("... bob's bills have it, masked, under its biller, with no admin actions",
              s == 200 and js["admin"] is False and len(mine) == 1 and mine[0]["number"].endswith("2345")
              and "55012345" not in json.dumps(js) and biller_name in mine[0]["biller"]
              and mine[0]["nickname"] == "API bill" and not mine[0]["can_close"], f"{s} {str(js)[:300]}")
        if bill_id:
            s, js, _, _ = req(b, "POST", f"{bp}/bills/{bill_id}/status", body={"status": "closed"})
            check("... alice closes it: it says so", s == 200 and js["message"].endswith(" is now closed."), f"{s} {js}")
            s, js, _, _ = req(b, "POST", f"{bp}/bills/{bill_id}/owner", body={"owner": "alice"})
            check("... and gives it to herself", s == 200 and js["message"].endswith(" now belongs to alice."), f"{s} {js}")
            s, js, _, _ = req(b, "POST", f"{bp}/bills/{bill_id}/status", body={"status": "closed"})
            check("... closing it again: a 400, already closed", s == 400 and "already closed" in js["message"], f"{s} {js}")
    else:
        check("a shared biller, to add a bill with through the API", False, "none found")

    # The biller directory (the Billers page), as the frontend reads and writes it.
    nonce = secrets.token_hex(3)
    s, js, _, _ = req(b, "POST", f"{bp}/billers", headers=bob_h,
                      body={"name": f"Api Water {nonce}", "category": "utility", "line1": "PO Box 9", "line2": "",
                            "city": "Boise", "state": "ID", "postal_code": "83702"})
    priv = (js or {}).get("id")
    check(f"POST {bp}/billers as bob: private, paid by check, and it says so",
          s == 200 and priv and "added for you only, paid by check" in js["message"], f"{s} {js}")
    s, js, _, _ = req(b, "GET", f"{bp}/directory", headers=bob_h)
    check(f"{bp}/directory for bob: his biller waiting for review, no directory list, the choices",
          s == 200 and js["admin"] is False and js["rows"] == [] and any(m["id"] == priv for m in js["mine"])
          and {"value": "checking", "label": "Checking"} in js["account_types"] and js["categories"], f"{s} {str(js)[:300]}")
    s, js, _, _ = req(b, "GET", f"{bp}/directory?q=x", headers=bob_h)
    check("... a one-letter search: a 400 that says why", s == 400 and js["error"] == "bad_request", f"{s} {js}")
    s, js, _, _ = req(b, "GET", f"{bp}/directory?status=review")
    mine = [r for r in (js or {}).get("rows", []) if r["id"] == priv]
    check("alice's review list has it, with who added it",
          s == 200 and js["reviewing"] is True and len(mine) == 1 and mine[0]["added_by"] == "bob"
          and mine[0]["electronic"] is False, f"{s} {str(js)[:300]}")
    if priv:
        s, js, _, _ = req(b, "POST", f"{bp}/billers/{priv}/clear",
                          body={"routing_number": "021000022", "account_number": "12345", "account_type": "checking"})
        check("... clearing it with a bad routing number: a 400 naming the biller",
              s == 400 and js["message"].startswith(f"Biller {priv}: "), f"{s} {js}")
        s, js, _, _ = req(b, "POST", f"{bp}/billers/{priv}/clear",
                          body={"routing_number": "021000021", "account_number": "12345", "account_type": "checking"})
        check("... cleared: shared, paid electronically", s == 200 and "shared with everyone" in js["message"], f"{s} {js}")
        s, js, _, _ = req(b, "GET", f"{bp}/directory?q={urllib.parse.quote(f'Api Water {nonce}')}")
        hit = [r for r in (js or {}).get("rows", []) if r["id"] == priv]
        check("... alice's search: electronic, its bank details masked",
              len(hit) == 1 and hit[0]["electronic"] and "12345" not in hit[0]["bank"] and hit[0]["added_by"] == "",
              str(hit)[:300])
        s, js, _, _ = req(b, "POST", f"{bp}/billers/{priv}",
                          body={"name": f"Api Water {nonce}", "category": "utility", "line1": "PO Box 9", "line2": "",
                                "city": "Boise", "state": "ID", "postal_code": "83702", "status": "retired"})
        check("... and retired by an edit", s == 200 and js["message"].endswith(", retired."), f"{s} {js}")
        s, js, _, _ = req(b, "POST", f"{bp}/billers/{priv}/merge", body={"into": "nope"})
        check("... a merge into nothing: a 400 naming the biller",
              s == 400 and js["message"].startswith(f"Biller {priv}: "), f"{s} {js}")

    # Account Management, as the frontend reads and writes it.
    am = "/accounts/api/accounts"
    s, js, _, _ = req(b, "POST", am, body={"kind": "deposit", "name": "API Deposit", "account_type": "savings",
                                           "credit_limit": "", "owner": ""}, headers=bob_h)
    check(f"POST {am} as bob: refused, the Bank opens them (400 that says so)",
          s == 400 and "only admins may open an account" in js["message"].lower(), f"{s} {js}")
    s, js, _, _ = req(b, "POST", am, body={"kind": "deposit", "name": "API Deposit", "account_type": "savings",
                                           "credit_limit": "", "owner": "bob"})
    dep = (js or {}).get("id")
    check(f"POST {am} as alice, for bob: a deposit opened on the type's product, and it says so",
          s == 200 and dep and re.fullmatch(r"Account ACC-\d+ on Basic Savings v\d+ opened\.", js["message"]),
          f"{s} {js}")
    s, js, _, _ = req(b, "POST", am, body={"kind": "credit_card", "name": "API Card", "credit_limit": "lots",
                                           "owner": "bob"})
    check("... a card with a limit that isn't a number: a 400 that says why",
          s == 400 and "credit limit" in js["message"].lower(), f"{s} {js}")
    s, js, _, _ = req(b, "GET", am, headers=bob_h)
    mine = [r for r in (js or {}).get("rows", []) if r["id"] == dep]
    check("... bob's list has it at 0.00, masked, with no admin actions",
          s == 200 and js["admin"] is False and js["currency"] == "USD" and len(mine) == 1
          and mine[0]["balance"] == "0.00" and mine[0]["number"].startswith("X")
          and not (mine[0]["can_freeze"] or mine[0]["can_close"]), f"{s} {str(js)[:300]}")
    if dep:
        s, js, _, _ = req(b, "POST", f"{am}/{dep}/deposit", body={"amount": "25.00", "text": "API cash"})
        check("... alice deposits 25.00 cash: it says what it now holds",
              s == 200 and js["message"].endswith(" now holds 25.00 USD."), f"{s} {js}")
        s, js, _, _ = req(b, "POST", f"{am}/{dep}/deposit", body={"amount": "lots", "text": ""})
        check("... an amount that isn't one: a 400", s == 400 and "amount" in js["message"].lower(), f"{s} {js}")
        s, js, _, _ = req(b, "POST", f"{am}/{dep}/status", body={"status": "frozen"})
        check("... and freezes it", s == 200 and js["message"].endswith(" is now frozen."), f"{s} {js}")
        s, js, _, _ = req(b, "POST", f"{am}/{dep}/status", body={"status": "frozen"})
        check("... again: a 400, already frozen", s == 400 and "already frozen" in js["message"], f"{s} {js}")
    web_product_tests(b, am, bob_h, nonce)

    # Instructions (Funds Transfer, Disbursements, Bill Payment): one API for all three.
    # alice pays from a fresh account with 50.00 in it, so nothing else's balance matters.
    s, js, _, _ = req(b, "POST", am, body={"kind": "deposit", "name": "API Payer", "account_type": "checking",
                                           "credit_limit": "", "owner": ""})
    payer_id = (js or {}).get("id")
    payer = re.search(r"ACC-\d+", (js or {}).get("message", ""))
    payer = payer.group(0) if payer else ""
    if payer_id:
        req(b, "POST", f"{am}/{payer_id}/deposit", body={"amount": "50.00", "text": "API payer"})
    ft = "/money/transfers/api/transfers"
    s, js, _, _ = req(b, "GET", ft)
    froms = [c["account_ref"] for c in (js or {}).get("from_choices", [])]
    tos = (js or {}).get("to_choices", [])
    check(f"GET {ft}: Funds Transfer's list, words and pickers (payments and transfers together)",
          s == 200 and js["slug"] == "transfers" and js["mixed"] is True and js["noun"] == "Transfer"
          and payer in froms and isinstance(js["rows"], list) and js["form_note"],
          f"{s} {str(js)[:300]}")
    home = next((c["account_ref"] for c in tos if c["account_ref"].startswith("EXT-") and "abroad" not in c["label"]),
                None)
    abroad = next((c["account_ref"] for c in tos if "abroad" in c["label"]), None)
    check("... its To picker has a US bank and one abroad (with its fee)", home and abroad, str(tos)[:300])
    key = lambda: "api-" + secrets.token_hex(14)
    new = lambda to, amount, k=None: {"amount": amount, "currency": "USD", "debtor_account": payer,
                                      "creditor_account": to, "reference": "API", "idempotency_key": k or key()}
    s, js, _, _ = req(b, "POST", ft, body=new(home, "lots"))
    check("... an amount that isn't one: a 400 that says why", s == 400 and "amount" in js["message"].lower(),
          f"{s} {js}")
    k = key()
    s, js, _, _ = req(b, "POST", ft, body=new(home, "1.00", k))
    made = (js or {}).get("id")
    check("... 1.00 to a US bank: created, going by the next file",
          s == 200 and js["step"] == "created" and re.fullmatch(r"(Payment|Transfer) #\d+ scheduled for .+\. It's sent to the bank in "
                                                                 r"the next transaction file\.", js["message"]),
          f"{s} {js}")
    s, js, _, _ = req(b, "POST", ft, body=new(home, "1.00", k))
    check("... the same form again (its key): the same one, not a second",
          s == 200 and js.get("id") == made, f"{s} {js} (first {made})")
    if made:
        not_sent_yet(made)
    s, js, _, _ = req(b, "GET", ft + "?status=pending")
    mine = [r for r in (js or {}).get("rows", []) if r["id"] == made]
    check("... it's pending, from the payer to the US bank, cancellable",
          s == 200 and len(mine) == 1 and mine[0]["from"]["account_ref"] == payer
          and mine[0]["to"]["account_ref"] == home and mine[0]["can_cancel"] and mine[0]["kind"] in ("Payment", "Transfer"),
          f"{s} {mine}")
    s, js, _, _ = req(b, "POST", f"{ft}/{made}/cancel", body={})
    check("... cancelled", s == 200 and js["message"] == f"Transfer #{made} is now cancelled.", f"{s} {js}")
    s, js, _, _ = req(b, "POST", f"{ft}/{made}/cancel", body={})
    check("... again: a 400, already cancelled", s == 400 and "already cancelled" in js["message"], f"{s} {js}")
    # The payment date: the picker's bounds, a date chosen, and the list shows it.
    s, js, _, _ = req(b, "GET", ft)
    today = eastern_today()
    check("... the date picker's bounds: the next weekday, 5 weekdays by check, a year on",
          s == 200 and js["earliest"] == str(add_weekdays(today, 1))
          and js["earliest_check"] == str(add_weekdays(today, 5))
          and js["latest"] == str(today + datetime.timedelta(days=366)), f"{s} {str(js)[-200:]}")
    later = add_weekdays(today, 7)
    s, js, _, _ = req(b, "POST", ft, body={**new(home, "1.50"), "payment_date": str(later)})
    dated = (js or {}).get("id")
    check("... a payment date chosen: kept", s == 200 and dated
          and broker("GET", f"/v1/transactions/{dated}", user="alice")[1].get("payment_date") == str(later), f"{s} {js}")
    rows = req(b, "GET", ft + "?status=pending")[1]["rows"]
    check("... and the list shows it", any(r["id"] == dated and r["payment_date"] == later.strftime("%a %-d %b %Y")
                                           for r in rows), str([r for r in rows if r["id"] == dated])[:200])
    s, js, _, _ = req(b, "POST", ft, body={**new(home, "1.50"), "payment_date": "next week"})
    check("... one that isn't a date: a 400 that says why", s == 400 and "isn't a date" in js["message"], f"{s} {js}")
    if dated:
        req(b, "POST", f"{ft}/{dated}/cancel", body={})
    s, js, _, _ = req(b, "GET", "/money/bill-payments/api/bill-payments")
    checks = [c for c in (js or {}).get("to_choices", []) if c["by_check"]]
    check("... Bill Payment marks the billers paid by check (later dates)",
          s == 200 and checks and all(c["account_ref"].startswith("BIL-") for c in checks), f"{s} {checks}")
    s, js, _, _ = req(b, "POST", ft, body={**new(abroad, "10.00"), "payment_date": str(later)})
    check("... abroad: the quote carries the date to confirm", s == 200 and js["step"] == "quote"
          and js["quote"]["payment_date"] == str(later), f"{s} {str(js)[:200]}")
    s, js, _, _ = req(b, "POST", ft, body=new(abroad, "10.00"))
    q = (js or {}).get("quote") or {}
    check("... 10.00 abroad: a quote to confirm, with the fee and the total",
          s == 200 and js["step"] == "quote" and q.get("send") == "10.00" and q.get("source_currency") == "USD"
          and q.get("total") not in (None, "10.00") and q.get("debtor_account") == payer, f"{s} {js}")
    confirm = {f: q.get(f, "") for f in ("quote_id", "amount_minor", "currency", "debtor_account",
                                         "creditor_account", "reference", "idempotency_key")}
    s, js, _, _ = req(b, "POST", f"{ft}/confirm", body=confirm)
    check("... confirmed: created", s == 200 and js["step"] == "created" and re.match(r"(Payment|Transfer) #\d+ scheduled for", js["message"]),
          f"{s} {js}")
    s, js, _, _ = req(b, "POST", f"{ft}/confirm", body={**confirm, "idempotency_key": key()})
    check("... that quote again, as a new payment: used, so a fresh quote that says why",
          s == 200 and js["step"] == "quote" and js["quote"]["quote_id"] != confirm["quote_id"]
          and "used already" in (js["notice"] or ""), f"{s} {js}")
    for path, slug, mixed in (("/money/disbursements/api/disbursements", "disbursements", False),
                              ("/money/bill-payments/api/bill-payments", "bill-payments", False)):
        s, js, _, _ = req(b, "GET", path)
        check(f"GET {path}: its own list and words", s == 200 and js["slug"] == slug and js["mixed"] is mixed,
              f"{s} {str(js)[:200]}")
    s, js, _, _ = req(b, "GET", ft, headers=bob_h)
    check("... bob's Funds Transfer pickers never offer alice's payer",
          s == 200 and payer not in [c["account_ref"] for c in js["from_choices"]], f"{s}")

    # An account's statement, as the frontend reads it: one with lines, not bob's.
    row = psql("SELECT b.id || ' ' || b.account_ref FROM bank_accounts b WHERE b.kind = 'deposit' "
               "AND b.owner <> 'bob' AND EXISTS (SELECT 1 FROM ledger_lines l WHERE l.account = b.account_ref) "
               "ORDER BY b.id LIMIT 1")
    if row:
        aid, aref = row.split()
        s, js, _, _ = req(b, "GET", f"/accounts/api/accounts/{aid}")
        lines = (js or {}).get("lines", [])
        check("/accounts/api/accounts/{id}: the account and its lines, each with its balance after",
              s == 200 and js["account"]["account_ref"] == aref and js["account"]["number"].startswith("X")
              and js["account"]["balance_label"] == "Balance" and js["limit"] == 100 and lines
              and all(l["at"] and l["what"] and l["amount"] and l["balance"] for l in lines), f"{s} {str(js)[:300]}")
        s, js, _, _ = req(b, "GET", f"/accounts/api/accounts/{aid}", headers={"cookie": f"__Host-session={bob}"})
        check("... someone else's is 404 (JSON)", s == 404 and js["error"] == "not_found", f"{s} {js}")
    else:
        check("an account with a statement, to read through the API", False, "none found")
    s, js, _, _ = req(b, "GET", "/accounts/api/accounts/999999999")
    check("... one that isn't there is 404", s == 404 and js["error"] == "not_found", f"{s} {js}")

    s, js, _, _ = req(b, "GET", "/money/api/activity?actor=no%20good")
    check("a name that isn't one: 400 bad_request, in the page's words",
          s == 400 and js["error"] == "bad_request" and js["message"] == "That isn't a user name.", f"{s} {js}")

    # Identity's "Your account", as the frontend reads and writes it: as erin, added just
    # for this, since changing a password (or signing out everywhere) ends her sessions.
    ya = "/identity/api/account"
    s, js, _, loc = req(b, "GET", ya, anon=True, exact=True)
    check(f"GET {ya} without a session: 401 sign_in, not a redirect",
          s == 401 and not loc and (js or {}).get("error") == "sign_in", f"{s} {loc} {js}")
    erin_pw = secrets.token_urlsafe(18)
    s, _, _ = ident("POST", "/identity/api/users", cookie=SESSION,
                    body={"name": "erin", "role": "user", "password": erin_pw, "confirm_password": erin_pw})
    erin, erin2 = session_for("erin", erin_pw), session_for("erin", erin_pw)
    e_h = {"cookie": f"__Host-session={erin}"}
    s, js, _, _ = req(b, "GET", ya, headers=e_h, exact=True)
    listed = (js or {}).get("sessions", [])
    here = [x for x in listed if x["current"]]
    other = next((x["id"] for x in listed if not x["current"]), None)
    check("... erin's: who, her two sessions (this one marked), the shortest password",
          s == 200 and js["user"] == "erin" and js["role"] == "user" and len(js["sessions"]) == 2
          and len(here) == 1 and js["min_len"] >= 8 and LAST_HEADERS.get("cache-control") == "no-store",
          f"{s} {js}")
    s, js, _, _ = req(b, "GET", "/identity/api/app", headers=e_h, exact=True)
    check("/identity/api/app: Identity's header, no Users link for a user",
          s == 200 and js["name"] == "Identity" and js["base"] == "/identity" and js["nav"] == [], f"{s} {js}")
    s, js, _, _ = req(b, "POST", f"{ya}/sessions/{here[0]['id'] if here else 0}/end", body={}, headers=e_h,
                      exact=True)
    check("... ending this browser's own session here: a 400 (that's signing out)",
          s == 400 and "sign out" in js["message"], f"{s} {js}")
    s, js, _, _ = req(b, "POST", f"{ya}/sessions/{other}/end", body={}, headers=e_h, exact=True)
    check("... ending her other one: done", s == 200 and js["message"] == "That session has ended.", f"{s} {js}")
    s, _, _, _ = req(b, "GET", ya, headers={"cookie": f"__Host-session={erin2}"}, exact=True)
    check("... and that one is signed out now (401)", s == 401, f"{s}")
    s, js, _, _ = req(b, "POST", f"{ya}/password", form={"current_password": erin_pw}, headers=e_h, exact=True)
    check("... a password change that isn't JSON: 415", s == 415 and js["error"] == "json_only", f"{s} {js}")
    new_pw = secrets.token_urlsafe(18)
    pw = lambda cur, new, again: {"current_password": cur, "new_password": new, "confirm_password": again}
    s, js, _, _ = req(b, "POST", f"{ya}/password", body=pw(erin_pw, new_pw, new_pw + "x"), headers=e_h, exact=True)
    check("... new passwords that don't match: a 400 that says so", s == 400 and "don't match" in js["message"],
          f"{s} {js}")
    s, js, _, _ = req(b, "POST", f"{ya}/password", body=pw("not-" + erin_pw, new_pw, new_pw), headers=e_h,
                      exact=True)
    check("... the wrong current password: a 400", s == 400 and js["error"] == "bad_request", f"{s} {js}")
    s, js, _, _ = req(b, "POST", f"{ya}/password", body=pw(erin_pw, new_pw, new_pw), headers=e_h, exact=True)
    fresh = session_of(LAST_HEADERS)
    check("... changed: says so, with a fresh session cookie for this browser",
          s == 200 and js["message"].startswith("Password changed.") and fresh and fresh != erin, f"{s} {js}")
    s, _, _, _ = req(b, "GET", ya, headers=e_h, exact=True)
    check("... the old session ended with it", s == 401, f"{s}")
    s, js, _, _ = req(b, "GET", ya, headers={"cookie": f"__Host-session={fresh}"}, exact=True)
    check("... the fresh one works", s == 200 and js["user"] == "erin", f"{s} {js}")
    check("... and the new password signs in", session_for("erin", new_pw) is not None, "refused")
    s, js, _, _ = req(b, "POST", f"{ya}/sign-out-everywhere", body={}, headers={"cookie": f"__Host-session={fresh}"},
                      exact=True)
    check("... sign out everywhere: done, and the cookie cleared",
          s == 200 and "Max-Age=0" in LAST_HEADERS.get("set-cookie", ""), f"{s} {js}")
    s, _, _, _ = req(b, "GET", ya, headers={"cookie": f"__Host-session={fresh}"}, exact=True)
    check("... after which that session is over too", s == 401, f"{s}")

    # Identity's Users, as the frontend reads and writes it (admins only): adding frida,
    # changing her, setting her password.
    us = "/identity/api/users"
    s, js, _, loc = req(b, "GET", us, anon=True, exact=True)
    check(f"GET {us} without a session: 401 sign_in", s == 401 and not loc and (js or {}).get("error") == "sign_in",
          f"{s} {loc} {js}")
    s, js, _, _ = req(b, "GET", us, headers={"cookie": f"__Host-session={bob}"}, exact=True)
    check("... as bob (a user): 403 admins_only", s == 403 and (js or {}).get("error") == "admins_only", f"{s} {js}")
    s, js, _, _ = req(b, "POST", us, body={"name": "x", "role": "admin", "password": "p" * 20,
                                           "confirm_password": "p" * 20},
                      headers={"cookie": f"__Host-session={bob}"}, exact=True)
    check("... nor may bob add anyone (403)", s == 403, f"{s} {js}")
    s, js, _, _ = req(b, "GET", us, exact=True)
    me = next((u for u in (js or {}).get("users", []) if u["is_me"]), {})
    check("as alice: everyone by name, alice marked, the shortest password, not kept",
          s == 200 and js["me"] == "alice" and me.get("name") == "alice" and js["min_len"] >= 8
          and LAST_HEADERS.get("cache-control") == "no-store", f"{s} {js}")
    frida_pw = secrets.token_urlsafe(18)
    new = lambda pw, again: {"name": "frida", "role": "user", "password": pw, "confirm_password": again}
    s, js, _, _ = req(b, "POST", us, form=new(frida_pw, frida_pw), exact=True)
    check("... adding someone with a form post: 415", s == 415 and js["error"] == "json_only", f"{s} {js}")
    s, js, _, _ = req(b, "POST", us, body=new(frida_pw, frida_pw + "x"), exact=True)
    check("... passwords that don't match: a 400 that says so", s == 400 and "don't match" in js["message"],
          f"{s} {js}")
    s, js, _, _ = req(b, "POST", us, body=new(frida_pw, frida_pw), exact=True)
    check("... frida added", s == 200 and js["message"] == "frida added.", f"{s} {js}")
    s, js, _, _ = req(b, "POST", us, body=new(frida_pw, frida_pw), exact=True)
    check("... again: a 400, there's already a frida", s == 400 and "already" in js["message"], f"{s} {js}")
    s, js, _, _ = req(b, "GET", us, exact=True)
    frida = next((u for u in (js or {}).get("users", []) if u["name"] == "frida"), {})
    check("... listed as an active user", frida.get("role") == "user" and frida.get("active") is True, str(frida))
    s, js, _, _ = req(b, "POST", f"{us}/{me.get('id')}", body={"to": "disable"}, exact=True)
    check("... alice can't disable herself (400)", s == 400 and "yourself" in js["message"], f"{s} {js}")
    s, js, _, _ = req(b, "POST", f"{us}/{frida.get('id')}", body={"to": "sideways"}, exact=True)
    check("... a change that isn't one: 400", s == 400 and js["error"] == "bad_request", f"{s} {js}")
    s, js, _, _ = req(b, "POST", f"{us}/{frida.get('id')}", body={"to": "admin"}, exact=True)
    check("... frida made an admin", s == 200 and js["message"] == "frida changed.", f"{s} {js}")
    frida_s = session_for("frida", frida_pw)
    frida_pw2 = secrets.token_urlsafe(18)
    s, js, _, _ = req(b, "POST", f"{us}/{frida.get('id')}/password",
                      body={"password": frida_pw2, "confirm_password": frida_pw2}, exact=True)
    check("... her password set", s == 200 and js["message"] == "frida's password set; their sessions have ended.",
          f"{s} {js}")
    s, _, _, _ = req(b, "GET", us, headers={"cookie": f"__Host-session={frida_s}"}, exact=True)
    check("... which ended her session", s == 401, f"{s}")
    check("... and the new one signs in", session_for("frida", frida_pw2) is not None, "refused")
    s, js, _, _ = req(b, "POST", f"{us}/999999", body={"to": "enable"}, exact=True)
    check("... no such user: 400 in the page's words", s == 400 and js["message"] == "There's no such user.",
          f"{s} {js}")


def ident(method, path, form=None, cookie=None, headers=None, port=None, body=None):
    """A request to Identity: (status, headers (lower-cased), text). No Basic sign-in."""
    h = dict(headers or {})
    if cookie:
        h["cookie"] = f"__Host-session={cookie}"
    data = None
    if form is not None:
        data = urllib.parse.urlencode(form, encoding="utf-8").encode()
        h["content-type"] = "application/x-www-form-urlencoded"
    elif body is not None:
        data = json.dumps(body).encode()
        h["content-type"] = "application/json"
    c = http.client.HTTPConnection("127.0.0.1", port or P["identity"], timeout=30)
    c.request(method, path, body=data, headers=h)
    r = c.getresponse()
    # Pages are compared as text: undo the HTML escaping (don&#39;t -> don't).
    out = r.status, {k.lower(): v for k, v in r.getheaders()}, html.unescape(r.read().decode("utf-8", "replace"))
    c.close()
    bodies.append(out[2])
    return out


def session_of(hdrs):
    """The token in a Set-Cookie for the session, or None."""
    m = re.match(r"__Host-session=([A-Za-z0-9_-]+);", hdrs.get("set-cookie", ""))
    return m.group(1) if m else None


def identity_cmd(args, env, stdin=None):
    e = dict(os.environ, RUST_LOG="info", **env)
    return subprocess.run([os.path.join(BIN, "identity" + EXE)] + args, env=e, input=stdin,
                          capture_output=True, text=True, encoding="utf-8", timeout=120)


def ipsql(sql):
    """psql as the admin, in Identity's database."""
    out = subprocess.run(["docker", "exec", DB_CONTAINER, "psql", "-U", "payments", "identity",
                          "-tAc", sql], capture_output=True, text=True, encoding="utf-8")
    if out.returncode != 0:
        raise RuntimeError(out.stderr)
    return out.stdout.strip()


IKEYS = {}       # from `identity keygen`, made in boot()
IDENT_ENV = {}   # how Identity was started
IDENT_URL = ""   # Identity's database, as its own role


def identity_setup(alice_pw):
    global IDENT_ENV, IDENT_URL
    start("Identity: database and keys")
    keys = IKEYS
    check("`identity keygen` prints a signing key, public key, check token and DB password",
          set(keys) == {"IDENTITY_SIGNING_KEY", "IDENTITY_PUBLIC_KEY", "SESSION_CHECK_TOKEN",
                        "IDENTITY_DB_PASSWORD"}, str(sorted(keys)))
    pw = keys["IDENTITY_DB_PASSWORD"]
    out = identity_cmd(["migrate"], dict(DATABASE_URL=ADMIN_URL, IDENTITY_DB_PASSWORD=pw))
    log = out.stdout + out.stderr
    check("`identity migrate` creates its database and role", out.returncode == 0 and
          "database identity created" in log and "role identity created" in log, log[-400:])
    copied = int(ipsql("SELECT count(*) FROM users"))
    in_broker = int(psql("SELECT count(*) FROM retired_users"))
    check("... and copies every user an older Broker had (from its retired users table)",
          copied == in_broker == 1, f"{copied} vs {in_broker}")
    same = psql("SELECT string_agg(name || role || active || password_hash, ',' ORDER BY name) FROM retired_users")
    check("... with their roles, status and password hashes as they are",
          same == ipsql("SELECT string_agg(name || role || active || password_hash, ',' ORDER BY name) FROM users"))
    out = identity_cmd(["migrate"], dict(DATABASE_URL=ADMIN_URL, IDENTITY_DB_PASSWORD=pw))
    log = out.stdout + out.stderr
    check("running it again changes nothing", out.returncode == 0 and "role identity updated" in log
          and f"0 added or updated, {copied} already current" in log, log[-300:])
    id_url = (ADMIN_URL.replace("postgres://payments:regress@", f"postgres://identity:{pw}@")
              .replace("/payments?", "/identity?"))
    env = dict(DATABASE_URL=id_url, PORT=str(P["identity"]), IDENTITY_SIGNING_KEY=keys["IDENTITY_SIGNING_KEY"],
               SESSION_CHECK_TOKEN=keys["SESSION_CHECK_TOKEN"], RETURN_PREFIXES="/identity/,/money,/accounts",
               # Behind the Bank, which says who the browser is in X-Forwarded-For.
               BEHIND_PROXY="true")

    def as_role(user, password, db, sql):
        return subprocess.run(["docker", "exec", "-e", f"PGPASSWORD={password}", DB_CONTAINER, "psql",
                               f"host=127.0.0.1 user={user} dbname={db} sslmode=require", "-tAc", sql],
                              capture_output=True, text=True, encoding="utf-8")
    r = as_role("identity", pw, "identity", "DELETE FROM users")
    check("the identity role can't delete users", r.returncode != 0 and "permission denied" in r.stderr, r.stderr[-120:])
    r = as_role("identity", pw, "identity", "UPDATE audit_log SET actor = 'x'")
    check("... or rewrite its audit log", r.returncode != 0 and "permission denied" in r.stderr, r.stderr[-120:])
    r = as_role("identity", pw, "payments", "SELECT 1")
    check("... or connect to the Broker's database", r.returncode != 0, r.stderr[-120:])
    r = as_role("broker", BROKER_DB_PASSWORD, "identity", "SELECT 1")
    check("the broker role can't connect to Identity's", r.returncode != 0, r.stderr[-120:])
    out = identity_cmd(["add-admin", "ida"], dict(DATABASE_URL=id_url), stdin="identity-admin-pass-0123\n")
    check("`identity add-admin` creates an admin", out.returncode == 0 and "ida is an admin" in out.stderr,
          (out.stdout + out.stderr)[-200:])
    out = identity_cmd(["add-admin", "alice"], dict(DATABASE_URL=id_url), stdin=alice_pw + "\n")
    check("... alice too, the admin the tests sign in as", out.returncode == 0, (out.stdout + out.stderr)[-200:])
    out = identity_cmd(["add-admin", "alice"], dict(DATABASE_URL=id_url), stdin=secrets.token_urlsafe(18) + "\n")
    check("... and won't replace an existing user", out.returncode != 0 and "already" in out.stderr,
          (out.stdout + out.stderr)[-200:])
    out = identity_cmd(["add-admin", "eve"], dict(DATABASE_URL=id_url), stdin="short\n")
    check("... or take a short password", out.returncode != 0 and "16" in out.stderr, (out.stdout + out.stderr)[-200:])

    launch("identity", "identity", env)
    check("Identity starts as the identity role", wait_up(P["identity"]))
    IDENT_ENV, IDENT_URL = env, id_url



def identity_tests():
    keys, env = IKEYS, IDENT_ENV
    # Earlier sections sign alice in and change users too: count only what happens here.
    mark = ipsql("SELECT coalesce(max(id), 0) FROM audit_log")
    start("Identity: sign-in")
    check("the sessions table is UNLOGGED (no WAL; emptied after a crash)",
          ipsql("SELECT relpersistence FROM pg_class WHERE relname = 'sessions'") == "u")
    alice_pw = base64.b64decode(WEB_AUTH.split()[1]).decode().split(":", 1)[1]
    s, _, _, loc = req(P["bank"], "GET", "/identity/account", anon=True)
    check("a page without a session sends the browser to sign in, and back after",
          s in (302, 303, 307) and loc == "/identity/sign-in?return=/identity/account", f"{s} {loc}")
    s, _, page = ident("GET", "/identity/sign-in?return=/money/payments")
    check("the sign-in page remembers where to go back to",
          s == 200 and 'name="return" value="/money/payments"' in page, str(s))
    s, h, page = ident("POST", "/identity/sign-in", form={"name": "alice", "password": "wrong-" + alice_pw,
                                                          "return": "/money/payments"})
    check("a wrong password: no session", s == 401 and "set-cookie" not in h and "don't match" in page, str(s))
    s, h, page = ident("POST", "/identity/sign-in", form={"name": "nobody-at-all", "password": alice_pw})
    check("an unknown name gets the same answer", s == 401 and "set-cookie" not in h and "don't match" in page)
    s, h, _ = ident("POST", "/identity/sign-in", form={"name": "alice", "password": alice_pw,
                                                       "return": "/money/payments?status=pending"},
                    headers={"user-agent": "regression-browser", "sec-fetch-site": "same-origin"})
    cookie = h.get("set-cookie", "")
    alice = session_of(h)
    check("an admin signs in with their password", s == 303 and alice is not None, f"{s} {cookie}")
    check("... and goes back where they were", h.get("location") == "/money/payments?status=pending",
          h.get("location"))
    check("the cookie is __Host-, Secure, HttpOnly, SameSite=Strict, Path=/, no Domain or Max-Age",
          all(p in cookie for p in ("Path=/", "Secure", "HttpOnly", "SameSite=Strict"))
          and "Domain" not in cookie and "Max-Age" not in cookie, cookie)
    check("the session table holds the token's SHA-256, not the token",
          ipsql(f"SELECT count(*) FROM sessions WHERE token_hash = sha256(convert_to('{alice}', 'UTF8'))") == "1"
          and ipsql(f"SELECT count(*) FROM sessions WHERE encode(token_hash, 'escape') LIKE '%{alice[:20]}%'") == "0")
    check("the sign-in is in Identity's audit log",
          ipsql(f"SELECT count(*) FROM audit_log WHERE id > {mark} AND actor = 'alice' AND action = 'session.start'") == "1")
    for bad in ("https://evil.example/", "//evil.example/", "/\\evil.example", "/payments-elsewhere"):
        s, h, _ = ident("POST", "/identity/sign-in", form={"name": "ida", "password": "identity-admin-pass-0123",
                                                           "return": bad})
        check(f"return={bad!r} is ignored: to the Bank's home page",
              s == 303 and h.get("location") == "/", f"{s} {h.get('location')}")
    s, h, _ = ident("GET", "/identity/sign-in?return=/money/x", cookie=alice)
    check("already signed in: the sign-in page carries straight on", s in (302, 303) and h.get("location") == "/money/x",
          f"{s} {h.get('location')}")
    s, _, text = ident("GET", "/identity/api/account", cookie=alice)
    js = json.loads(text) if s == 200 else {}
    check("the account page knows who you are", s == 200 and js["user"] == "alice"
          and any(x["current"] and "regression-browser" in x["browser"] for x in js["sessions"]), f"{s} {text[:200]}")
    s, _, _ = ident("POST", "/identity/sign-in", form={"name": "alice", "password": alice_pw},
                    headers={"sec-fetch-site": "cross-site"})
    check("a sign-in form sent from another site is refused (403)", s == 403, str(s))
    s, _, _ = ident("POST", "/identity/api/account/sign-out-everywhere", cookie=alice, body={},
                    headers={"sec-fetch-site": "same-site"})
    check("... and so is any write from another app on the same site (403)", s == 403, str(s))

    start("Identity: checking a session")
    tok = keys["SESSION_CHECK_TOKEN"]
    auth = {"authorization": f"Bearer {tok}"}
    s, _, _ = ident("POST", "/internal/sessions/validate", body={"session": alice})
    check("a check without SESSION_CHECK_TOKEN is refused (401)", s == 401, str(s))
    s, _, _ = ident("POST", "/internal/sessions/validate", body={"session": alice},
                    headers={"authorization": "Bearer " + "x" * 43})
    check("... and with the wrong one (401)", s == 401, str(s))
    s, _, text = ident("POST", "/internal/sessions/validate", body={"session": alice}, headers=auth)
    js = json.loads(text) if s == 200 else {}
    check("a good session: who, role, when it ends, and an identity token",
          s == 200 and js.get("user") == "alice" and js.get("role") == "admin" and js.get("expires_at")
          and js.get("token", "").startswith("v4.public."), f"{s} {text[:200]}")
    for label, session in (("an unknown token", "A" * 43), ("garbage", "not-a-token"), ("nothing", "")):
        s, _, _ = ident("POST", "/internal/sessions/validate", body={"session": session}, headers=auth)
        check(f"{label} isn't a session (401)", s == 401, str(s))

    start("Identity: 20 minutes since the last activity")
    sid = ipsql(f"SELECT id FROM sessions WHERE token_hash = sha256(convert_to('{alice}', 'UTF8'))")
    ipsql(f"UPDATE sessions SET last_seen_at = now() - interval '5 minutes', "
          f"expires_at = now() + interval '15 minutes' WHERE id = {sid}")
    ident("POST", "/internal/sessions/validate", body={"session": alice}, headers=auth)
    left = float(ipsql(f"SELECT extract(epoch FROM expires_at - now()) FROM sessions WHERE id = {sid}"))
    check("using a session moves its end to 20 minutes from now", 1180 < left <= 1200, str(left))
    ipsql(f"UPDATE sessions SET last_seen_at = now() - interval '10 seconds', "
          f"expires_at = now() + interval '5 minutes' WHERE id = {sid}")
    ident("POST", "/internal/sessions/validate", body={"session": alice}, headers=auth)
    left = float(ipsql(f"SELECT extract(epoch FROM expires_at - now()) FROM sessions WHERE id = {sid}"))
    check("... but writes at most once a minute", left < 301, str(left))
    ipsql(f"UPDATE sessions SET last_seen_at = now() - interval '21 minutes', "
          f"expires_at = now() - interval '1 minute' WHERE id = {sid}")
    s, _, _ = ident("POST", "/internal/sessions/validate", body={"session": alice}, headers=auth)
    check("20 minutes idle: the session is over (401)", s == 401, str(s))
    s, _, _, loc = req(P["bank"], "GET", "/identity/users", headers={"cookie": f"__Host-session={alice}"})
    check("... and its pages send the browser to sign in again",
          s in (302, 303) and loc.startswith("/identity/sign-in?return=/identity/users"), f"{s} {loc}")
    s, h, text = ident("POST", "/identity/api/account/password", cookie=alice,
                       body={"current_password": alice_pw, "new_password": "x" * 20, "confirm_password": "x" * 20})
    check("a change sent after it ended isn't carried out (401 sign_in)",
          s == 401 and '"sign_in"' in text, f"{s} {text[:120]}")
    s, _, page = ident("GET", "/identity/sign-in?return=/identity/account&expired=1")
    check("... with a notice saying so", "wasn't done" in page)

    start("Identity: 12 hours after signing in, however busy")
    busy = session_for("alice", alice_pw)
    sid = ipsql(f"SELECT id FROM sessions WHERE token_hash = sha256(convert_to('{busy}', 'UTF8'))")
    # A session from before the last password change doesn't count: move that back too,
    # for this section only.
    changed = ipsql("SELECT password_changed_at FROM users WHERE name = 'alice'")
    ipsql("UPDATE users SET password_changed_at = now() - interval '13 hours' WHERE name = 'alice'")
    ipsql(f"UPDATE sessions SET created_at = now() - interval '11 hours 55 minutes', "
          f"last_seen_at = now() - interval '2 minutes' WHERE id = {sid}")
    s, _, _ = ident("POST", "/internal/sessions/validate", body={"session": busy}, headers=auth)
    left = float(ipsql(f"SELECT extract(epoch FROM expires_at - now()) FROM sessions WHERE id = {sid}"))
    check("near 12 hours, using it moves its end only to 12 hours after it began",
          s == 200 and 0 < left <= 300, f"{s} {left}")
    ipsql(f"UPDATE sessions SET created_at = now() - interval '12 hours 1 minute', "
          f"last_seen_at = now(), expires_at = now() + interval '20 minutes' WHERE id = {sid}")
    s, _, _ = ident("POST", "/internal/sessions/validate", body={"session": busy}, headers=auth)
    check("past 12 hours it's over, even used a moment ago (401)", s == 401, str(s))
    ipsql(f"UPDATE users SET password_changed_at = '{changed}' WHERE name = 'alice'")

    start("Identity: signing out, roles, disabled users")

    def sign_in(name, password):
        s, h, _ = ident("POST", "/identity/sign-in", form={"name": name, "password": password})
        return session_of(h)

    def good(session):
        return ident("POST", "/internal/sessions/validate", body={"session": session}, headers=auth)[0] == 200

    alice = sign_in("alice", alice_pw)
    s, h, _ = ident("POST", "/identity/sign-out", cookie=alice)
    check("sign out: back to sign-in, cookie cleared",
          s == 303 and "signed_out=1" in h.get("location", "") and "Max-Age=0" in h.get("set-cookie", ""),
          f"{s} {h}")
    check("... and the session is over", not good(alice))
    bob = sign_in("bob", BOB_PW)
    check("bob (role user) signs in", bob is not None and good(bob))
    s, _, _ = ident("GET", "/identity/api/users", cookie=bob)
    check("... but isn't let in to the users page (403)", s == 403, str(s))
    alice = sign_in("alice", alice_pw)
    s, _, text = ident("GET", "/identity/api/users", cookie=alice)
    names = {u["name"] for u in json.loads(text)["users"]} if s == 200 else set()
    check("an admin sees every user", s == 200 and {"bob", "ida"} <= names, str(s))
    bob_id = ipsql("SELECT id FROM users WHERE name = 'bob'")
    s, _, text = ident("POST", f"/identity/api/users/{bob_id}", cookie=alice, body={"to": "disable"})
    check("an admin disables bob", s == 200 and "bob changed." in text, f"{s} {text[:120]}")
    check("... and his session ends at once", not good(bob))
    check("... and he can't sign in", sign_in("bob", BOB_PW) is None)
    s, _, _ = ident("POST", f"/identity/api/users/{bob_id}", cookie=alice, body={"to": "enable"})
    bob = sign_in("bob", BOB_PW)
    check("re-enabled, he signs in again", s == 200 and bob is not None and good(bob))
    alice_id = ipsql("SELECT id FROM users WHERE name = 'alice'")
    s, _, text = ident("POST", f"/identity/api/users/{alice_id}", cookie=alice, body={"to": "disable"})
    check("an admin can't disable themselves", s == 400 and "can't disable yourself" in text, f"{s} {text[:120]}")
    check("Identity logs each change",
          ipsql(f"SELECT count(*) FROM audit_log WHERE id > {mark} AND actor = 'alice' AND action = 'user.change'") == "2")

    start("Identity: changing your password ends your other sessions")
    second = sign_in("bob", BOB_PW)
    new_pw = secrets.token_urlsafe(18)
    s, h, _ = ident("POST", "/identity/api/account/password", cookie=bob,
                    body={"current_password": "wrong-" + BOB_PW, "new_password": new_pw, "confirm_password": new_pw})
    check("the wrong current password changes nothing", s == 400 and good(bob) and good(second), str(s))
    s, h, text = ident("POST", "/identity/api/account/password", cookie=bob,
                       body={"current_password": BOB_PW, "new_password": new_pw, "confirm_password": new_pw})
    fresh = session_of(h)
    check("bob changes his password and this browser gets a fresh session",
          s == 200 and fresh and fresh != bob and good(fresh), f"{s} {text[:120]}")
    check("... his other session is over", not good(second))
    check("... and so is the one he used to change it", not good(bob))
    check("... the old password no longer works", sign_in("bob", BOB_PW) is None)
    check("... the new one does", sign_in("bob", new_pw) is not None)
    # Later areas still act as bob.
    USER_PW["bob"] = new_pw
    _ID_TOKENS.pop("bob", None)
    def others(session):
        s, _, text = ident("GET", "/identity/api/account", cookie=session)
        return s, [x["id"] for x in json.loads(text)["sessions"] if not x["current"]] if s == 200 else []

    s, other = others(fresh)
    check("the account page lists his other sessions", s == 200 and len(other) == 1, str(other))
    s, _, _ = ident("POST", f"/identity/api/account/sessions/{other[0]}/end", cookie=fresh, body={}) \
        if other else (0, 0, 0)
    check("... and ends one", s == 200 and others(fresh)[1] == [], str(s))
    s, _, _ = ident("POST", f"/identity/api/account/sessions/{sid}/end", cookie=fresh, body={})
    check("ending someone else's session does nothing", ipsql(f"SELECT revoked_at IS NULL FROM sessions WHERE id = {sid}")
          in ("t", ""), str(s))
    s, h, _ = ident("POST", "/identity/api/account/sign-out-everywhere", cookie=fresh, body={})
    check("sign out everywhere", s == 200 and not good(fresh) and "Max-Age=0" in h.get("set-cookie", ""), str(s))

    start("Identity: the sweep")
    live = sign_in("ida", "identity-admin-pass-0123")
    before = int(ipsql("SELECT count(*) FROM sessions"))
    stale = int(ipsql("SELECT count(*) FROM sessions s JOIN users u ON u.id = s.user_id WHERE "
                      "s.expires_at <= now() OR s.revoked_at IS NOT NULL OR NOT u.active "
                      "OR s.created_at < u.password_changed_at"))
    env2 = dict(env, PORT=str(P["identity2"]))
    launch("identity2", "identity", env2)  # a second replica: it sweeps at start-up
    check("a second Identity starts", wait_up(P["identity2"]))
    after = int(ipsql("SELECT count(*) FROM sessions"))
    check("it sweeps expired and stale sessions away at start-up",
          stale > 0 and after == before - stale, f"{before} - {stale} -> {after}")
    check("... and keeps the good ones", good(live))
    log = re.sub(r"\x1b\[[0-9;]*m", "", open(os.path.join(WORK, "identity2.log"), encoding="utf-8", errors="replace").read())
    check("... and logs how many", f"removed={stale}" in log, log[-300:])
    s, _, _ = ident("POST", "/internal/sessions/validate", body={"session": live}, headers=auth, port=P["identity2"])
    check("either replica checks the same sessions", s == 200, str(s))

    start("Identity: guessing the password with a session")
    ida_pw, ida_new = "identity-admin-pass-0123", secrets.token_urlsafe(18)
    for _ in range(6):
        s, _, text = ident("POST", "/identity/api/account/password", cookie=live,
                           body={"current_password": "nope-" + ida_pw, "new_password": "short",
                                 "confirm_password": "short"})
    check("a new password that breaks the rules costs no try: still the rule (400), six times over",
          s == 400 and "Too many" not in text, f"{s} {text[:160]}")
    for _ in range(5):
        s, _, text = ident("POST", "/identity/api/account/password", cookie=live,
                           body={"current_password": "nope-" + ida_pw, "new_password": ida_new,
                                 "confirm_password": ida_new})
    check("a wrong current password says so (400)", s == 400 and "isn't right" in text, f"{s} {text[:160]}")
    s, _, text = ident("POST", "/identity/api/account/password", cookie=live,
                       body={"current_password": ida_pw, "new_password": ida_new, "confirm_password": ida_new})
    check("five wrong: the sixth waits, even with the right one (400, too many)",
          s == 400 and "Too many wrong passwords" in text and good(live), f"{s} {text[:160]}")
    check("... the password unchanged",
          ipsql("SELECT count(*) FROM audit_log WHERE action = 'user.password' AND actor = 'ida'") == "0")
    s, _, page = ident("POST", "/identity/sign-in", form={"name": "ida", "password": ida_pw})
    check("... and the guesses count at sign-in too (429)", s == 429 and "Too many sign-in attempts" in page, str(s))
    log = re.sub(r"\x1b\[[0-9;]*m", "", open(os.path.join(WORK, "identity.log"), encoding="utf-8", errors="replace").read())
    check("... each wrong one logged", log.count("password change refused: wrong current password") >= 5, log[-300:])

    start("Identity: sign-in limits")
    for _ in range(5):
        ident("POST", "/identity/sign-in", form={"name": "ida", "password": "not-it-at-all-0123"})
    s, _, page = ident("POST", "/identity/sign-in", form={"name": "ida", "password": "identity-admin-pass-0123"})
    check("five wrong passwords: the sixth try waits, even if right (429)",
          s == 429 and "Too many sign-in attempts" in page, str(s))


def leak_tests(outbox):
    start("No plain numbers outside the files")
    for db, label in (("payments", "database dump has none"), ("legacy", "... nor does the migrated one's")):
        dump = subprocess.run(["docker", "exec", DB_CONTAINER, "pg_dump", "-U", "payments", db],
                              capture_output=True, text=True, encoding="utf-8").stdout
        found = [p for p in PLAIN if p in dump]
        check(label, dump and not found, str(found))
    leaked = [p for p in PLAIN if any(p in b for b in bodies)]
    check(f"none of {len(bodies)} HTTP responses has one", not leaked, str(leaked))
    for _, _, log in procs:
        log.flush()
    logs = "".join(open(os.path.join(WORK, f"{n}.log"), encoding="utf-8", errors="replace").read()
                   for n, _, _ in procs)
    check("no service log has one", not [p for p in PLAIN if p in logs], str([p for p in PLAIN if p in logs]))
    paths = [os.path.join(r, f) for r, _, fs in os.walk(outbox) for f in fs if f != "outbox-id"]
    raw = [open(p, "rb").read() for p in paths]
    on_disk = [p for p in PLAIN if any(p.encode() in b for b in raw)]
    check("no outbox file on disk has one: they're all sealed",
          paths and all(p.endswith(".sealed") for p in paths) and not on_disk,
          str([os.path.basename(p) for p in paths if not p.endswith(".sealed")] + on_disk))
    files = "".join(open_sealed(p) for p in paths if p.endswith(".sealed"))
    check("... yet opened they do have them (the scan works)", "123456789" in files and "5550001" in files)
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


# The areas after the accounts and instructions every one needs: (name, run, what it
# needs first). In this order; a full run runs them all.
STEPS = [
    ("owners", lambda c: owner_tests(), ()),
    ("fx", lambda c: fx_tests(c["R"]), ()),
    ("settlement", lambda c: settlement_file_tests(c["R"], c["I"], c["outbox"]), ()),
    ("book", lambda c: book_payee_tests(c["R"]), ("settlement",)),
    ("billers", lambda c: biller_switch_tests(c["R"]), ("owners",)),
    ("correspondent", lambda c: correspondent_tests(c["R"], c["I"], c["outbox"]), ("fx", "settlement")),
    ("recovery", lambda c: recovery_tests(c["R"], c["outbox"]), ("settlement",)),
    ("stuck-batches", lambda c: stuck_batch_tests(c["R"]), ("settlement", "fx")),
    ("idempotency", lambda c: idempotency_tests(c["R"]), ()),
    ("migration", lambda c: (migration_tests(c["keys"], c["R"]), past_migration_tests()), ("settlement",)),
    ("settlement-api", lambda c: settlement_api_tests(c["R"]), ("settlement",)),
    ("ledger", lambda c: ledger_tests(c["R"]), ("settlement",)),
    ("deposit-close", lambda c: deposit_close_tests(c["R"]), ()),
    ("products", lambda c: deposit_product_tests(c["R"]), ()),
    ("funding", lambda c: deposit_funding_tests(c["R"]), ()),
    ("payment-dates", lambda c: payment_date_tests(c["R"]), ("fx", "settlement", "billers")),
    ("cancel-change", lambda c: cancel_change_tests(c["R"]), ("fx", "settlement", "billers")),
    ("access", lambda c: access_tests(c["R"]), ()),
    ("tls", lambda c: tls_tests(), ()),
    ("database", lambda c: database_tests(c["keys"]), ()),
    ("audit", lambda c: audit_tests(c["R"]), ("settlement",)),
    ("request-ids", lambda c: request_id_tests(c["R"]), ("settlement", "correspondent")),
    ("web", lambda c: web_tests(c["R"]), ("owners", "billers", "settlement")),
    ("web-fx", lambda c: web_fx_tests(c["R"]), ("fx", "correspondent")),
    ("bank", lambda c: bank_tests(), ()),
    ("api", lambda c: api_tests(), ()),
    ("identity", lambda c: identity_tests(), ()),
    ("leak", lambda c: leak_tests(c["outbox"]), ("settlement", "migration")),
    ("tokens", lambda c: token_overlap_tests(), ()),
    # Last: afterwards the other Settlement apps, which hold only the old key, can't open
    # anything.
    ("rotation", lambda c: rotation_tests(c["R"], c["outbox"]), ("settlement", "book", "billers")),
    ("fingerprint-recovery", lambda c: fingerprint_recovery_tests(c["R"]), ("settlement", "book", "billers")),
]


def main():
    global WORK, CERTS, ADMIN_URL, FIXED_TODAY
    ap = argparse.ArgumentParser(description="End-to-end regression test for the payment system.")
    ap.add_argument("--keep", action="store_true", help="keep logs, keys and outbox files")
    ap.add_argument("--no-build", action="store_true", help="don't run cargo build first")
    ap.add_argument("--only", metavar="AREAS",
                    help="comma-separated areas to run (with what they need), e.g. billers,web; "
                         f"one of: {', '.join(n for n, _, _ in STEPS)}. The full run is what counts: "
                         "a PR runs it all")
    ap.add_argument("--today", metavar="YYYY-MM-DD", type=datetime.date.fromisoformat,
                    help="run as if the Bank's today were this day (a weekend day too), to check "
                         "the payment-date rules on a known day; needs debug builds")
    args = ap.parse_args()
    if args.today:
        FIXED_TODAY = args.today
        os.environ["PAYSYS_TODAY"] = args.today.isoformat()
        print(f"today is fixed at {args.today} ({args.today.strftime('%A')})", flush=True)
    else:
        os.environ.pop("PAYSYS_TODAY", None)
    only = None
    if args.only:
        only = {a.strip() for a in args.only.split(",") if a.strip()}
        unknown = only - {n for n, _, _ in STEPS}
        if unknown:
            ap.error(f"unknown areas: {', '.join(sorted(unknown))}")
        # What they need, run first (in the usual order).
        # (Later areas need earlier ones; one pass from the end catches what those need.)
        for n, _, needs in reversed(STEPS):
            if n in only:
                only |= set(needs)
    if not args.no_build:
        print("building...", flush=True)
        subprocess.run(["cargo", "build", "--workspace", "--locked", "--quiet"], cwd=REPO, check=True)
    WORK = tempfile.mkdtemp(prefix="paysys-regression-")
    CERTS = os.path.join(WORK, "certs")
    certgen(CERTS)
    certgen(os.path.join(WORK, "other-certs"))  # a second CA, which must not be trusted
    # The CA's key is kept: the Broker's and the Ingress's certificates are issued again
    # from it before anything starts, so every test after this runs on renewed ones.
    renew = lambda folder, *names: subprocess.run(
        [os.path.join(BIN, "settlement-app" + EXE), "certgen", "renew", folder, *names],
        capture_output=True, text=True)
    ca_before = open(os.path.join(CERTS, "ca.crt"), encoding="utf-8").read()
    broker_before = open(os.path.join(CERTS, "broker.crt"), encoding="utf-8").read()
    out = renew(CERTS, "broker", "web")
    check("certgen keeps the CA's key, and `certgen renew` issues certificates again from it",
          os.path.exists(os.path.join(CERTS, "ca.key")) and out.returncode == 0
          and open(os.path.join(CERTS, "broker.crt"), encoding="utf-8").read() != broker_before
          and open(os.path.join(CERTS, "ca.crt"), encoding="utf-8").read() == ca_before, out.stderr[-200:])
    out = renew(CERTS, "nope")
    check("... a name it doesn't know is refused", out.returncode != 0 and "no certificate called nope" in out.stderr)
    other = os.path.join(WORK, "other-certs")
    shutil.copy(os.path.join(CERTS, "ca.key"), os.path.join(other, "ca.key"))
    out = renew(other)
    check("... and so is a ca.key that isn't ca.crt's", out.returncode != 0 and "isn't the key of" in out.stderr,
          out.stderr[-200:])
    os.remove(os.path.join(other, "ca.key"))
    out = renew(other)
    check("... and a folder from an older certgen (no ca.key)", out.returncode != 0 and "older certgen" in out.stderr,
          out.stderr[-200:])
    ca_url = urllib.parse.quote(os.path.join(CERTS, "ca.crt").replace(os.sep, "/"), safe="/:")
    ADMIN_URL = (f"postgres://payments:regress@localhost:{DB_PORT}/payments"
                 f"?sslmode=verify-full&sslrootcert={ca_url}")
    print(f"starting Postgres ({DB_CONTAINER}) on port {DB_PORT}...", flush=True)
    start_db()
    try:
        outbox, keys = boot()
        # Every area needs the accounts and instructions these make.
        A = accounts_tests()
        R, I = instruction_tests(A)
        ctx = {"R": R, "I": I, "outbox": outbox, "keys": keys}
        for name, run, _ in STEPS:
            if only is None or name in only:
                run(ctx)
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
