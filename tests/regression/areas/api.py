"""Regression area "api": web_product_tests, api_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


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
    bob = session_for("bob", H.BOB_PW)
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
    as_bob = {"cookie": f"__Host-session={bob}"}
    for base in ("/accounts", "/money/transfers", "/money/bill-payments", "/accounts/external"):
        s, js, _, _ = req(b, "GET", f"{base}/api/connectivity", headers=as_bob)
        js = js or {}
        details = [js.get(hop, {}).get(k, "missing") for hop, ks in (
            ("app", ("hostname", "version")), ("broker", ("url", "hostname", "version", "latency_ms", "error")),
            ("database", ("target", "server_version", "latency_ms", "error"))) for k in ks]
        check(f"... as bob (a user), {base}: which hops are up, no hosts, versions, timings or errors",
              s == 200 and js["broker"]["reachable"] is True and js["database"]["state"] == "ok"
              and details == [None] * 11, f"{s} {js}")
        s, _, text, _ = req(b, "GET", f"{base}/status", headers=as_bob)
        check(f"... and {base}/status is for admins (403)",
              s == 403 and "database" not in text and "broker" not in text, f"{s} {text[:160]}")
    s, js, _, _ = req(b, "GET", "/accounts/status")
    check("... where alice (an admin) sees everything",
          s == 200 and js["hostname"] and js["broker"]["status"]["database"]["target"], f"{s} {js}")
    s, js, _, _ = req(b, "GET", "/money/settlement/api/connectivity", headers=as_bob)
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
        bot_h = {"cookie": f"__Host-session={session_for('regress-bot', H.USER_PW['regress-bot'])}"}
        s, js, _, _ = req(b, "GET", f"{bp}/billers/{biller_id}", headers=bot_h)
        check("... a shared biller is visible to every signed-in customer",
              s == 200 and js["name"] == biller_name, f"{s} {js}")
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
    bot_h = {"cookie": f"__Host-session={session_for('regress-bot', H.USER_PW['regress-bot'])}"}
    s, js, _, _ = req(b, "GET", f"{bp}/billers/{priv}", headers=bot_h)
    check("... someone else's private biller is missing (404)",
          priv and s == 404 and (js or {}).get("error") == "not_found", f"{s} {js}")
    s, js, _, _ = req(b, "GET", f"{bp}/billers/{priv}", headers=bob_h)
    check("... and bob can still open his own",
          s == 200 and (js or {}).get("name", "").startswith("Api Water"), f"{s} {js}")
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
    s, _, text = ident("POST", "/identity/api/users", cookie=H.SESSION,
                       body={"name": "erin", "role": "user", "password": erin_pw, "confirm_password": erin_pw})
    # Setting up her app signs her in: sign that one out, so only the two below are hers.
    ident("POST", "/identity/sign-out", cookie=enroll("erin", erin_pw, setup_code_in(text)))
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
    check("... frida added, with a setup code for her app",
          s == 200 and js["message"].startswith("frida added. Their setup code is ")
          and setup_code_in(js["message"]) is not None, f"{s} {js}")
    enroll("frida", frida_pw, setup_code_in(js["message"]))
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
