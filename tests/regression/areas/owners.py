"""Regression area "owners": owner_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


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
