"""Regression area "payment-dates": payment_date_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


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
