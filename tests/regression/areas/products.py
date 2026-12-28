"""Regression area "products": deposit_product_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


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
            ("a term it doesn't know", dict(hy, name="X6", terms={"apr_bps": 5}), "couldn't be read"),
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
