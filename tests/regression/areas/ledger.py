"""Regression area "ledger": ledger_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def ledger_tests(R):
    start("Ledger: balances, holds and funds")

    def acct(a):
        return broker("GET", acct_path(a), user="alice")[1]

    def cash(a, amount, user="alice", memo="till"):
        return broker("POST", f"/v1/bank-accounts/{a['id']}/deposits", {"amount_minor": amount, "memo": memo},
                      user=user)

    def charge(a, amount, merchant="Corner Grocery", user="alice"):
        return broker("POST", f"/v1/bank-accounts/{a['id']}/charges", {"amount_minor": amount, "merchant": merchant},
                      user=user)

    H.FUND_NEW_DEPOSITS = False
    try:
        s, d1, text, _ = open_bank("Lena Ledger", {"kind": "deposit", "account_type": "checking"})
        s2, d2, _, _ = open_bank("Lena Savings", {"kind": "deposit", "account_type": "savings"})
    finally:
        H.FUND_NEW_DEPOSITS = True
    check("a new deposit starts at 0.00, nothing held", s == 201 and d1["balance_minor"] == 0
          and d1["held_minor"] == 0, text[:200])
    s, ext, _, _ = open_ext("Lena Elsewhere", {"kind": "us_bank", "routing_number": "021000021",
                                                 "account_number": "55544433", "account_type": "checking"})
    PLAIN.add("55544433")
    e = ext["account_ref"]
    # The money is checked as a payment is sent, not when it's made.
    s, short, text, _ = instr("payment", 1_000, "USD", d1["account_ref"], e, "ledger-short")
    check("a payment from it is made (201, pending): its money is checked when it's sent",
          s == 201 and short["status"] == "pending", f"{s} {text[:200]}")
    write_file("ach")
    got = broker("GET", f"/v1/transactions/{short['id']}")[1]
    check("... sent: failed, saying what was there", got["status"] == "failed"
          and "0.00 USD available" in (got.get("failure_reason") or ""), str(got)[:300])
    s, bk, text, _ = instr("transfer", 1_000, "USD", d1["account_ref"], d2["account_ref"], "ledger-short")
    check("... and a book transfer, on its date", s == 201 and bk["status"] == "failed"
          and "not enough money" in (bk.get("failure_reason") or ""), f"{s} {text[:200]}")

    s, _, text, _ = cash(d1, 10_000, user="regress-bot")
    check("only an admin records a cash deposit (403)", s == 403, f"{s} {text[:160]}")
    for amount, why in ((0, "zero"), (-5, "negative"), (100_000_001, "over $1,000,000.00")):
        s, _, text, _ = cash(d1, amount)
        check(f"a cash deposit of {why} is refused (400)", s == 400, f"{s} {text[:160]}")
    s, _, text, _ = cash(d1, 10_000, memo="x" * 101)
    check("... and a memo over 100 characters (400)", s == 400, f"{s} {text[:160]}")
    s, js, text, _ = cash(d1, 10_000)
    check("cash deposit of 100.00 (admin): the balance is 100.00", s == 200 and js["balance_minor"] == 10_000,
          f"{s} {text[:200]}")
    audit = psql(f"SELECT detail FROM audit_log WHERE action = 'ledger.cash_deposit' AND target = 'account {d1['account_ref']}'")
    check("... in the audit log", audit == "100.00 USD paid in: till", audit)

    # A payment out holds its amount once it's sent, until it's final.
    s, p1, text, _ = instr("payment", 6_000, "USD", d1["account_ref"], e, "ledger-hold-1")
    check("a payment of 60.00 out of 100.00: made (201), pending, nothing held yet",
          s == 201 and p1["status"] == "pending" and acct(d1)["held_minor"] == 0, text[:200])
    write_file("ach")
    a = acct(d1)
    check("... sent: balance still 100.00, 60.00 held, 40.00 available",
          a["balance_minor"] == 10_000 and a["held_minor"] == 6_000, json.dumps(a)[:300])
    s, p3, text, _ = instr("payment", 4_001, "USD", d1["account_ref"], e, "ledger-hold-2")
    s, p2, text, _ = instr("payment", 4_000, "USD", d1["account_ref"], e, "ledger-hold-2")
    write_file("ach")
    got = broker("GET", f"/v1/transactions/{p3['id']}")[1]
    check("another of 40.01 fails as it's sent: only 40.00 available",
          got["status"] == "failed" and "40.00 USD available" in (got.get("failure_reason") or ""), str(got)[:300])
    check("... 40.00 is fine: nothing left available", acct(d1)["held_minor"] == 10_000
          and broker("GET", f"/v1/transactions/{p2['id']}")[1]["status"] == "submitted")
    s, _, _, _ = set_status(p2["id"], "failed")
    a = acct(d1)
    check("the bank failing one lets go of its hold (40.00 available again)", s == 200 and a["held_minor"] == 6_000,
          json.dumps(a)[:300])
    s, _, _, _ = set_status(p1["id"], "failed")

    # A book transfer moves the money at once.
    s, t, text, _ = instr("transfer", 2_500, "USD", d1["account_ref"], d2["account_ref"], "ledger-book")
    a1, a2 = acct(d1), acct(d2)
    check("a book transfer of 25.00 moves it at once: 75.00 and 25.00",
          s == 201 and t["status"] == "completed" and a1["balance_minor"] == 7_500 and a2["balance_minor"] == 2_500,
          f"{s} {a1.get('balance_minor')} {a2.get('balance_minor')} {text[:160]}")
    lines = psql(f"SELECT account || ' ' || amount_minor FROM ledger_lines l JOIN ledger_entries e ON e.id = l.entry_id "
                 f"WHERE e.instruction_id = {t['id']} ORDER BY amount_minor")
    check("... as one entry: one account down, the other up",
          lines.split("\n") == [f"{d1['account_ref']} -2500", f"{d2['account_ref']} 2500"], lines)
    s, st, text, _ = broker("GET", f"/v1/bank-accounts/{d1['id']}/ledger", user="regress-bot")
    check("the statement, newest first, with the balance after each line",
          s == 200 and [(x["kind"], x["amount_minor"], x["balance_after_minor"]) for x in st]
          == [("book", -2_500, 7_500), ("cash_deposit", 10_000, 10_000)]
          and st[0]["instruction_id"] == t["id"], f"{s} {text[:300]}")
    s, _, _, _ = broker("GET", f"/v1/bank-accounts/{d1['id']}/ledger", user="bob")
    check("... someone else's statement is 404", s == 404)

    # A payment out only moves money once it completes.
    s, sb, _, _ = add_biller("Ledger Check Co", "other", addr("9 Ledger Ln", "Boise", "ID", "83702"))
    s, bill, _, _ = open_bill(sb["id"], "LEDGERCHK77")
    PLAIN.add("LEDGERCHK77")
    s, chk, text, _ = instr("bill_payment", 1_500, "USD", d1["account_ref"], bill["account_ref"], "ledger-check")
    s, js, text, _ = broker("POST", "/settlement/batches", {"rail": "check", "limit": 1}, auth=True)
    mine = s == 201 and js["items"] and js["items"][0]["instruction"]["id"] == chk["id"]
    check("a check claimed (only ours was waiting)", mine, f"{s} {text[:200]}")
    if mine:
        broker("POST", f"/settlement/batches/{js['batch']['id']}/written",
               {"file_name": "check-ledger.csv", "file_sha256": "b" * 64}, auth=True)
        a = acct(d1)
        check("... while submitted: still held, nothing posted", a["balance_minor"] == 7_500
              and a["held_minor"] == 1_500, json.dumps(a)[:300])
        s, _, _, _ = set_status(chk["id"], "completed")
        a = acct(d1)
        check("once completed: posted (60.00 left), no longer held",
              s == 200 and a["balance_minor"] == 6_000 and a["held_minor"] == 0, json.dumps(a)[:300])
        gl = psql(f"SELECT account || ' ' || amount_minor FROM ledger_lines l JOIN ledger_entries e "
                  f"ON e.id = l.entry_id WHERE e.instruction_id = {chk['id']} ORDER BY amount_minor")
        check("... against the check rail's clearing account",
              gl.split("\n") == [f"{d1['account_ref']} -1500", "GL:clearing:check 1500"], gl)

    # A card: an admin posts its charges, up to its limit; a payment can't pay more than is owed.
    H.FUND_NEW_DEPOSITS = False
    try:
        s, card, _, _ = open_bank("Lena Card", {"kind": "credit_card", "credit_limit_minor": 50_000})
    finally:
        H.FUND_NEW_DEPOSITS = True
    check("a new card owes nothing", card["balance_minor"] == 0, json.dumps(card)[:200])
    s, _, text, _ = charge(card, 1_000, user="regress-bot")
    check("only an admin posts a charge (403)", s == 403, f"{s} {text[:160]}")
    s, _, text, _ = charge(card, 1_000, merchant="  ")
    check("... naming the merchant (400)", s == 400 and "merchant" in text, f"{s} {text[:160]}")
    s, _, text, _ = charge(card, 50_001)
    check("a charge over the credit limit is refused (400)", s == 400 and "credit limit" in text, f"{s} {text[:160]}")
    s, js, text, _ = charge(card, 20_000)
    check("a charge of 200.00: owed 200.00", s == 200 and js["balance_minor"] == -20_000, f"{s} {text[:200]}")
    s, _, text, _ = charge(card, 30_001)
    check("... then 300.01 more is over the limit (400)", s == 400, f"{s} {text[:160]}")
    s, _, text, _ = cash(card, 1_000)
    check("cash can't be deposited to a card (400)", s == 400, f"{s} {text[:160]}")
    s, _, text, _ = charge(d1, 1_000)
    check("... nor a deposit charged (400)", s == 400, f"{s} {text[:160]}")
    s, op, text, _ = instr("bill_payment", 20_001, "USD", R["Jane Doe"], card["account_ref"], "ledger-overpay")
    check("paying 200.01 on a card that owes 200.00 fails on its date",
          s == 201 and op["status"] == "failed" and "more than is owed" in (op.get("failure_reason") or ""),
          f"{s} {text[:200]}")
    s, _, text, _ = instr("bill_payment", 15_000, "USD", R["Jane Doe"], card["account_ref"], "ledger-card")
    a = acct(card)
    check("paying 150.00: 50.00 owed", s == 201 and a["balance_minor"] == -5_000, f"{s} {text[:200]}")

    # Two payments at once can't both spend the same money.
    H.FUND_NEW_DEPOSITS = False
    try:
        s, d3, _, _ = open_bank("Lena Race", {"kind": "deposit", "account_type": "checking"})
    finally:
        H.FUND_NEW_DEPOSITS = True
    cash(d3, 10_000)
    results = []

    def spend():
        results.append(instr("payment", 6_000, "USD", d3["account_ref"], e, "ledger-race")[0])

    threads = [threading.Thread(target=spend) for _ in range(4)]
    for th in threads:
        th.start()
    for th in threads:
        th.join()
    check("4 payments of 60% at once: all made", results == [201] * 4, str(results))
    write_file("ach")
    raced = [i for i in broker("GET", "/v1/transactions?limit=200", user="alice")[1] if i["reference"] == "ledger-race"]
    check("... sent: exactly one goes, the rest fail for want of money",
          sorted(i["status"] for i in raced) == ["failed", "failed", "failed", "submitted"], str(raced)[:300])
    for i in raced:
        if i["status"] == "submitted":
            set_status(i["id"], "failed")

    start("Ledger: it always balances, and is only added to")
    out = psql("SELECT count(*) FROM (SELECT entry_id FROM ledger_lines GROUP BY entry_id, currency "
               "HAVING sum(amount_minor) <> 0) x")
    check("every entry sums to zero", out == "0", out)
    try:
        psql("BEGIN; INSERT INTO ledger_entries (kind, actor) VALUES ('cash_deposit', 'mallory'); "
             f"INSERT INTO ledger_lines (entry_id, account, currency, amount_minor) "
             f"VALUES (currval('ledger_entries_id_seq'), '{d1['account_ref']}', 'USD', 100); COMMIT;")
        check("an entry that doesn't balance is refused at commit", False)
    except RuntimeError as err:
        check("an entry that doesn't balance is refused at commit", "does not balance" in str(err), str(err)[:160])
    a = acct(d1)
    check("... and the balance is untouched", a["balance_minor"] == 6_000, json.dumps(a)[:200])
