"""Regression area "web-fx": web_fx_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def web_fx_tests(R):
    start("Pages: paying abroad")
    ft = "/api/transfers"
    s, js, _, _ = req(P["instructions"], "GET", ft)
    labels = {c["account_ref"]: c["label"] for c in (js or {}).get("to_choices", [])}
    check("Funds Transfer marks each payee abroad with its fee",
          s == 200 and labels.get(R["Thames Lettings"], "").endswith("· abroad: 5.00 USD fee")
          and labels.get(R["Tokyo Trading"], "").endswith("· abroad: 25.00 USD fee")
          and "abroad" not in labels.get(R["Jane Doe"], ""), str(s))
    form = {"amount": "100.00", "currency": "USD", "debtor_account": R["Jane Doe"],
            "creditor_account": R["Thames Lettings"], "reference": "rent abroad",
            "idempotency_key": secrets.token_hex(16)}
    s, js, _, _ = req(P["instructions"], "POST", ft, body=form)
    q = (js or {}).get("quote") or {}
    q1 = q.get("quote_id")
    check("a payee abroad: a quote to confirm, not a payment",
          s == 200 and js["step"] == "quote" and q1 and re.fullmatch(r"Q-[0-9a-f]{32}", q1), f"{s} {js}")
    check("... you send $100.00, they receive £78.21, at 0.7821 (mid 0.79, less 1.00%)",
          q.get("send") == "100.00" and q.get("receive") == "78.21" and q.get("target_currency") == "GBP"
          and q.get("rate") == "0.7821" and q.get("mid_rate") == "0.79" and q.get("margin") == "1.00%"
          and q.get("rail") == "Bacs, through the correspondent bank", str(q))
    check("... plus the $5.00 Bacs fee: $105.00 leaves the account",
          q.get("fee") == "5.00" and q.get("total") == "105.00", str(q))
    check("... with both accounts by name, and when the rate runs out",
          "Thames Lettings" in q.get("to", "") and "Jane Doe" in q.get("from", "")
          and re.fullmatch(r"\d\d:\d\d:\d\d", q.get("expires", "")), str(q))
    n = broker("GET", "/v1/instructions?status=pending&limit=200")[1]
    check("... and nothing is paid yet", not any(i["reference"] == "rent abroad" for i in n))
    s, js2, _, _ = req(P["instructions"], "POST", ft, body=dict(form, amount="50", currency="GBP"))
    q2_ = (js2 or {}).get("quote") or {}
    check("... or give what arrives: £50.00 costs $63.93 (50 / 0.7821)",
          s == 200 and q2_.get("receive") == "50.00" and q2_.get("send") == "63.93" and q2_.get("total") == "68.93",
          str(js2)[:300])
    s, js3, _, _ = req(P["instructions"], "POST", ft, body=dict(form, currency="EUR"))
    check("... in neither currency, it says which to use (400)",
          s == 400 and "Give the amount in USD" in js3["message"] and "GBP" in js3["message"], f"{s} {js3}")
    confirm = {k: q.get(k) for k in ("quote_id", "amount_minor", "currency", "debtor_account",
                                     "creditor_account", "reference", "idempotency_key")}
    s, js, _, _ = req(P["instructions"], "POST", f"{ft}/confirm", body=confirm)
    made = int(js["id"]) if s == 200 and js.get("step") == "created" else None
    got = broker("GET", f"/v1/transactions/{made}")[1] if made else {}
    check("Confirm and pay: the payment is made at the quote, with its fee",
          made and got["rail"] == "bacs" and got["amount_minor"] == 7_821 and got["fx"]["quote_id"] == q1
          and got["fx"]["source_amount_minor"] == 10_000 and got["fx"]["fee_minor"] == 500,
          f"{s} {js} {str(got)[:200]}")
    if made:
        n = psql(f"SELECT fx_fee_minor FROM payment_instructions WHERE id = {made}")
        check("... kept on the instruction", n == "500", n)
    s, js4, _, _ = req(P["instructions"], "POST", f"{ft}/confirm", body=dict(confirm, idempotency_key=str(uuid.uuid4())))
    q2 = ((js4 or {}).get("quote") or {}).get("quote_id")
    check("confirming the same quote again offers a fresh one instead",
          s == 200 and js4["step"] == "quote" and "has been used" in (js4["notice"] or "") and q2 and q2 != q1,
          f"{s} {js4}")
    psql(f"UPDATE fx_quotes SET quoted_at = now() - interval '3 minutes', expires_at = now() - interval '1 minute' "
         f"WHERE id = '{q2}'")
    s, js5, _, _ = req(P["instructions"], "POST", f"{ft}/confirm",
                       body=dict(confirm, quote_id=q2, idempotency_key=str(uuid.uuid4())))
    q5 = (js5 or {}).get("quote") or {}
    q3 = q5.get("quote_id")
    check("a quote that ran out: a fresh one, for the same amount received",
          s == 200 and "expired" in (js5.get("notice") or "") and q3 and q3 not in (q1, q2)
          and q5.get("receive") == "78.21", f"{s} {js5}")
    s, js6, _, _ = req(P["instructions"], "POST", f"{ft}/confirm",
                       body=dict(confirm, amount_minor="7822", quote_id=q3, idempotency_key=str(uuid.uuid4())))
    check("a confirm that doesn't match its quote is refused (400)", s == 400, f"{s} {js6}")
    s, js7, _, _ = req(P["instructions"], "GET", f"{ft}?status=pending")
    check("the list says what it cost and at what rate",
          any(r["fx_note"] and "for 100.00 USD + 5.00 USD fee at 0.7821" in r["fx_note"] for r in js7["rows"]), "")
    s, js8, _, _ = req(P["instructions"], "GET", f"{ft}?status=failed")
    reasons = " ".join(r["failure_reason"] or "" for r in js8["rows"])
    check("... and why a payment abroad failed", "account closed" in reasons and "beneficiary bank rejected" in reasons,
          reasons[:300])
    s, js9, _, _ = req(P["instructions"], "POST", ft, body=dict(form, creditor_account=R["Tokyo Trading"], amount="10"))
    q9 = (js9 or {}).get("quote") or {}
    check("... and a wire, in yen",
          s == 200 and q9.get("rail") == "Wire, through the correspondent bank" and q9.get("receive") == "1,487"
          and q9.get("target_currency") == "JPY", str(js9)[:300])
    if made:
        set_status(made, "cancelled")
