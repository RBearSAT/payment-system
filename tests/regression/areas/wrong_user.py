"""Regression area "wrong-user": broker_id_routes, wrong_user_tests, injection_tests,
malformed_tests, tampering_tests."""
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
    # The same through the web apps, as his browser would send it.
    bob_h = {"cookie": f"__Host-session={session_for('bob', H.BOB_PW)}"}
    am, xa, bp = "/accounts/api", "/accounts/external/api", "/money/bill-payments/api"
    web = [
        (f"{am}/accounts/{dep['id']}/status", {"status": "frozen"}),
        (f"{am}/accounts/{dep['id']}/reactivate", {}),
        (f"{am}/accounts/{dep['id']}/owner", own),
        (f"{am}/accounts/{dep['id']}/deposit", {"amount": "1.00", "text": "mine now"}),
        (f"{am}/accounts/{card['id']}/charge", {"amount": "1.00", "text": "bob"}),
        (f"{am}/accounts/{dep['id']}/product", {"version_id": str(product["current"]["id"])}),
        (f"{am}/accounts/{cd['id']}/certificate", None),
        (f"{am}/accounts/{cd['id']}/certificate", {"at_maturity": "renew"}),
        (f"{am}/accounts/{cd['id']}/certificate/close", {"pay_to": bobs["account_ref"]}),
        (f"{am}/accounts/{dep['id']}/statements", None),
        (f"{am}/accounts/{dep['id']}/statements/{month}", None),
        (f"{am}/accounts/{dep['id']}/statements/{month}/pdf", None),
        (f"{am}/products/{pid['id']}/versions", {"apy": "1", "min_opening": "10", "term_months": "1",
                                                 "penalty_days": "30"}),
        (f"{am}/products/{pid['id']}/status", {"status": "retired"}),
        (f"{xa}/accounts/{ext['id']}/status", {"status": "closed"}),
        (f"{xa}/accounts/{ext['id']}/owner", own),
        (f"{bp}/bills/{bill['id']}/status", {"status": "closed"}),
        (f"{bp}/bills/{bill['id']}/owner", own),
        (f"{bp}/billers/{biller['id']}", None),
        (f"{bp}/billers/{biller['id']}/clear", {}),
        (f"{bp}/billers/{biller['id']}/merge", {"into": str(B["Bob Water Co"]["id"])}),
    ]
    for app, slug, path in (("transfers", "transfers", "payments"), ("transfers", "transfers", "transfers"),
                            ("disbursements", "disbursements", "disbursements"),
                            ("bill-payments", "bill-payments", "bill-payments")):
        url = f"/money/{app}/api/{slug}/{made[path]['id']}"
        web += [(f"{url}/cancel", {}), (f"{url}/change", {"amount": "0.01", "payment_date": later})]
    for url, body in web:
        s, js, text, _ = req(P["bank"], "GET" if body is None else "POST", url, body=body, headers=bob_h)
        told = [v for v in ("Wilma", "77889900", dep["account_ref"]) if v in text]
        # A 400 for a request that couldn't be read would say nothing about who asked.
        check(f"{'GET' if body is None else 'POST'} {url} as someone else: refused, and nothing told",
              s in (400, 403, 404) and "couldn't be read" not in text and js and js.get("error") and not told,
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


# What only the framework's own errors say: Rust types, its parsers, where they stopped.
FRAMEWORK_WORDS = ("deserialize", "serde", "axum", "invalid type", "expected struct", "missing field",
                   "duplicate field", "unknown field", "unknown variant", "Cannot parse", "i64", " at line ",
                   "Failed to")


def malformed_tests(R):
    """Requests a handler can't read: refused in our words, never the framework's, which
    name Rust types and quote what was sent."""
    start("Malformed requests: our own errors")
    marker = "4111111111111111"

    def ours(name, status, text, want=(400,)):
        words = [w for w in FRAMEWORK_WORDS + (marker,) if w in text]
        check(name, status in want and not words, f"{status} {words} {text[:200]}")

    b = P["bank"]
    transfer = "/money/transfers/api/transfers"
    for path in (transfer, "/money/bill-payments/api/bill-payments", "/money/disbursements/api/disbursements",
                 "/money/bill-payments/api/bills", "/money/bill-payments/api/billers",
                 "/accounts/api/accounts", "/accounts/api/products", "/accounts/external/api/accounts",
                 "/identity/api/account/password", "/identity/api/users"):
        for what, raw in (("wrong types", f'{{"amount": {marker}, "name": {marker}, "biller_id": "{marker}", '
                                          f'"kind": {marker}, "current_password": {marker}}}'),
                          ("a list", f'[["{marker}"]]'), ("half of it", f'{{"amount": "{marker}'),
                          ("nothing", "")):
            s, js, text, _ = req(b, "POST", path, raw=raw.encode())
            ours(f"POST {path} with {what}", s, text)
            check("... as JSON", (js or {}).get("error") == "bad_request", text[:160])
    for path in (f"/money/transfers/api/transfers/{marker * 2}/cancel", "/money/bill-payments/api/bills/x/status",
                 "/accounts/api/accounts/x/status", "/identity/api/account/sessions/x/end"):
        s, js, text, _ = req(b, "POST", path, body={})
        ours(f"POST {path}: not an ID", s, text)
    for path in ("/money/api/activity?limit=x&limit=y", "/accounts/api/days?limit=x",
                 "/money/bill-payments/api/billers?q=a&q=b", "/money/transfers/api/transfers?status=x&status=y"):
        s, _, text, _ = req(b, "GET", path)
        ours(f"GET {path}", s, text, (200, 400))

    # Admins' only: a user gets the same 403 whatever they send, readable or not.
    bob_h = {"cookie": f"__Host-session={session_for('bob', H.BOB_PW)}"}
    users = "/identity/api/users"
    for path in (users, f"{users}/1", f"{users}/x", f"{users}/1/password", f"{users}/1/setup-code",
                 f"{users}/x/setup-code"):
        answers = [req(b, "POST", path, raw=raw, headers=bob_h)
                   for raw in (b"", b"{", b"[]", b"{}", b'{"to": "admin"}', b'{"name": 1, "role": 2}')]
        check(f"POST {path} as a user: 403, whatever's sent",
              all(s == 403 and (js or {}).get("error") == "admins_only" for s, js, _, _ in answers)
              and len({text for _, _, text, _ in answers}) == 1, str([(a[0], a[2][:80]) for a in answers]))

    # The forms: a field sent twice is refused, not one of the two picked.
    twice = [("/identity/sign-in", "name=alice&name=bob&password=x"),
             ("/identity/sign-in", "name=alice&password=x&password=y"),
             ("/identity/sign-in", f"nam={marker}"),
             ("/identity/sign-in/code", "code=000000&code=111111"),
             ("/identity/sign-in/code", f"code[]={marker}"),
             ("/identity/setup", "code=000000&code=111111")]
    before = ipsql("SELECT count(*) FROM sessions")
    for path, form in twice:
        s, _, text, _ = req(b, "POST", path, raw=form.encode(), anon=True,
                            headers={"content-type": "application/x-www-form-urlencoded"})
        ours(f"POST {path} {form.replace(marker, '…')}: refused", s, text)
        check("... with a page", "<html" in text.lower(), text[:120])
    check("... and nobody was signed in", ipsql("SELECT count(*) FROM sessions") == before)

    for path in ("/v1/transactions?limit=x", "/v1/accounts?limit=x", "/v1/deposit-days?limit=x"):
        s, _, text, _ = broker("GET", path, user="alice")
        ours(f"the Broker, GET {path}", s, text)
    for path in ("/v1/transfers", "/v1/deposit-products", "/v1/fx/quotes"):
        s, _, text, _ = broker("POST", path, {"amount_minor": "x" + marker, "name": 1}, user="alice")
        ours(f"the Broker, POST {path} with wrong types", s, text)
    # Every path that takes an ID, with one that isn't (or is too long for one).
    for path in sorted(p for p in broker_id_routes() if p.startswith("/v1/")):
        for bad in ("x" + marker, marker * 2):
            url = path.replace("{id}", bad).replace("{month}", eastern_today().strftime("%Y-%m"))
            # Settlement-only paths (a bank result) need its token to reach the handler.
            # Any other path uses the app that owns it. A method that app may not use is
            # 403 from the allow-list, and a method the router doesn't have is 405: both
            # are our refusal, before a handler. What does reach a handler must be a 400
            # in our words, and a 403 must not echo the bad id.
            settlement = path.startswith("/settlement") or "/result" in path
            answers = [(m, *broker(m, url, {} if m != "GET" else None, user="alice",
                                   auth=settlement)[:3])
                       for m in ("GET", "POST", "PUT", "PATCH")]
            reached = [a for a in answers if a[1] not in (403, 405)]
            leaks = [a for a in reached if a[1] != 400 or not (a[2] or {}).get("error")
                     or any(w in a[3] for w in FRAMEWORK_WORDS + (marker,))]
            echoed = [a for a in answers if a[1] == 403 and marker in a[3]]
            check(f"the Broker, {path} with {'a long number' if bad.isdigit() else 'text'} for an ID: "
                  "refused in our words", reached and not leaks and not echoed,
                  str(leaks or echoed or answers)[:300])


def tampering_tests(R):
    """Amounts and dates no form of ours would send, to every way of moving money."""
    start("Tampering: amounts and dates")
    today = eastern_today()
    amounts = ("-5.00", "-0.01", "0", "0.00", "", " ", "1e3", "NaN", "Infinity", "0x10", "5.001", "5.00 USD",
               "99999999999999999999.00", "92233720368547758.08", "\u0665.00", "1.00;2.00",
               # Commas that don't separate thousands: "1,50" was once booked as 150.00.
               "1,50", "1,5", "10,00", ",50", "0,50", "1.234,50", "1,234,50", "1234,567", "1,,000")
    dates = ((today - datetime.timedelta(days=1)).isoformat(), "0001-01-01", "9999-12-31", "2026-02-30",
             "tomorrow", "01/02/2027", "2026-12-22T00:00:00Z")
    count = "SELECT count(*) FROM payment_instructions"
    before = psql(count)
    for path, to in (("/money/transfers/api/transfers", R["Sam Saver"]),
                     ("/money/disbursements/api/disbursements", R["Sid Savings"]),
                     ("/money/bill-payments/api/bill-payments", R["City Power"])):
        good = {"amount": "1.00", "currency": "USD", "debtor_account": R["Jane Doe"], "creditor_account": to,
                "reference": "tampered", "idempotency_key": secrets.token_hex(16)}
        changes = [{"amount": a} for a in amounts] + [{"payment_date": d} for d in dates]
        changes += [{"currency": "XXX"}, {"currency": ""}, {"creditor_account": R["Jane Doe"]},
                    {"debtor_account": to, "creditor_account": to}, {"debtor_account": "ACC-99999999"}]
        bad = []
        for change in changes:
            s, js, text, _ = req(P["bank"], "POST", path, body={**good, **change})
            if s != 400 or not (js or {}).get("message"):
                bad.append(f"{change}: {s} {text[:120]}")
        check(f"POST {path}: all {len(changes)} refused (400), each saying why", not bad, " | ".join(bad))
    check("... and none was made", psql(count) == before)
    # The other ways an amount is typed: a change, a quote abroad, a deposit, a card's limit.
    transfers = "/money/transfers/api/transfers"
    later = add_weekdays(today, 20).isoformat()
    s, js, text, _ = req(P["bank"], "POST", transfers, body={
        "amount": "1,234.50", "currency": "USD", "debtor_account": R["Jane Doe"], "creditor_account": R["Sam Saver"],
        "reference": "thousands", "payment_date": later, "idempotency_key": secrets.token_hex(16)})
    tid = int(js["id"]) if s == 200 and js.get("id") else 0
    amount = f"SELECT amount_minor FROM payment_instructions WHERE id = {tid}"
    check("1,234.50 is 1234.50, and the answer says so", tid and psql(amount) == "123450"
          and "1,234.50 USD" in js["message"], f"{s} {text[:200]}")
    jane = R["Jane Doe"]
    aid = psql(f"SELECT id FROM bank_accounts WHERE account_ref = '{jane}'")
    lines = f"SELECT count(*) FROM ledger_lines WHERE account = '{jane}'"
    had = psql(lines)
    abroad = psql("SELECT account_ref FROM external_accounts WHERE currency = 'EUR' AND status = 'active' "
                  "AND owner = 'regress-bot' ORDER BY id LIMIT 1")
    check("(an account abroad to try)", abroad.startswith("EXT-"), abroad)
    for what, url, body in (
            ("a change", f"{transfers}/{tid}/change", {"amount": "1,50", "payment_date": later}),
            ("a quote abroad", transfers, {"amount": "1,50", "currency": "USD", "debtor_account": jane,
                                           "creditor_account": abroad, "reference": "comma",
                                           "idempotency_key": secrets.token_hex(16)}),
            ("a cash deposit", f"/accounts/api/accounts/{aid}/deposit", {"amount": "1,50", "text": "x"}),
            ("a card's limit", "/accounts/api/accounts", {"kind": "credit_card", "name": "Comma Card",
                                                          "credit_limit": "1,50"})):
        s, js, text, _ = req(P["bank"], "POST", url, body=body)
        check(f"{what} of 1,50: refused, saying how to write it",
              s == 400 and "1,234.50" in (js or {}).get("message", ""), f"{s} {text[:200]}")
    check("... and nothing changed", psql(amount) == "123450" and psql(lines) == had)
    broker("POST", f"/v1/transfers/{tid}/cancel", user="alice")
