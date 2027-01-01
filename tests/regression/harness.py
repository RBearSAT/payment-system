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

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
BIN = os.path.join(REPO, "target", "debug")
EXE = ".exe" if os.name == "nt" else ""
WORK = ""  # a temporary directory, set in main()
DB_PORT = int(os.environ.get("REGRESSION_DB_PORT", "55433"))
DB_CONTAINER = f"paysys-regression-{os.getpid()}"
DB_VOLUME = f"{DB_CONTAINER}-data"
# The regression database's passwords. Not production secrets.
DB_PASSWORD = "regress"
HEALTH_PASSWORD = "regress-health-check"
DB_URL = ""  # set in boot(): the Broker's own role (broker), TLS verified against our CA
ADMIN_URL = ""  # set in main(): the database admin (a superuser), for `broker migrate` only
BROKER_DB_PASSWORD = ""
# The same Postgres image Compose and Kubernetes run: built from postgres/Dockerfile (the
# official image, pinned there, plus Debian's fixes) by start_db().
PG_IMAGE = "paysys-postgres:regression"
CERTS = ""   # certgen output, set in main()
# Card expiry dates are relative to today (the Broker checks against the UTC date).
TODAY = datetime.datetime.now(datetime.timezone.utc).date()
# The Bank's today when --today fixes it (PAYSYS_TODAY, honoured by debug builds only):
# payment dates and windows follow it; clocks (sessions, quotes, card expiry) don't.
FIXED_TODAY = None
P = dict(broker=18181, money=13100, instructions=13101, accounts=13103,
         settlement=13104, wrongkey=13105, othercak=13106, tlsapp=13107, tlshub=13108, bank=13109,
         identity=13110, identity2=13111, noident=13112, external=13113, disbursements=13114,
         billpay=13115, settlement2=13116, correspondent=13117, wrongbic=13118, broker2=18182,
         frontend=13119, paced=13120)
# Where each component lives on the Bank: tests give paths relative to it ("/transfers"),
# and req() puts them under it ("/money/transfers/transfers").
BASES = dict(money="/money", instructions="/money/transfers", accounts="/accounts",
             settlement="/money/settlement", wrongkey="/money/settlement", othercak="/money/transfers",
             tlsapp="/money/transfers", tlshub="/money", noident="/money/transfers", external="/accounts/external",
             disbursements="/money/disbursements", billpay="/money/bill-payments",
             paced="/money/transfers",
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
USER_TOTP = {}  # name -> their authenticator app's secret (bytes), once they've set one up
USER_RECOVERY = {}  # name -> their unused recovery codes, as the setup page showed them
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


def from_our_page(method, h):
    """Say a write comes from the app's own page, as a browser does (the apps refuse one
    that doesn't say), unless the test sets one of these headers itself. A header set to
    None isn't sent: {"sec-fetch-site": None} is a write that says nothing."""
    if method not in ("GET", "HEAD", "OPTIONS") and not {"sec-fetch-site", "origin", "referer"} & set(h):
        h["sec-fetch-site"] = "same-origin"
    return {k: v for k, v in h.items() if v is not None}


def req(port, method, path, body=None, headers=None, form=None, raw=None, anon=False, exact=False):
    """One HTTP request. A component's `path` is relative to its base (unless `exact`),
    and it's sent with alice's session unless `anon` or `headers` has its own cookie.
    `headers` may name someone with "authorization: Basic name:password" instead: they
    sign in at Identity first, and the request carries their fresh session (or none, if
    the sign-in was refused)."""
    h = from_our_page(method, dict(headers or {}))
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
INSTRUCTION_TOKEN = None
ACCOUNT_TOKEN = None
EXTERNAL_ACCOUNT_TOKEN = None
MONEY_TOKEN = None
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


def app_token_for(method, path):
    """The component token a direct Broker call uses when the test doesn't name one.
    Settlement-only paths still get the instruction token, so they are 403 unless the
    test passes `auth=True`."""
    bare = path.split("?", 1)[0]
    if bare == "/summary" or bare.startswith("/v1/bank-accounts") or bare.startswith("/v1/deposit-"):
        return ACCOUNT_TOKEN
    if bare.startswith("/v1/notices"):
        return ACCOUNT_TOKEN
    if bare == "/audit" or bare.startswith("/v1/ledger/"):
        return MONEY_TOKEN
    if bare.startswith("/v1/external-accounts"):
        return EXTERNAL_ACCOUNT_TOKEN
    return INSTRUCTION_TOKEN


def broker_token_env():
    """The four component tokens, for launching a Broker."""
    return dict(INSTRUCTION_TOKEN=INSTRUCTION_TOKEN, ACCOUNT_TOKEN=ACCOUNT_TOKEN,
                EXTERNAL_ACCOUNT_TOKEN=EXTERNAL_ACCOUNT_TOKEN, MONEY_TOKEN=MONEY_TOKEN)


def component_env(app):
    """The one Broker token `app` is launched with."""
    if app == "accounts":
        return dict(ACCOUNT_TOKEN=ACCOUNT_TOKEN)
    if app == "external":
        return dict(EXTERNAL_ACCOUNT_TOKEN=EXTERNAL_ACCOUNT_TOKEN)
    if app in ("money", "tlshub"):
        return dict(MONEY_TOKEN=MONEY_TOKEN)
    return dict(INSTRUCTION_TOKEN=INSTRUCTION_TOKEN)


def broker(method, path, body=None, raw=None, auth=False, token=None, anon=False, user=...,
           headers=None, port=None):
    """A Broker call with the component token that path allows; `auth` = the Settlement
    token instead, `token` = that exact token, `anon` = none. `user` is the person it's
    made for (their identity token from Identity, as a component sends it), None for no
    one: by default regress-bot (a user), or with `auth` alice, an admin (only admins
    settle). `port` picks another Broker (the legacy one)."""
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
        h["authorization"] = f"Bearer {token or (TOKEN if auth else app_token_for(method, path))}"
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
                headers={"authorization": f"Bearer {ACCOUNT_TOKEN}",
                         "x-identity-token": identity_token("alice")})
        assert f[0] == 200, f"funding {a['account_ref']}: {f[0]} {f[2]}"
    return out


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
    out = subprocess.run(["docker", "exec", "-e", f"PGPASSWORD={DB_PASSWORD}", DB_CONTAINER, "psql",
                          "-U", "payments", "payments", "-tAc", sql],
                         capture_output=True, text=True, encoding="utf-8")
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
    """Add a user at Identity, as alice (an admin) through its API, and set up their
    authenticator with the setup code the answer gives; True if both worked."""
    s, _, text = ident("POST", "/identity/api/users", cookie=SESSION,
                       body={"name": name, "role": role, "password": password, "confirm_password": password})
    code = setup_code_in(json.loads(text).get("message", "")) if s == 200 else None
    if code and enroll(name, password, code):
        USER_PW[name] = password
        return True
    return False


# A user as an older Broker kept them, for Identity to copy (the hash is never checked).
LEGACY_USER = ("dana", "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ$aGFzaGhhc2hoYXNoaGFzaA")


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


def identity_keygen():
    out = identity_cmd(["keygen"], {})
    keys = {}
    for line in out.stdout.splitlines():
        if "=" in line and not line.startswith("#"):
            k, v = line.split("=", 1)
            keys[k] = v
    return keys


def session_for(name, password):
    """Sign in at Identity as `name` (password, then their app's code): the new session's
    token, or None if refused."""
    _, s, h, _ = sign_in_steps(name, password)
    return session_of(h) if s == 303 else None


# The web apps that are just a component on the Broker, by their key in P.
WEB_APPS = {"accounts": "account-app", "instructions": "instruction-app",
            "external": "external-account-app", "disbursements": "instruction-app",
            "billpay": "instruction-app"}
# What the Money hub checks: its setting prefix -> the app.
HUB_COMPONENTS = {"INSTRUCTIONS": "instructions", "DISBURSEMENTS": "disbursements",
                  "BILL_PAYMENTS": "billpay", "ACCOUNTS": "accounts", "EXTERNAL_ACCOUNTS": "external",
                  "SETTLEMENT": "settlement"}


def boot():
    global TOKEN, INSTRUCTION_TOKEN, ACCOUNT_TOKEN, EXTERNAL_ACCOUNT_TOKEN, MONEY_TOKEN
    global WEB_AUTH, BOB_AUTH, BOB_PW, DB_URL, BROKER_DB_PASSWORD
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
    INSTRUCTION_TOKEN = keys["INSTRUCTION_TOKEN"]
    ACCOUNT_TOKEN = keys["ACCOUNT_TOKEN"]
    EXTERNAL_ACCOUNT_TOKEN = keys["EXTERNAL_ACCOUNT_TOKEN"]
    MONEY_TOKEN = keys["MONEY_TOKEN"]
    app_tokens = [INSTRUCTION_TOKEN, ACCOUNT_TOKEN, EXTERNAL_ACCOUNT_TOKEN, MONEY_TOKEN, TOKEN]
    check("keygen issues a distinct token per app, and no shared APP_TOKEN",
          "APP_TOKEN" not in keys and "ADMIN_TOKEN" not in keys
          and len(app_tokens) == len(set(app_tokens)) and all(len(t) >= 32 for t in app_tokens),
          str(sorted(keys)))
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
                                    **broker_token_env(),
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
               SESSION_CHECK_TOKEN=IKEYS["SESSION_CHECK_TOKEN"],
               # The suite starts many payments at once. Production leaves these unset:
               # 5 a minute for one sign-in, 30 a minute from one address.
               PAYSYS_PACE_PER_USER="100000", PAYSYS_PACE_PER_IP="100000")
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
        launch(app, exe, dict(BROKER_URL=burl, PORT=str(P[app]), **component_env(app), **web, **ca))
    launch("money", "money-app", dict(
        BROKER_URL=burl, PORT=str(P["money"]), **component_env("money"), **web, **ca,
        **{f"{c}_INTERNAL_URL": f"http://127.0.0.1:{P[app]}" for c, app in HUB_COMPONENTS.items()}))
    # A component whose Identity can't be reached: it must refuse, not let anyone in.
    launch("noident", "instruction-app", dict(BROKER_URL=burl, PORT=str(P["noident"]), **component_env("noident"), **ca,
                                          IDENTITY_URL="http://127.0.0.1:9",
                                          SESSION_CHECK_TOKEN=IKEYS["SESSION_CHECK_TOKEN"]))
    launch("othercak", "instruction-app", dict(BROKER_URL=burl, PORT=str(P["othercak"]), **component_env("othercak"),
                                           BROKER_CA=os.path.join(WORK, "other-certs", "ca.crt"), **web))
    # As in Kubernetes: an app serving HTTPS with its own certificate, and a Money hub that
    # checks it over HTTPS (all four cards point at it).
    launch("tlsapp", "instruction-app", dict(BROKER_URL=burl, PORT=str(P["tlsapp"]), **component_env("tlsapp"), **web, **ca,
                                         TLS_CERT=os.path.join(CERTS, "instruction-app.crt"),
                                         TLS_KEY=os.path.join(CERTS, "instruction-app.key")))
    tls_app = f"https://127.0.0.1:{P['tlsapp']}"
    launch("tlshub", "money-app", dict(
        BROKER_URL=burl, PORT=str(P["tlshub"]), **component_env("tlshub"), **web, **ca,
        **{f"{c}_INTERNAL_URL": tls_app for c in HUB_COMPONENTS}))
    # The Bank in front of them all.
    functions = os.path.join(WORK, "functions.toml")
    with open(functions, "w", encoding="utf-8") as f:
        f.write(bank_functions())
    serve_frontend()
    launch("bank", "bank", dict(FUNCTIONS_FILE=functions, PORT=str(P["bank"]), PUBLIC_URL="https://bank.localhost",
                                **web))
    # Funds Transfer again, with the production limit, so a burst can be refused.
    # Assigned after `web`: that dict raises the limit for the rest of the suite.
    paced_env = dict(BROKER_URL=burl, PORT=str(P["paced"]), **component_env("paced"), **web, **ca)
    paced_env["PAYSYS_PACE_PER_USER"] = "5"
    paced_env["PAYSYS_PACE_PER_IP"] = "30"
    launch("paced", "instruction-app", paced_env)
    for app in ("settlement", "wrongkey", "wrongbic", *WEB_APPS, "money", "othercak", "tlsapp", "tlshub", "noident", "bank", "paced"):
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


def refused(label, name, details, currency=None, status=400, contains=None, secret=None):
    s, js, text, _ = open_ext(name, details, currency)
    good = s == status
    if contains:
        good = good and contains.lower() in text.lower()
    if secret:
        good = good and secret not in text
    check(f"refuse {label} ({status})", good, f"{s} {text[:160]}")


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


# ---------------------------------------------------------------- migration

MIGRATIONS = os.path.join(REPO, "services", "broker", "migrations")


def psql_in(db, sql=None, stdin=None):
    out = subprocess.run(["docker", "exec", "-i", "-e", f"PGPASSWORD={DB_PASSWORD}", DB_CONTAINER,
                          "psql", "-U", "payments", db, "-v", "ON_ERROR_STOP=1", "-tAq"]
                         + (["-c", sql] if sql else []),
                         input=stdin, capture_output=True, text=True, encoding="utf-8")
    if out.returncode != 0:
        raise RuntimeError(out.stderr)
    return out.stdout.strip()


def log_of(name):
    """A service's log so far, without colours."""
    with open(os.path.join(WORK, f"{name}.log"), encoding="utf-8", errors="replace") as f:
        return re.sub(r"\x1b\[[0-9;]*m", "", f.read())


def wait_log(name, *needles, seconds=10):
    """A service's log once every needle is in it (or the log as it is after `seconds`): a
    line is written a moment after what it reports is done, so a check that reads the log
    at once can race it."""
    deadline = time.monotonic() + seconds
    while True:
        log = log_of(name)
        if all(n in log for n in needles) or time.monotonic() > deadline:
            return log
        time.sleep(0.2)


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


def fingerprint_key_id(key_b64):
    return hmac.new(base64.b64decode(key_b64), b"payment-system/fingerprint-key-id/v1",
                    hashlib.sha256).digest()[:8].hex()
FINGERPRINTS = ("SELECT fingerprint AS f FROM bank_accounts UNION ALL SELECT fingerprint FROM external_accounts "
                "UNION ALL SELECT book_fingerprint FROM external_accounts WHERE book_fingerprint IS NOT NULL "
                "UNION ALL SELECT fingerprint FROM billing_accounts "
                "UNION ALL SELECT fingerprint FROM billers WHERE fingerprint IS NOT NULL")


R_GLOBAL = {}


def ident(method, path, form=None, cookie=None, headers=None, port=None, body=None, signin=None):
    """A request to Identity: (status, headers (lower-cased), text). No Basic sign-in.
    `cookie` is a session, `signin` a waiting sign-in. Several Set-Cookies come back as
    one header, a line each."""
    h = from_our_page(method, dict(headers or {}))
    jar = ([f"__Host-session={cookie}"] if cookie else []) + ([f"__Host-signin={signin}"] if signin else [])
    if jar:
        h["cookie"] = "; ".join(jar)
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
    hdrs = {}
    for k, v in r.getheaders():
        k = k.lower()
        hdrs[k] = hdrs[k] + "\n" + v if k == "set-cookie" and k in hdrs else v
    # Pages are compared as text: undo the HTML escaping (don&#39;t -> don't).
    out = r.status, hdrs, html.unescape(r.read().decode("utf-8", "replace"))
    c.close()
    bodies.append(out[2])
    return out


def session_of(hdrs):
    """The token in a Set-Cookie for the session, or None."""
    m = re.search(r"(?:^|\n)__Host-session=([A-Za-z0-9_-]+);", hdrs.get("set-cookie", ""))
    return m.group(1) if m else None


def signin_of(hdrs):
    """The token in a Set-Cookie for a waiting sign-in (between the two steps), or None."""
    m = re.search(r"(?:^|\n)__Host-signin=([A-Za-z0-9_-]+);", hdrs.get("set-cookie", ""))
    return m.group(1) if m else None


def cookie_line(hdrs, name):
    """The Set-Cookie line for cookie `name`, or ""."""
    for line in hdrs.get("set-cookie", "").split("\n"):
        if line.startswith(name + "="):
            return line
    return ""


def totp(secret, at=None):
    """The 6-digit TOTP code (RFC 6238, HMAC-SHA-256, 30 s) for `secret` at `at` (now)."""
    step = int((time.time() if at is None else at) // 30)
    mac = hmac.new(secret, step.to_bytes(8, "big"), hashlib.sha256).digest()
    off = mac[-1] & 0x0F
    return f"{(int.from_bytes(mac[off:off + 4], 'big') & 0x7FFFFFFF) % 1_000_000:06d}"


def code_for(name):
    """`name`'s code from their app now, or a wrong one if they haven't set one up."""
    return totp(USER_TOTP[name]) if name in USER_TOTP else "000000"


def sign_in_steps(name, password, code=None, ret=None, headers=None, port=None):
    """Both steps of signing in: (step 1's status, step 2's status or None, the last
    answer's headers, its page). `code` is their app's code now unless given."""
    form = {"name": name, "password": password}
    if ret is not None:
        form["return"] = ret
    s1, h1, p1 = ident("POST", "/identity/sign-in", form=form, headers=headers, port=port)
    token = signin_of(h1)
    if s1 != 303 or not token:
        return s1, None, h1, p1
    s2, h2, p2 = ident("POST", "/identity/sign-in/code", form={"code": code or code_for(name)},
                       signin=token, headers=headers, port=port)
    return s1, s2, h2, p2


def enroll(name, password, setup_code, port=None):
    """Sign in with a setup code and set up an authenticator app, as a person would: the
    secret is read from the setup page. Their new session, or None (and nothing kept)."""
    s1, s2, h, _ = sign_in_steps(name, password, code=setup_code, port=port)
    token = signin_of(h)
    if s2 != 303 or h.get("location") != "/identity/setup" or not token:
        return None
    s, _, page = ident("GET", "/identity/setup", signin=token, port=port)
    m = re.search(r'<p class="secret">([A-Z2-7 ]+)</p>', page)
    if s != 200 or not m:
        return None
    b32 = m.group(1).replace(" ", "")
    secret = base64.b32decode(b32 + "=" * (-len(b32) % 8))
    s, h, page = ident("POST", "/identity/setup", form={"code": totp(secret)}, signin=token, port=port)
    session = session_of(h)
    if s != 200 or not session:
        return None
    USER_TOTP[name] = secret
    USER_RECOVERY[name] = re.findall(r"<li>([A-Z2-9]{4}-[A-Z2-9]{4}-[A-Z2-9]{4}-[A-Z2-9]{4})</li>", page)
    return session


def setup_code_in(text):
    """The setup code in an answer's words, or None."""
    m = re.search(r"setup code is ([A-Z2-9]{4}-[A-Z2-9]{4}-[A-Z2-9]{4}-[A-Z2-9]{4})", text)
    return m.group(1) if m else None


def identity_cmd(args, env, stdin=None):
    e = dict(os.environ, RUST_LOG="info", **env)
    return subprocess.run([os.path.join(BIN, "identity" + EXE)] + args, env=e, input=stdin,
                          capture_output=True, text=True, encoding="utf-8", timeout=120)


def ipsql(sql):
    """psql as the admin, in Identity's database."""
    out = subprocess.run(["docker", "exec", "-e", f"PGPASSWORD={DB_PASSWORD}", DB_CONTAINER, "psql",
                          "-U", "payments", "identity", "-tAc", sql],
                         capture_output=True, text=True, encoding="utf-8")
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
    check("`identity keygen` prints a signing key, public key, check token, DB password and TOTP key",
          set(keys) == {"IDENTITY_SIGNING_KEY", "IDENTITY_PUBLIC_KEY", "SESSION_CHECK_TOKEN",
                        "IDENTITY_DB_PASSWORD", "IDENTITY_TOTP_KEY"}, str(sorted(keys)))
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
               IDENTITY_TOTP_KEY=keys["IDENTITY_TOTP_KEY"],
               # The tests sign in many times a minute: an app's code may be used again
               # (a debug build only). identity_tests turns this off to check replays.
               IDENTITY_TOTP_ALLOW_REUSE="1",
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
    ida_code = out.stdout.strip()
    check("`identity add-admin` creates an admin", out.returncode == 0 and "ida is an admin" in out.stderr,
          (out.stdout + out.stderr)[-200:])
    check("... and prints (alone on stdout) a setup code for their authenticator app",
          re.fullmatch(r"[A-Z2-9]{4}(-[A-Z2-9]{4}){3}", ida_code) is not None, ida_code)
    check("... kept only as a SHA-256, expiring in 7 days",
          ipsql("SELECT setup_code_hash = sha256(convert_to('paysys-code-v1:' || "
                f"'{ida_code.replace('-', '')}', 'UTF8')) AND setup_code_expires BETWEEN now() + interval '6 days 23 hours' "
                "AND now() + interval '7 days' FROM users WHERE name = 'ida'") == "t")
    out = identity_cmd(["add-admin", "alice"], dict(DATABASE_URL=id_url), stdin=alice_pw + "\n")
    alice_code = out.stdout.strip()
    check("... alice too, the admin the tests sign in as", out.returncode == 0, (out.stdout + out.stderr)[-200:])
    out = identity_cmd(["add-admin", "alice"], dict(DATABASE_URL=id_url), stdin=secrets.token_urlsafe(18) + "\n")
    check("... and won't replace an existing user", out.returncode != 0 and "already" in out.stderr,
          (out.stdout + out.stderr)[-200:])
    out = identity_cmd(["add-admin", "eve"], dict(DATABASE_URL=id_url), stdin="short\n")
    check("... or take a short password", out.returncode != 0 and "16" in out.stderr, (out.stdout + out.stderr)[-200:])

    launch("identity", "identity", env)
    check("Identity starts as the identity role", wait_up(P["identity"]))
    IDENT_ENV, IDENT_URL = env, id_url
    check("alice and ida set up their authenticator apps with add-admin's setup codes",
          enroll("alice", alice_pw, alice_code) is not None
          and enroll("ida", "identity-admin-pass-0123", ida_code) is not None)


def _prepare_db():
    """Run prepare, which has the superuser password, and wait until it exits."""
    pg = os.path.join(REPO, "k8s", "postgres")
    out = subprocess.run(
        ["docker", "run", "--rm", "--name", f"{DB_CONTAINER}-init",
         "-e", "POSTGRES_USER=payments", "-e", f"POSTGRES_PASSWORD={DB_PASSWORD}",
         "-e", "POSTGRES_DB=payments", "-e", f"HEALTHCHECK_PASSWORD={HEALTH_PASSWORD}",
         "-e", "PGDATA=/var/lib/postgresql/data/pgdata",
         "-v", f"{DB_VOLUME}:/var/lib/postgresql/data",
         "-v", f"{os.path.join(CERTS, 'db.crt')}:/certs/db.crt:ro",
         "-v", f"{os.path.join(CERTS, 'db.key')}:/certs/db.key:ro",
         "-v", f"{pg}:/etc/postgresql-custom:ro",
         "--entrypoint", "sh", PG_IMAGE, "/etc/postgresql-custom/start-postgres.sh", "prepare"],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=240)
    if out.returncode != 0:
        raise RuntimeError("Postgres prepare failed\n" + (out.stdout + out.stderr)[-2000:])


def start_db():
    # Postgres with TLS, from the image Compose and Kubernetes build, started the way they
    # start it: prepare (which has the superuser password) twice, once on an empty
    # directory and once on the directory it just made, then the server, which is not
    # given that password. A rebuild is quick: Docker reuses the cached layers until the
    # pinned base image or the Dockerfile changes.
    subprocess.run(["docker", "build", "-q", "-t", PG_IMAGE, os.path.join(REPO, "postgres")],
                   check=True, stdout=subprocess.DEVNULL)
    subprocess.run(["docker", "rm", "-f", DB_CONTAINER, f"{DB_CONTAINER}-init"],
                   capture_output=True)
    subprocess.run(["docker", "volume", "rm", "-f", DB_VOLUME], capture_output=True)
    subprocess.run(["docker", "volume", "create", DB_VOLUME], check=True, stdout=subprocess.DEVNULL)
    _prepare_db()
    _prepare_db()
    pg = os.path.join(REPO, "k8s", "postgres")
    subprocess.run(["docker", "run", "-d", "--rm", "--name", DB_CONTAINER,
                    "-e", "POSTGRES_USER=payments", "-e", "POSTGRES_DB=payments",
                    "-e", f"HEALTHCHECK_PASSWORD={HEALTH_PASSWORD}",
                    "-e", "PGDATA=/var/lib/postgresql/data/pgdata",
                    "-v", f"{DB_VOLUME}:/var/lib/postgresql/data",
                    "-v", f"{os.path.join(CERTS, 'db.crt')}:/certs/db.crt:ro",
                    "-v", f"{os.path.join(CERTS, 'db.key')}:/certs/db.key:ro",
                    "-v", f"{pg}:/etc/postgresql-custom:ro",
                    "--entrypoint", "sh",
                    "-p", f"{DB_PORT}:5432", PG_IMAGE,
                    "/etc/postgresql-custom/start-postgres.sh", "serve"],
                   check=True, stdout=subprocess.DEVNULL)
    for _ in range(90):
        # Query over TCP (with TLS and the password: that's all pg_hba.conf allows): the
        # image restarts once during its first start, and only listens on TCP after that.
        # The health-check role is created once that server is up.
        admin = subprocess.run(["docker", "exec", "-e", f"PGPASSWORD={DB_PASSWORD}", DB_CONTAINER, "psql",
                                "host=127.0.0.1 user=payments dbname=payments sslmode=require",
                                "-tAc", "SELECT 1"], capture_output=True).returncode == 0
        health = subprocess.run(["docker", "exec", "-e", f"PGPASSWORD={HEALTH_PASSWORD}", DB_CONTAINER,
                                 "psql", "-U", "healthcheck", "-d", "postgres", "--no-password",
                                 "-tAc", "SELECT 1"], capture_output=True, text=True, encoding="utf-8")
        if admin and health.returncode == 0 and health.stdout.strip() == "1":
            return
        running = subprocess.run(["docker", "inspect", "-f", "{{.State.Running}}", DB_CONTAINER],
                                 capture_output=True, text=True, encoding="utf-8")
        if running.returncode != 0 or running.stdout.strip() != "true":
            logs = subprocess.run(["docker", "logs", DB_CONTAINER], capture_output=True, text=True,
                                  encoding="utf-8", errors="replace")
            raise RuntimeError("Postgres exited before it was ready\n" + (logs.stdout + logs.stderr)[-2000:])
        time.sleep(1)
    logs = subprocess.run(["docker", "logs", DB_CONTAINER], capture_output=True, text=True,
                          encoding="utf-8", errors="replace")
    raise RuntimeError("Postgres didn't start\n" + (logs.stdout + logs.stderr)[-2000:])
