"""Regression area "book": book_payee_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def book_payee_tests(R):
    """One place for payments and transfers (`/v1/instructions`), and paying someone at
    this Bank: they're added like any payee, as a US bank account with the Bank's routing
    number, and paid by book, at once, into their deposit account."""
    start("Instructions: payments and transfers in one place")
    body = lambda d, c, amount=100, ref="one place": {"amount_minor": amount, "currency": "USD",
                                                       "debtor_account": d, "creditor_account": c, "reference": ref}
    s, t, text, _ = broker("POST", "/v1/instructions", body(R["Jane Doe"], R["Acme Supplies"]))
    check("between two of one person's accounts it's a transfer", s == 201 and t["kind"] == "transfer",
          f"{s} {text[:160]}")
    _, bob_dep, _, _ = broker("POST", "/v1/bank-accounts", {"name": "Bob Book", "owner": "bob", "details": {
        "kind": "deposit", "account_type": "checking"}}, user="alice")
    _, bob_ext, _, _ = broker("POST", "/v1/external-accounts", {"name": "Bob Elsewhere 2", "details": {
        "kind": "us_bank", "routing_number": "021000021", "account_number": "7100710071",
        "account_type": "checking"}}, user="bob")
    s, p, text, _ = broker("POST", "/v1/instructions", body(R["Jane Doe"], bob_ext["account_ref"]), user="alice")
    check("... and to someone else's a payment", s == 201 and p["kind"] == "payment", f"{s} {text[:160]}")
    s, js, _, _ = broker("GET", "/v1/instructions?limit=200")
    kinds = {i["kind"] for i in js} if s == 200 else set()
    check("its list holds payments and transfers, nothing else", s == 200 and kinds <= {"payment", "transfer"}
          and t["id"] in {i["id"] for i in js}, str(kinds))
    bill = next((i for i in broker("GET", "/v1/bill-payments?limit=1")[1]), None)
    s, _, _, _ = broker("GET", f"/v1/instructions/{bill['id']}") if bill else (404, 0, 0, 0)
    check("... and a bill payment isn't in it (404)", s == 404, str(s))
    not_sent_yet(t["id"])
    s, js, _, _ = broker("POST", f"/v1/instructions/{t['id']}/cancel")
    check("cancel one there", s == 200 and js["status"] == "cancelled", str(s))
    s, _, text, _ = broker("POST", "/v1/instructions", dict(body(R["Jane Doe"], R["Acme Supplies"]), kind="payment"))
    check("the Broker decides the kind: a body that names one is refused (400)", s == 400, f"{s} {text[:120]}")
    s, _, text, _ = broker("POST", "/v1/instructions", body(R["Jane Doe"], R["City Power"]))
    check("a biller is paid from Bill payments, not here", s == 400 and "bill payment" in text, f"{s} {text[:160]}")
    set_status(p["id"], "cancelled")

    start("Paying someone at this Bank")
    sam = ISSUED.get("sam saver")
    check("(the test knows Sam Saver's deposit number, from the ACH file)", bool(sam))
    if not sam:
        return
    here = lambda name, number, user="bob": broker("POST", "/v1/external-accounts", {"name": name, "details": {
        "kind": "us_bank", "routing_number": BANK_ROUTING, "account_number": number,
        "account_type": "checking"}}, user=user)
    s, payee, text, _ = here("Sam at this Bank", sam)
    check("bob adds Sam (at this Bank) as a payee: an outside US bank account with this Bank's routing number",
          s == 201 and payee["account_ref"].startswith("EXT-") and payee["details"]["routing_number"] == BANK_ROUTING
          and sam not in text, f"{s} {text[:160]}")
    s, js, text, _ = broker("POST", "/v1/instructions", body(bob_dep["account_ref"], payee["account_ref"], 2_500,
                                                              "lunch"), user="bob")
    check("bob pays him: booked at once, a payment (Sam's money is regress-bot's)",
          s == 201 and js["rail"] == "book" and js["status"] == "completed" and js["kind"] == "payment",
          f"{s} {text[:200]}")
    pid = js.get("id") if s == 201 else None
    check("... with bob's payee as the creditor, and Sam's ACC- reference nowhere in bob's answer",
          s == 201 and js["creditor_account"] == payee["account_ref"] and R["Sam Saver"] not in text
          and "paid_into" not in js, text[:200])
    if pid:
        _, js, text, _ = broker("GET", f"/v1/transactions/{pid}", user="bob")
        check("... nor when bob reads it back", R["Sam Saver"] not in text and "paid_into" not in js, text[:200])
        s, js, _, _ = broker("GET", f"/v1/transactions/{pid}")
        check("regress-bot (Sam's owner) sees it, and which of its accounts it went into",
              s == 200 and js.get("paid_into") == R["Sam Saver"], str(js)[:200])
        check("... in its list too", pid in {i["id"] for i in broker("GET", "/v1/instructions?limit=200")[1]})
        s, js, _, _ = broker("GET", f"/v1/transactions/{pid}", user="alice")
        check("an admin sees where it went", js.get("paid_into") == R["Sam Saver"], str(js)[:200])
        row = psql(f"SELECT book_account || '|' || rail || '|' || status FROM payment_instructions WHERE id = {pid}")
        check("stored: the deposit, book, completed", row == f"{R['Sam Saver']}|book|completed", row)
        s, _, text, _ = broker("POST", f"/v1/instructions/{pid}/cancel", user="bob")
        check("... and, booked, it can't be cancelled (409)", s == 409, f"{s} {text[:120]}")
        s, fj, _, _ = req(P["instructions"], "GET", "/api/transfers")
        check("the Instructions page shows the admin where it went",
              any(r["id"] == str(pid) and r["to"]["detail"].startswith(f"into {R['Sam Saver']}") for r in fj["rows"]))
    s, _, text, _ = broker("POST", "/v1/instructions", body(payee["account_ref"], bob_dep["account_ref"]), user="bob")
    check("a payee at this Bank is only ever paid, never paid from (400)",
          s == 400 and "never paid from" in text, f"{s} {text[:160]}")
    s, nobody, _, _ = here("No One Here", "5550000001")
    s, _, text, _ = broker("POST", "/v1/instructions", body(bob_dep["account_ref"], nobody["account_ref"]), user="bob")
    check("a payee whose number no deposit here has is refused, naming nothing",
          s == 400 and "no open account here" in text and "ACC-" not in text, f"{s} {text[:160]}")
    sam_acct = next(a for a in broker("GET", "/v1/bank-accounts?limit=200")[1] if a["account_ref"] == R["Sam Saver"])
    acct_status(sam_acct, "frozen")
    s, _, text2, _ = broker("POST", "/v1/instructions", body(bob_dep["account_ref"], payee["account_ref"]), user="bob")
    check("... and so is one whose deposit is frozen, in the same words",
          s == 400 and text2.replace(payee["account_ref"], "X") == text.replace(nobody["account_ref"], "X"),
          f"{text2[:120]} | {text[:120]}")
    acct_status(sam_acct, "active")
    s, own, _, _ = here("Me, at Jane", ISSUED.get("jane doe", "0"), user="regress-bot")
    s, js, text, _ = broker("POST", "/v1/instructions", body(R["Sam Saver"], own["account_ref"]))
    check("regress-bot pays its own deposit through a payee: a transfer, booked",
          s == 201 and js["kind"] == "transfer" and js["rail"] == "book", f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", "/v1/instructions", body(R["Jane Doe"], own["account_ref"]))
    check("... but not from the deposit it matches (400)", s == 400 and "paid from" in text, f"{s} {text[:160]}")
    s, js, _, _ = req(P["instructions"], "POST", "/api/transfers", headers={"authorization": H.BOB_AUTH},
                      body={"amount": "4.00", "currency": "USD", "debtor_account": bob_dep["account_ref"],
                            "creditor_account": payee["account_ref"], "reference": "web lunch",
                            "idempotency_key": secrets.token_hex(16)})
    check("bob pays Sam on the page: a payment, booked on its date", s == 200 and js["message"].startswith("Payment #")
          and "booked that day" in js["message"], f"{s} {js}")
    if s == 200:
        books_due(js["id"])
