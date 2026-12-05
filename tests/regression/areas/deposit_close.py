"""Regression area "deposit-close": deposit_close_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def deposit_close_tests(R):
    """A deposit closes only once it holds nothing, and nothing is on its way from or into
    it: its money is never left in a closed account."""
    start("Accounts: closing a deposit that still holds money")
    H.FUND_NEW_DEPOSITS = False
    try:
        s, dep, text, _ = open_bank("Clara Closer", {"kind": "deposit", "account_type": "checking"})
        s2, od, _, _ = open_bank("Oscar Overdrawn", {"kind": "deposit", "account_type": "checking"})
    finally:
        H.FUND_NEW_DEPOSITS = True
    check("(a new deposit, at 0.00)", s == 201, f"{s} {text[:160]}")
    if s != 201:
        return
    ref = dep["account_ref"]
    s, _, text, _ = instr("payment", 2_500, "USD", R["Jane Doe"], ref, "fill it")
    check("(25.00 paid into it, on the book)", s == 201, f"{s} {text[:160]}")
    s, _, text, _ = acct_status(dep, "closed")
    check("closing it while it holds 25.00 is refused (409), saying how much",
          s == 409 and "still holds 25.00 USD" in text, f"{s} {text[:200]}")

    s, out, text, _ = instr("payment", 1_000, "USD", ref, R["Acme Supplies"], "on its way")
    check("(10.00 on its way out, pending)", s == 201 and out.get("status") == "pending", f"{s} {text[:160]}")
    s, _, text, _ = acct_status(dep, "closed")
    check("... and while an instruction from it is pending, refused naming it",
          s == 409 and "while 1 instruction from or into it is still pending" in text, f"{s} {text[:200]}")
    set_status(out.get("id"), "cancelled")

    s, _, text, _ = instr("payment", 2_500, "USD", ref, R["Jane Doe"], "empty it")
    check("(all 25.00 moved back out, on the book)", s == 201, f"{s} {text[:160]}")
    s, js, text, _ = acct_status(dep, "closed")
    check("at 0.00 with nothing in flight, it closes", s == 200 and js.get("status") == "closed", f"{s} {text[:160]}")
    s, _, text, _ = instr("payment", 100, "USD", R["Jane Doe"], ref, "too late")
    check("... and takes no more money", s in (400, 409), f"{s} {text[:160]}")

    # Overdrawn (only possible by hand here): refused too.
    if s2 == 201:
        psql("WITH e AS (INSERT INTO ledger_entries (kind, actor, memo) VALUES ('cash_deposit', 'regression', "
             "'overdraw') RETURNING id) INSERT INTO ledger_lines (entry_id, account, currency, amount_minor) "
             f"SELECT id, '{od['account_ref']}', 'USD', -700 FROM e UNION ALL SELECT id, 'GL:cash', 'USD', 700 FROM e")
        s, _, text, _ = acct_status(od, "closed")
        check("an overdrawn one is refused, saying by how much",
              s == 409 and "overdrawn by 7.00 USD" in text, f"{s} {text[:200]}")
