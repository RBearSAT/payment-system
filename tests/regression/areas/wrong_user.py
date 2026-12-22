"""Regression area "wrong-user": broker_id_routes, wrong_user_tests, injection_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401

SRC = os.path.join(os.path.dirname(__file__), "..", "..", "..", "services", "broker", "src")
# What the ID routes made with format!("{base}/...") stand for, by file.
BASES_IN = {
    "accounts.rs": ("bank-accounts", "external-accounts", "billing-accounts"),
    "instructions.rs": ("payments", "transfers", "disbursements", "bill-payments"),
}


def broker_id_routes():
    """Every Broker path that takes an ID, read from its source, so one added without a
    wrong-user test below fails the regression."""
    found = set()
    for name in sorted(os.listdir(SRC)):
        if not name.endswith(".rs"):
            continue
        with open(os.path.join(SRC, name), encoding="utf-8") as f:
            text = f.read()
        for path in re.findall(r'"((?:/v1|/settlement|\{base\})/[^"\s]*\{+id\}+[^"\s]*)"', text):
            path = path.replace("{{", "{").replace("}}", "}")
            if path.startswith("{base}"):
                found |= {path.replace("{base}", f"/v1/{b}") for b in BASES_IN[name]}
            else:
                found.add(path)
    return found


def row(table, rid):
    return psql(f"SELECT t::text FROM {table} t WHERE id = {int(rid)}")


def made_ok(name, *answers):
    """Each (status, text) is a success: what the tests below need."""
    bad = [f"{s} {text[:200]}" for s, text in answers if s not in (200, 201)]
    check(name, not bad, " | ".join(bad))
    return not bad


def wrong_user_tests(R):
    """bob (role user) tries every Broker path that takes an ID, on what regress-bot owns
    and on what only admins change. Each is a request that would work for the right person,
    so only who's asking can be why it's refused."""
    start("Wrong user: every ID route")
    today = eastern_today()
    checking = {"kind": "deposit", "account_type": "checking"}
    s, dep, t1, _ = open_bank("Wilma Wronged", checking)
    s2, card, t2, _ = open_bank("Wilma Card", {"kind": "credit_card", "credit_limit_minor": 100_000})
    s3, ext, t3, _ = open_ext("Wilma Outside", {"kind": "us_bank", "routing_number": "021000021",
                                                "account_number": "66600066", "account_type": "checking"})
    s4, biller, t4, _ = add_biller("Wilma Window Cleaning", "other", addr("9 Pane St"))
    s5, dep2, t5, _ = open_bank("Wilma Second", checking)
    if not made_ok("(what regress-bot owns, to try)", (s, t1), (s2, t2), (s3, t3), (s4, t4), (s5, t5)):
        return
    PLAIN.add("66600066")
    s, bill, t1, _ = open_bill(biller["id"], "77889900")
    PLAIN.add("77889900")
    s2, js, t2, _ = req(P["bank"], "POST", "/accounts/api/products", body={
        "name": "Wrong User CD", "kind": "certificate", "apy": "1", "min_opening": "10", "term_months": "1",
        "penalty_days": "30"})
    s3, products, t3, _ = broker("GET", "/v1/deposit-products", user="alice")
    product = next((p for p in products or [] if p["name"] == "Wrong User CD"), None)
    if not (made_ok("(... a bill and a product)", (s, t1), (s2, t2), (s3, t3)) and product):
        return
    H.FUND_NEW_DEPOSITS = False
    try:
        s, cd, t1, _ = open_bank("Wilma CD", {"kind": "deposit", "product_id": product["id"], "opening_deposit": {
            "source": "cash", "amount_minor": 50_000}})
    finally:
        H.FUND_NEW_DEPOSITS = True
    s2, bobs, t2, _ = broker("POST", "/v1/bank-accounts", {"name": "Bob Tries", "details": checking, "owner": "bob"},
                             user="alice")
    if not made_ok("(... a CD, and bob's own deposit)", (s, t1), (s2, t2)):
        return
    # Dated weeks ahead, so they could still be cancelled or changed.
    later = add_weekdays(today, 20).isoformat()
    made = {}
    for path, kind, to, who in (("payments", "payment", ext, "regress-bot"),
                                ("transfers", "transfer", dep2, "regress-bot"),
                                ("disbursements", "disbursement", ext, "alice"),
                                ("bill-payments", "bill_payment", bill, "regress-bot")):
        s, i, text, _ = broker("POST", kind_path(kind), {
            "amount_minor": 1_234, "currency": "USD", "debtor_account": dep["account_ref"],
            "creditor_account": to["account_ref"], "reference": "wrong user", "payment_date": later}, user=who)
        if made_ok(f"(a {kind} dated {later})", (s, text)):
            made[path] = i
    if len(made) < 4:
        return

    terms = {"apy_bps": 100, "min_opening_minor": 1_000, "term_months": 1, "penalty_days": 30}
    month = today.strftime("%Y-%m")
    bank, own = "/v1/bank-accounts", {"owner": "bob"}
    pid = {"id": product["id"]}
    # path -> (whose ID to try, [(method, body)]).
    tries = {
        bank + "/{id}": (dep, [("GET", None), ("PATCH", {"status": "frozen"})]),
        bank + "/{id}/owner": (dep, [("PUT", own)]),
        bank + "/{id}/reactivate": (dep, [("POST", {})]),
        bank + "/{id}/product": (dep, [("PUT", {"version_id": product["current"]["id"]})]),
        bank + "/{id}/deposits": (dep, [("POST", {"amount_minor": 100, "memo": "mine now"})]),
        bank + "/{id}/charges": (card, [("POST", {"amount_minor": 100, "merchant": "bob"})]),
        bank + "/{id}/ledger": (dep, [("GET", None)]),
        bank + "/{id}/interest": (dep, [("GET", None)]),
        bank + "/{id}/statements": (dep, [("GET", None)]),
        bank + "/{id}/statements/{month}": (dep, [("GET", None)]),
        bank + "/{id}/certificate": (cd, [("GET", None), ("PUT", {"at_maturity": "renew"})]),
        bank + "/{id}/certificate/close": (cd, [("POST", {"pay_to": bobs["account_ref"]})]),
        "/v1/external-accounts/{id}": (ext, [("GET", None), ("PATCH", {"status": "closed"})]),
        "/v1/external-accounts/{id}/owner": (ext, [("PUT", own)]),
        "/v1/billing-accounts/{id}": (bill, [("GET", None), ("PATCH", {"status": "closed"})]),
        "/v1/billing-accounts/{id}/owner": (bill, [("PUT", own)]),
        "/v1/billers/{id}": (biller, [("GET", None), ("PATCH", {"status": "retired"})]),
        "/v1/billers/{id}/merge": (biller, [("POST", {"into": B["Bob Water Co"]["id"]})]),
        # Everyone may read a product; only admins change one.
        "/v1/deposit-products/{id}": (pid, [("PATCH", {"status": "retired"})]),
        "/v1/deposit-products/{id}/versions": (pid, [("POST", {"terms": terms})]),
        "/v1/transactions/{id}": (made["payments"], [("GET", None)]),
        "/v1/transactions/{id}/result": (made["payments"], [("POST", {"status": "completed"})]),
        # The Settlement app's own: a web app's token isn't enough, whoever it's for.
        "/settlement/batches/{id}": ({"id": 1}, [("GET", None)]),
        "/settlement/batches/{id}/written": ({"id": 1}, [("POST", {})]),
        "/settlement/batches/{id}/release": ({"id": 1}, [("POST", {"error": "x"})]),
        "/settlement/batches/{id}/finish": ({"id": 1}, [("POST", {})]),
    }
    for path, i in made.items():
        tries[f"/v1/{path}/{{id}}"] = (i, [("GET", None)])
        tries[f"/v1/{path}/{{id}}/cancel"] = (i, [("POST", None)])
        tries[f"/v1/{path}/{{id}}/change"] = (i, [("POST", {"amount_minor": 1})])
    routes = broker_id_routes()
    check("every Broker path that takes an ID is tried here", len(routes) > 30 and routes == set(tries),
          f"{len(routes)} routes; not tried: {sorted(routes - set(tries))}; gone: {sorted(set(tries) - routes)}")

    rows = [("bank_accounts", dep), ("bank_accounts", card), ("bank_accounts", cd), ("external_accounts", ext),
            ("billing_accounts", bill), ("billers", biller), ("deposit_products", pid)]
    rows += [("payment_instructions", i) for i in made.values()]
    before = [row(t, x["id"]) for t, x in rows]
    refs = ", ".join(f"'{a['account_ref']}'" for a in (dep, card, cd))
    lines = f"SELECT count(*) FROM ledger_lines WHERE account IN ({refs})"
    lines_before = psql(lines)
    for path, (thing, calls) in sorted(tries.items()):
        url = path.replace("{id}", str(thing["id"])).replace("{month}", month)
        for method, body in calls:
            s, _, text, _ = broker(method, url, body, user="bob")
            told = [v for v in ("Wilma", "77889900", dep["account_ref"]) if v in text]
            check(f"{method} {path} as someone else: refused, and nothing told", s in (401, 403, 404) and not told,
                  f"{s} {text[:200]}")
    after = [row(t, x["id"]) for t, x in rows]
    check("... and none of it changed anything", all(before) and before == after,
          str([t for (t, _), a, c in zip(rows, before, after) if a != c]))
    check("... nor posted anything", psql(lines) == lines_before)
    # The same reads work for their owner, so it was who asked that was refused.
    for path, (thing, calls) in sorted(tries.items()):
        if ("GET", None) in calls and path.startswith("/v1/") and thing is not made["disbursements"]:
            url = path.replace("{id}", str(thing["id"])).replace("{month}", month)
            s, _, text, _ = broker("GET", url)
            check(f"GET {path} works for its owner", s == 200, f"{s} {text[:160]}")
    for path, i in made.items():
        broker("POST", f"/v1/{path}/{i['id']}/cancel", user="alice")


# Text that would change a query put together from it. The last waits 5 seconds if it runs.
HOSTILE = ["' OR '1'='1", "' OR 1=1 --", "x'; DROP TABLE billers; --", '" OR ""="', "%' OR lower(name) LIKE '%",
           "\\' OR 1=1 --", "' UNION SELECT name FROM users --", "a\x00b", "' || (SELECT pg_sleep(5)) || '"]
SLOW = 4.0


def quoted(v):
    return urllib.parse.quote(v, safe="")


def sent(name, call, ok):
    """`call` with each hostile text; `ok(status, json, text)` says if it went as it should.
    Never an error of ours (5xx), nor a query that waited."""
    bad = []
    for v in HOSTILE:
        t0 = time.monotonic()
        s, js, text, _ = call(v)
        took = time.monotonic() - t0
        if s >= 500 or took > SLOW or not ok(s, js, text):
            bad.append(f"{v!r}: {s} in {took:.1f}s {text[:120]}")
    check(name, not bad, " | ".join(bad))


def injection_tests(R):
    """SQL in everything that takes text: searches, filters, IDs, the sign-in form, and
    what's stored. It's refused, or it's only text."""
    start("Hostile input: SQL in searches, filters and IDs")
    tables = "SELECT count(*) FROM information_schema.tables WHERE table_schema = 'public'"
    had, billers = psql(tables), psql("SELECT count(*) FROM billers")
    month = eastern_today().strftime("%Y-%m")
    aid = psql("SELECT min(id) FROM bank_accounts WHERE kind = 'deposit'")

    def refused_(s, js, text):
        return s in (400, 404)

    sent("a biller search finds nothing, or is refused", lambda v: broker("GET", f"/v1/billers?q={quoted(v)}"),
         lambda s, js, _: s == 400 or (s == 200 and js == []))
    for path in ("/v1/billers?status=", "/v1/accounts?status=", "/v1/accounts?family=", "/v1/accounts?limit=",
                 "/v1/bank-accounts?status=", "/v1/transactions?kind=", "/v1/transactions?status=",
                 "/v1/payments?status=", "/v1/transactions?limit=", "/v1/deposit-products?status=",
                 "/v1/notices?limit=", "/audit?actor=", "/audit?limit=", "/v1/deposit-days?limit=",
                 "/v1/ledger/lines?account=", "/v1/ledger/lines?account=GL:cash&from=",
                 "/v1/ledger/lines?account=GL:cash&before=", "/v1/ledger/customers?kind=",
                 "/v1/ledger/trial-balance?as_of="):
        sent(f"GET {path}... is refused", lambda v: broker("GET", path + quoted(v), user="alice"), refused_)
    for path in ("/v1/bank-accounts/{}", "/v1/external-accounts/{}", "/v1/billing-accounts/{}", "/v1/billers/{}",
                 "/v1/transactions/{}", "/v1/payments/{}", "/v1/deposit-products/{}",
                 "/v1/bank-accounts/{}/ledger", "/v1/bank-accounts/{}/statements"):
        sent(f"GET {path.format('1...')} is refused",
             lambda v: broker("GET", path.format(quoted("1" + v)), user="alice"), refused_)
    sent("GET a statement for a month and more is refused",
         lambda v: broker("GET", f"/v1/bank-accounts/{aid}/statements/{quoted(month + v)}", user="alice"), refused_)

    start("Hostile input: through the web apps")
    b = P["bank"]
    for path in ("/money/bill-payments/api/directory?q=", "/money/bill-payments/api/billers?q=",
                 "/money/api/activity?actor=", "/money/api/ledger/lines?account=", "/money/api/ledger?as_of=",
                 "/accounts/api/accounts/", "/identity/sign-in?return="):
        sent(f"GET {path}...: no error of ours", lambda v: req(b, "GET", path + quoted(v)), lambda s, js, _: True)

    def try_sign_in(v):
        s, h, _ = ident("POST", "/identity/sign-in", form={"name": v, "password": v})
        return s, None, f"session {session_of(h)}", None

    sent("the sign-in form: like any wrong name, and no session", try_sign_in,
         lambda s, _, text: s in (303, 400, 429) and text == "session None")

    start("Hostile input: stored as it was typed")
    for v in ("O'Brien'); DROP TABLE billers; --", "' OR '1'='1"):
        s, a, text, _ = open_bank(v, {"kind": "deposit", "account_type": "checking"})
        check(f"an account named {v!r}: kept as typed", s == 201 and a["name"] == v
              and psql(f"SELECT name FROM bank_accounts WHERE id = {int(a['id'])}") == v, f"{s} {text[:160]}")
    # A null character can't be stored: refused as bad text, not an error of ours.
    nul = "a\x00b"
    dep = {"kind": "deposit", "account_type": "checking"}
    for what, method, path, body in (
            ("an account's name", "POST", "/v1/bank-accounts", {"name": nul, "details": dep, "owner": "bob"}),
            ("an owner", "POST", "/v1/bank-accounts", {"name": "Nul Owner", "details": dep, "owner": nul}),
            ("a biller's name", "POST", "/v1/billers", {"name": nul, "category": "other", "address": addr("1 Nul St")}),
            ("a biller's address", "POST", "/v1/billers", {"name": "Nul Address", "category": "other",
                                                           "address": addr(nul)}),
            ("a cash deposit's memo", "POST", f"/v1/bank-accounts/{aid}/deposits", {"amount_minor": 1, "memo": nul}),
            ("a payment's reference", "POST", "/v1/transfers", {
                "amount_minor": 1, "currency": "USD", "debtor_account": R["Jane Doe"],
                "creditor_account": R["Jane Doe"], "reference": nul}),
            ("a product's name", "POST", "/v1/deposit-products", {"name": nul, "kind": "checking", "terms": {}})):
        s, _, text, _ = broker(method, path, body, user="alice")
        check(f"a null character in {what}: refused (400)", s == 400, f"{s} {text[:160]}")
    check("every table is still there, and every biller",
          psql(tables) == had and psql("SELECT count(*) FROM billers") == billers)
