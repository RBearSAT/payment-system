"""Regression area "billers": biller_switch_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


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
