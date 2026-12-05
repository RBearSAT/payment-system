"""Regression area "fx": fx_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def fx_tests(R):
    """Quotes and payments abroad. The mock's rates are fixed: USD -> GBP 0.79,
    USD -> JPY 150.25; the Bank's markup is 1%, so customers get 0.7821 and 148.7475."""
    start("FX: quotes")
    s, q, text, _ = quote(R["Jane Doe"], R["Thames Lettings"], send=10_000)
    check("quote $100.00 to a UK account: GBP at mid 0.79 less 1% = 0.7821, so £78.21",
          s == 201 and q["rate"] == "0.7821" and q["mid_rate"] == "0.79" and q["margin_bps"] == 100
          and q["source_amount_minor"] == 10_000 and q["source_currency"] == "USD"
          and q["target_amount_minor"] == 7_821 and q["target_currency"] == "GBP" and q["rail"] == "bacs",
          f"{s} {text[:300]}")
    check("... plus the Bank's flat Bacs fee of $5.00", s == 201 and q.get("fee_minor") == 500, str(q)[:200])
    if s == 201:
        check("... kept with the quote", psql(f"SELECT fee_minor FROM fx_quotes WHERE id = '{q['id']}'") == "500")
    if s == 201:
        held = (datetime.datetime.fromisoformat(q["expires_at"].replace("Z", "+00:00"))
                - datetime.datetime.fromisoformat(q["quoted_at"].replace("Z", "+00:00"))).total_seconds()
        check("... held for two minutes", abs(held - 120) < 1, str(held))
        check("... with an id that can't be guessed", re.fullmatch(r"Q-[0-9a-f]{32}", q["id"]) is not None, q["id"])
    s, tk, text, _ = open_ext("Tokyo Trading", {"kind": "other_bank", "country": "JP", "bic": "MHCBJPJT",
                                                "account_number": "7654321"}, "JPY")
    check("(a wire account in Japan, in yen)", s == 201, f"{s} {text[:160]}")
    PLAIN.add("7654321")
    R["Tokyo Trading"] = tk.get("account_ref") if s == 201 else None
    s, q, text, _ = quote(R["Jane Doe"], R["Tokyo Trading"], send=10_000)
    check("yen have no decimals: $100.00 at 148.7475 = ¥14,874.75, rounded to ¥14,875",
          s == 201 and q["target_amount_minor"] == 14_875 and q["rail"] == "wire", f"{s} {text[:300]}")
    check("... a wire's fee is $25.00", s == 201 and q.get("fee_minor") == 2_500, str(q)[:200])
    s, q, text, _ = quote(R["Jane Doe"], R["Tokyo Trading"], receive=15_000)
    check("... or say what arrives: ¥15,000 costs $100.84 (15000 / 148.7475 = 100.8420)",
          s == 201 and q["source_amount_minor"] == 10_084 and q["target_amount_minor"] == 15_000,
          f"{s} {text[:300]}")
    s, q, text, _ = quote(R["Jane Doe"], R["Café Lumière"], receive=1)
    check("... a cent abroad still costs at least a cent", s == 201 and q["source_amount_minor"] == 1, text[:200])

    def bad_quote(label, status, contains, **kw):
        body = dict(d=R["Jane Doe"], c=R["Thames Lettings"], send=100)
        body.update(kw)
        s, _, text, _ = quote(**body)
        check(f"refuse a quote {label} ({status})", s == status and contains.lower() in text.lower(),
              f"{s} {text[:200]}")
    bad_quote("with both amounts", 400, "one of them", receive=100)
    bad_quote("with neither amount", 400, "one of them", send=None)
    bad_quote("for nothing", 400, "amount", send=0)
    bad_quote("to an account at home", 400, "nothing to quote", c=R["Acme Supplies"])
    bad_quote("between two of the Bank's own accounts", 400, "nothing to quote", c=R["Sam Saver"])
    bad_quote("to an account that isn't there", 400, "isn't one of yours", c="EXT-99999999")
    bad_quote("from a frozen account", 400, "frozen", d=R["Frozen Fiona"])
    bad_quote("to a closed account", 400, "closed", c=R["Close Me UK"])
    bad_quote("over the Bacs limit", 400, "Bacs", receive=2_000_000_001, send=None)
    bad_quote("for a wire over $10,000,000", 400, "at most", c=R["Tokyo Trading"], send=1_000_000_001)
    s, _, _, _ = broker("POST", "/v1/fx/quotes", {"debtor_account": R["Jane Doe"],
                                                  "creditor_account": R["Thames Lettings"], "send_amount_minor": 1},
                        token=H.TOKEN)
    check("the Settlement app can't ask for quotes (403)", s == 403, str(s))

    start("FX: taking a quote")
    s, q, _, _ = quote(R["Jane Doe"], R["Tokyo Trading"], receive=15_000)
    s, w, text, _ = instr("payment", 15_000, "JPY", R["Jane Doe"], R["Tokyo Trading"], "wire to Tokyo",
                          quote=q["id"])
    good = (s == 201 and w["rail"] == "wire" and w["status"] == "pending" and w["amount_minor"] == 15_000
            and w["currency"] == "JPY" and w.get("fx", {}).get("source_amount_minor") == 10_084
            and w["fx"]["rate"] == "148.7475" and w["fx"]["mid_rate"] == "150.25" and w["fx"]["quote_id"] == q["id"])
    check("a wire, at its quote: ¥15,000 for $100.84 at 148.7475, pending", good, f"{s} {text[:400]}")
    if s == 201:
        row = psql(f"SELECT source_amount_minor, source_currency, fx_rate, fx_margin_bps, fx_quote_id "
                   f"FROM payment_instructions WHERE id = {w['id']}")
        check("... the rate is kept exactly (NUMERIC 18,8)", row == f"10084|USD|148.74750000|100|{q['id']}", row)
        used = psql(f"SELECT used_at IS NOT NULL FROM fx_quotes WHERE id = '{q['id']}'")
        check("... and the quote is used up", used == "t", used)
        n = psql(f"SELECT count(*) FROM audit_log WHERE target = 'instruction {w['id']}' "
                 f"AND detail LIKE '%at 148.7475 plus a fee of 25.00 USD (quote {q['id']};%'")
        check("... and the log says at what rate, and the fee", n == "1", n)
        s2, _, text, _ = instr("payment", 15_000, "JPY", R["Jane Doe"], R["Tokyo Trading"], "again", quote=q["id"])
        check("a quote can't be used twice (409)", s2 == 409 and "used" in text, f"{s2} {text[:160]}")
        set_status(w["id"], "cancelled")
    s, q, _, _ = quote(R["Jane Doe"], R["Thames Lettings"], send=10_000)
    s2, _, text, _ = instr("payment", 7_821, "GBP", R["Jane Doe"], R["Thames Lettings"], "alice's", quote=q["id"],
                           user="alice")
    check("someone else's quote is refused, even for an admin who may use the accounts (403)",
          s2 == 403 and "someone else" in text, f"{s2} {text[:160]}")
    s2, _, text, _ = instr("payment", 7_821, "GBP", R["Jane Doe"], R["Thames Lettings"], "bob's", quote=q["id"],
                           user="bob")
    check("... and a user can't get as far as the quote with someone else's accounts (400)",
          s2 == 400 and "isn't one of yours" in text, f"{s2} {text[:160]}")
    s2, _, text, _ = instr("payment", 7_822, "GBP", R["Jane Doe"], R["Thames Lettings"], "more", quote=q["id"])
    check("a payment for another amount than its quote is refused (400)", s2 == 400 and "78.21" in text,
          f"{s2} {text[:160]}")
    s2, _, text, _ = instr("payment", 7_821, "GBP", R["Sam Saver"], R["Thames Lettings"], "other", quote=q["id"])
    check("... and from another account (400)", s2 == 400 and "accounts" in text, f"{s2} {text[:160]}")
    psql(f"UPDATE fx_quotes SET quoted_at = now() - interval '3 minutes', "
         f"expires_at = now() - interval '1 minute' WHERE id = '{q['id']}'")
    s2, _, text, _ = instr("payment", 7_821, "GBP", R["Jane Doe"], R["Thames Lettings"], "late", quote=q["id"])
    check("an expired quote is refused (409)", s2 == 409 and "expired" in text, f"{s2} {text[:160]}")
    s2, _, text, _ = instr("payment", 100, "USD", R["Jane Doe"], R["Acme Supplies"], "ach", quote=q["id"])
    check("a payment at home can't take a quote (400)", s2 == 400 and "only payments abroad" in text,
          f"{s2} {text[:160]}")
    s2, _, text, _ = instr("payment", 100, "GBP", R["Jane Doe"], R["Thames Lettings"], "made up",
                           quote="Q-" + "0" * 32)
    check("a quote that doesn't exist is refused (400)", s2 == 400 and "no quote" in text, f"{s2} {text[:160]}")
    s2, _, text, _ = instr("payment", 100, "GBP", R["Jane Doe"], R["Thames Lettings"], "junk", quote="'; DROP")
    check("... and so is one that isn't a quote id (400)", s2 == 400, f"{s2} {text[:160]}")
    n = psql("SELECT count(*) FROM payment_instructions WHERE rail = 'wire' AND fx_quote_id IS NULL")
    check("every wire has its quote", n == "0", n)
    try:
        psql("INSERT INTO payment_instructions (kind, amount_minor, currency, debtor_account, creditor_account, "
             f"reference, rail, status, fx_rate, submitted_by, payment_date, sends_on) VALUES ('payment', 1, 'JPY', "
             f"'{R['Jane Doe']}', '{R['Tokyo Trading']}', 'half', 'wire', 'pending', 1, 'regress-bot', "
             "current_date + 7, current_date)")
        check("the database refuses half the FX details", False, "inserted")
    except RuntimeError as e:
        check("the database refuses half the FX details", "fx_all_or_nothing" in str(e), str(e)[:200])
