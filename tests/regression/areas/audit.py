"""Regression area "audit": audit_tests, users_tests, password_rule_tests, sign_in_limit_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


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
    s1 = pay(H.WEB_AUTH, "audit-alice")
    s2 = pay(H.BOB_AUTH, "audit-bob", bob_acc["account_ref"], bob_ext["account_ref"])
    rows = psql("SELECT actor || '|' || via || '|' || action || '|' || target || '|' || detail FROM audit_log "
                "WHERE action = 'instruction.create' ORDER BY id DESC LIMIT 2").splitlines()
    check("a payment made in the web app is logged with who made it",
          s1 == 200 and s2 == 200 and len(rows) == 2 and rows[1].startswith("alice|instruction|instruction.create|instruction ")
          and rows[0].startswith("bob|instruction|instruction.create|"), f"{s1} {s2} {rows}")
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
    check("only Money may read the log (the Settlement token gets 403)", s == 403, str(s))

    H.R_GLOBAL = R
    users_tests()


def users_tests():
    start("Users across the Bank")
    carol_pw = secrets.token_urlsafe(18)
    s, h, text = ident("POST", "/identity/api/users", cookie=H.SESSION,
                       body={"name": "carol", "role": "user", "password": carol_pw, "confirm_password": carol_pw})
    check("an admin adds carol at Identity", s == 200 and "carol added." in text, f"{s} {text[:120]}")
    check("... and she sets up her app with the setup code", enroll("carol", carol_pw, setup_code_in(text)) is not None)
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
          s == 200 and c_acc["account_ref"] in refs and H.R_GLOBAL["Jane Doe"] not in refs and not js["admin"]
          and not any(x["can_freeze"] or x["can_close"] or x["head"] for x in js["rows"]), str(s))
    s, js, _, _ = bank("GET", "/accounts/api/accounts", H.SESSION)
    mine = next((x for x in (js or {}).get("rows", []) if x["account_ref"] == c_acc["account_ref"]), {})
    check("... while an admin's lists everyone's, with owners and the admin's actions",
          s == 200 and js["admin"] and mine.get("owner") == "carol" and mine.get("can_freeze"), str(s))
    check("... and the Broker keeps no users of its own", psql("SELECT to_regclass('public.users') IS NULL") == "t")
    s, js, _, _ = bank("POST", "/money/transfers/api/transfers", carol, body=pay)
    check("a payment carol makes is created: the Broker takes her name from Identity's token",
          s == 200 and js.get("id"), f"{s} {js}")
    row = psql("SELECT actor || '|' || via FROM audit_log WHERE action = 'instruction.create' ORDER BY id DESC LIMIT 1")
    check("... and logged as hers", row == "carol|instruction", row)
    if s == 200:
        set_status(int(js["id"]), "cancelled")
    s, _, _, _ = bank("GET", "/identity/api/users", carol)
    check("carol (role user) can't manage users (403)", s == 403, str(s))

    # The Broker and identity tokens.
    s, _, text = ident("POST", "/internal/sessions/validate", body={"session": carol},
                       headers={"authorization": f"Bearer {H.IKEYS['SESSION_CHECK_TOKEN']}"})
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

    # A page may still use a session Identity confirmed in the last 10 s. A change asks
    # again, and a refusal forgets that answer, so the next page is refused too.
    carol_id = ipsql("SELECT id FROM users WHERE name = 'carol'")
    ft = "/money/transfers/api/transfers"
    check("carol's session is good at Funds Transfer", bank("GET", ft, carol)[0] == 200)
    s, _, _ = ident("POST", f"/identity/api/users/{carol_id}", cookie=H.SESSION, body={"to": "disable"})
    s, js, _, _ = bank("POST", ft, carol, body=pay)
    check("a disabled user's payment is refused at once, not from a remembered session (401)",
          s == 401, f"{s} {js}")
    if s == 200 and isinstance(js, dict) and js.get("id"):
        set_status(int(js["id"]), "cancelled")
    s, _, _, _ = bank("GET", ft, carol)
    check("... and that refusal is forgotten, so the next page is refused too (401)", s == 401, str(s))
    check("... and she can't sign in", session_for("carol", carol_pw) is None)
    s, _, _ = ident("POST", f"/identity/api/users/{carol_id}", cookie=H.SESSION, body={"to": "enable"})
    carol = session_for("carol", carol_pw)
    check("re-enabled, she signs in and carries on", carol and bank("GET", ft, carol)[0] == 200)

    # A page by itself still catches up within 10 s: nothing has asked Identity again.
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
    check("signing out at the Bank reaches a component's page within 10 s",
          s == 401 and took <= 11, f"{s} after {took:.1f} s")
    check("passwords never appear in any app's log",
          not any(carol_pw in open(os.path.join(H.WORK, f), encoding="utf-8", errors="replace").read()
                  for f in os.listdir(H.WORK) if f.endswith(".log")))
    password_rule_tests()
    sign_in_limit_tests()


def password_rule_tests():
    start("Password rules")
    for pw, why in (("aaaaaaaaaaaaaaaaaaaa", "different characters"),
                    ("horsebatteryhorsebattery", "repeated"),
                    ("MyPassword is plenty long", '"password"'),
                    ("qwertyuiop horse battery", "qwerty"),
                    ("frank horse battery staple", "the user's name")):
        s, _, text = ident("POST", "/identity/api/users", cookie=H.SESSION,
                           body={"name": "frank", "role": "user", "password": pw, "confirm_password": pw})
        check(f"Identity refuses a password that's {why}", s == 400 and why in json.loads(text)["message"],
              f"{s} {text[:160]}")
    out = identity_cmd(["add-admin", "grace"], dict(DATABASE_URL=H.IDENT_URL), stdin="letmein letmein letmein\n")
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
    check("five wrong passwords through the Bank, each from a made-up address: on to the code page, as always (303)",
          codes == [303] * 5, str(codes))
    s, _, page, _ = req(P["bank"], "POST", "/identity/sign-in", anon=True,
                        form={"name": "henry", "password": "not henry's password 6"},
                        headers={"x-forwarded-for": "198.51.100.99"})
    check("... then 'Too many sign-in attempts' (429): the made-up addresses didn't get around it",
          s == 429 and "Too many sign-in attempts" in page, str(s))
    ilog = open(os.path.join(H.WORK, "identity.log"), encoding="utf-8", errors="replace").read()
    check("... Identity saw the Bank's address for them, not the made-up ones", "198.51.100" not in ilog)
    check("the counters are in Identity's database, and logged so a crash keeps them",
          ipsql("SELECT string_agg(relpersistence, '' ORDER BY relname) FROM pg_class "
                "WHERE relname IN ('sign_in_name_strikes', 'sign_in_client_strikes')") == "pp")
    relaunch("identity")
    check("Identity is back after a restart", wait_up(P["identity"]))
    s, _, page, _ = req(P["bank"], "POST", "/identity/sign-in", anon=True,
                        form={"name": "henry", "password": "not henry's password 7"},
                        headers={"x-forwarded-for": "198.51.100.99"})
    check("... and the restart left the limit in place (429)",
          s == 429 and "Too many sign-in attempts" in page, str(s))
