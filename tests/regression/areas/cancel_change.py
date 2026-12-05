"""Regression area "cancel-change": cancel_change_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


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
