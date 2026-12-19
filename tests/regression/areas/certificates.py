"""Regression area "certificates": certificates of deposit (term deposits). A certificate
product has a term and an early-close penalty; a CD is funded once, pays nothing out,
takes nothing more in, and at maturity renews or pays out as its owner chose (told 30
days ahead); closing early costs days of interest, never more than it earned.

It moves the Broker's today on (from the day after the newest closed day, so it works
after "dormancy" too), then wakes any deposit that made dormant, and goes back to today."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401

DAYS = "/v1/deposit-days"


def add_months(d, n):
    """d plus n months, on the month's last day when d's day doesn't exist then (as
    chrono's checked_add_months does)."""
    m = d.month - 1 + n
    y, m = d.year + m // 12, m % 12 + 1
    last = (datetime.date(y + (m == 12), m % 12 + 1, 1) - datetime.timedelta(days=1)).day
    return datetime.date(y, m, min(d.day, last))


def newest_closed():
    s, js, _, _ = broker("GET", DAYS + "?limit=1", user="alice")
    return datetime.date.fromisoformat(js[0]["day"]) if s == 200 and js else None


def wait_closed_through(day, seconds=120):
    deadline = time.monotonic() + seconds
    while newest_closed() != day and time.monotonic() < deadline:
        time.sleep(0.5)
    return newest_closed()


def move_to(day):
    """Restart the Broker with its today at `day`: it closes every day before it."""
    relaunch("broker", PAYSYS_TODAY=str(day))
    up = wait_up(P["broker"])
    closed = wait_closed_through(day - datetime.timedelta(days=1))
    return up and closed == day - datetime.timedelta(days=1)


def cd_row(ref):
    return psql("SELECT coalesce(started_on::text, '-') || ' ' || coalesce(matures_on::text, '-') || ' ' "
                "|| coalesce(principal_minor::text, '-') || ' ' || at_maturity || ' ' "
                "|| coalesce(pay_out_to, '-') || ' ' || coalesce(grace_ends::text, '-') || ' ' || renewals "
                f"FROM certificates WHERE account_ref = '{ref}'")


def posted(ref):
    return int(psql(f"SELECT ledger_posted('{ref}')"))


def told(ref, kind):
    return psql("SELECT coalesce(string_agg(message, ' | ' ORDER BY id), '') FROM notices "
                f"WHERE account_ref = '{ref}' AND kind = '{kind}' AND owner = 'regress-bot'")


def certificate_tests(R):
    start("Certificates of deposit: a term, funded once, renewed or paid out at maturity")
    b = P["bank"]
    # The Broker's today: the day after the newest it closed (later than the real today
    # once "interest" or "dormancy" have moved it on).
    d0 = max(eastern_today(), (newest_closed() or eastern_today()) + datetime.timedelta(days=1))
    check(f"the Broker restarts on {d0}", move_to(d0))

    # Products: a certificate has a term and a penalty, and nothing else does.
    product = {"name": "Regress 1-Month CD", "kind": "certificate", "apy": "3.65", "min_opening": "1000",
               "term_months": "1", "penalty_days": "30"}
    for label, change, says in (
            ("without a term", {"term_months": ""}, "needs a term"),
            ("with a monthly fee", {"monthly_fee": "5"}, "no monthly fee"),
            ("with nothing to open with", {"min_opening": ""}, "at least 0.01"),
            ("with an 11-year term", {"term_months": "132"}, "between 1 and 120 months")):
        s, js, _, _ = req(b, "POST", "/accounts/api/products", body={**product, **change})
        check(f"a certificate product {label} is refused, saying why (400)",
              s == 400 and says in js.get("message", ""), f"{s} {js}")
    s, js, _, _ = req(b, "POST", "/accounts/api/products",
                      body={"name": "Regress Term Checking", "kind": "checking", "term_months": "12",
                            "penalty_days": "90"})
    check("... and a checking product with a term (400)",
          s == 400 and "nly certificates have a term" in js.get("message", ""), f"{s} {js}")
    s, js, text, _ = req(b, "POST", "/accounts/api/products", body=product)
    check("an admin adds a certificate product through Account Management",
          s == 200 and "1 month term · 3.65% APY fixed · opens with 1,000.00 · closing early costs 30 days' interest"
          in js.get("message", ""), f"{s} {text[:300]}")
    s, products, _, _ = broker("GET", "/v1/deposit-products", user="regress-bot")
    cd_product = next((p for p in products or [] if p["name"] == "Regress 1-Month CD"), None)
    check("... offered to everyone, with its term and penalty",
          cd_product and cd_product["kind"] == "certificate" and cd_product["current"]["term_months"] == 1
          and cd_product["current"]["penalty_days"] == 30, str(cd_product)[:300])
    if not cd_product:
        return
    s, js, _, _ = req(b, "GET", "/accounts/api/products")
    row = next((p for p in (js or {}).get("rows", []) if p["name"] == "Regress 1-Month CD"), {})
    check("... and the Products page shows it as one, its term and penalty in words",
          row.get("kind_label") == "Certificate of deposit" and row.get("current", {}).get("term") == "1 month"
          and row.get("current", {}).get("penalty") == "30 days' interest", str(row)[:300])

    H.FUND_NEW_DEPOSITS = False
    try:
        def open_on(name, details):
            return broker("POST", "/v1/bank-accounts",
                          {"name": name, "details": {"kind": "deposit", **details}, "owner": "regress-bot"},
                          user="alice")

        s, chk, text, _ = open_on("Cora Checking", {"account_type": "checking",
                                                    "opening_deposit": {"source": "cash", "amount_minor": 500_000}})
        check("(a checking deposit, for the money)", s == 201 and chk["status"] == "active", f"{s} {text[:200]}")
        s, _, text, _ = open_on("Xcd", {"product_id": cd_product["id"]})
        check("a CD can't open without its opening deposit (400)", s == 400 and "at least 1,000.00" in text,
              f"{s} {text[:200]}")
        s, cd, text, _ = open_on("Cal Certificate", {"product_id": cd_product["id"],
                                                     "opening_deposit": {"source": "cash", "amount_minor": 100_000}})
        if s != 201:
            check("a CD opens with cash", False, f"{s} {text[:300]}")
            return
        maturity = add_months(d0, 1)
        check("a CD opened with cash: active, its term begun today, maturing a month on, renewing by default",
              cd["status"] == "active" and cd["details"]["account_type"] == "savings"
              and cd_row(cd["account_ref"]) == f"{d0} {maturity} 100000 renew - - 0", cd_row(cd["account_ref"]))
        check("... and its account carries the term",
              (cd.get("certificate") or {}).get("matures_on") == str(maturity)
              and cd["product"]["kind"] == "certificate", str(cd.get("certificate")))
        audit = psql("SELECT actor || ': ' || detail FROM audit_log WHERE action = 'certificate.started' "
                     f"AND target = 'account {cd['account_ref']}'")
        check("... in the audit log", audit == f"broker: funded with 1,000.00 USD: a 1 month term from {d0}, "
              f"maturing {maturity}", audit)

        # One funded by a transfer from the owner's checking: waiting, then begun.
        s, cd2, text, _ = open_on("Ren Renewing", {"product_id": cd_product["id"], "opening_deposit": {
            "source": chk["account_ref"], "amount_minor": 200_000}})
        check("a CD funded from the owner's checking waits for its opening deposit, its term not begun",
              s == 201 and cd2["status"] == "pending_funding"
              and cd_row(cd2["account_ref"]) == "- - - renew - - 0", f"{s} {text[:200]} {cd_row(cd2.get('account_ref', ''))}")
        iid = psql(f"SELECT id FROM payment_instructions WHERE creditor_account = '{cd2['account_ref']}'")
        books_due(iid)
        check("... and once the transfer is posted, active, its term begun",
              psql(f"SELECT status FROM bank_accounts WHERE id = {cd2['id']}") == "active"
              and cd_row(cd2["account_ref"]) == f"{d0} {maturity} 200000 renew - - 0", cd_row(cd2["account_ref"]))

        # Funded once: no payment out of it, nothing more into it.
        s, _, text, _ = instr("transfer", 100, "USD", cd["account_ref"], chk["account_ref"], "out of a CD")
        check("a payment out of a CD is refused, saying why",
              s in (400, 409) and "certificate of deposit" in text, f"{s} {text[:200]}")
        s, _, text, _ = instr("transfer", 100, "USD", chk["account_ref"], cd["account_ref"], "into a CD")
        check("... and one into it once funded", s in (400, 409) and "only once" in text, f"{s} {text[:200]}")
        s, _, text, _ = broker("POST", f"/v1/bank-accounts/{cd['id']}/deposits",
                               {"amount_minor": 100, "memo": "more"}, user="alice")
        check("... and a cash deposit into it (409)", s == 409 and "only once" in text, f"{s} {text[:200]}")
        savings = next(p for p in products if p["name"] == "Basic Savings")
        s, _, text, _ = broker("PUT", f"/v1/bank-accounts/{cd['id']}/product",
                               {"version_id": savings["current"]["id"]}, user="alice")
        check("... and it isn't moved to other terms (409)", s == 409 and "keeps its terms" in text,
              f"{s} {text[:200]}")
        check("... and nothing moved", posted(cd["account_ref"]) == 100_000, str(posted(cd["account_ref"])))

        # What happens at maturity: the owner chooses.
        path = f"/v1/bank-accounts/{cd['id']}/certificate"
        s, _, text, _ = broker("PUT", path, {"at_maturity": "pay_out", "pay_out_to": R["Jane Doe"]}, user="bob")
        check("someone else can't choose for it (404)", s == 404, f"{s} {text[:200]}")
        s, _, text, _ = broker("PUT", path, {"at_maturity": "pay_out", "pay_out_to": cd2["account_ref"]})
        check("... nor may it pay out into another CD (400)", s == 400 and "isn't an open checking" in text,
              f"{s} {text[:200]}")
        s, _, text, _ = broker("PUT", path, {"at_maturity": "pay_out"})
        check("... paying out needs an account (400)", s == 400 and "pay_out_to" in text, f"{s} {text[:200]}")
        s, js, text, _ = req(b, "POST", f"/accounts/api/accounts/{cd['id']}/certificate",
                             body={"at_maturity": "pay_out", "pay_out_to": chk["account_ref"].lower()})
        check("through Account Management: pay out into the owner's checking at maturity",
              s == 200 and js["message"] == f"{cd['account_ref']} will pay out to {chk['account_ref']} when it matures."
              and cd_row(cd["account_ref"]).split()[3:5] == ["pay_out", chk["account_ref"]], f"{s} {text[:200]}")
        s, js, _, _ = req(b, "GET", "/accounts/api/accounts")
        row = next((r for r in (js or {}).get("rows", []) if r["account_ref"] == cd["account_ref"]), {})
        check("... and its row says so: its term and what happens then; no moving it",
              row.get("kind", "").endswith("Certificate of deposit") and (row.get("cd") or {}).get("matures") == str(maturity)
              and row["cd"]["at_maturity_label"] == f"Pays out to {chk['account_ref']}" and row["cd"]["can_change"]
              and not row.get("can_move"), str(row)[:400])
        s, q, text, _ = broker("GET", path)
        check("what closing it now would pay: everything, no interest earned yet so no penalty",
              s == 200 and q["balance_minor"] == 100_000 and q["penalty_minor"] == 0
              and q["payout_minor"] == 100_000, f"{s} {text[:300]}")

        # A month and a day on: told, then matured.
        later = maturity + datetime.timedelta(days=1)
        check(f"the Broker moves on to {later}, closing the days", move_to(later))
        c1 = psql(f"SELECT status FROM bank_accounts WHERE id = {cd['id']}")
        interest = int(psql("SELECT coalesce(sum(l.amount_minor), 0) FROM ledger_lines l "
                            "JOIN ledger_entries e ON e.id = l.entry_id "
                            f"WHERE l.account = '{cd['account_ref']}' AND e.kind = 'interest'"))
        paid = psql("SELECT l.amount_minor FROM ledger_lines l JOIN ledger_entries e ON e.id = l.entry_id "
                    f"WHERE l.account = '{chk['account_ref']}' AND e.memo = 'Certificate {cd['account_ref']} matured'")
        check("the paying-out CD matured: closed, empty, its interest in it first, all of it paid out",
              c1 == "closed" and posted(cd["account_ref"]) == 0 and interest > 0
              and paid == str(100_000 + interest), f"{c1} {posted(cd['account_ref'])} {interest} {paid}")
        check("... its interest at the rate it was opened on (3.65%: about 3.00 a month on 1,000.00)",
              250 <= interest <= 350, str(interest))
        check("... its owner told 30 days ahead (once), then that it was paid",
              told(cd["account_ref"], "maturing") == f"{cd['account_ref']} matures on {maturity}: its balance will be "
              f"paid into {chk['account_ref']}, and it will close. You can change that on its page before then."
              and told(cd["account_ref"], "matured").startswith(f"{cd['account_ref']} matured on {maturity}: "
                                                                f"{(100_000 + interest) // 100:,}."),
              told(cd["account_ref"], "matured"))
        renewed = cd_row(cd2["account_ref"]).split()
        grace = maturity + datetime.timedelta(days=10)
        principal2 = int(renewed[2]) if len(renewed) > 2 else 0
        check("the other renewed: a new month's term from its maturity, on what it held, with 10 days' grace",
              renewed[:2] + renewed[3:] == [str(maturity), str(add_months(maturity, 1)), "renew", "-", str(grace), "1"]
              and principal2 > 200_000
              and psql(f"SELECT status FROM bank_accounts WHERE id = {cd2['id']}") == "active",
              f"{renewed} {principal2}")
        # What the first term earned: each month's interest to the cent, as it's posted.
        first_term = int(psql("SELECT coalesce(sum(m), 0) FROM (SELECT round(sum(accrued))::bigint AS m "
                              f"FROM deposit_accruals WHERE account_ref = '{cd2['account_ref']}' "
                              f"AND day < '{maturity}' GROUP BY date_trunc('month', day)) x"))
        check("... the new term begins with all the first one earned, posted yet or not",
              first_term > 0 and principal2 == 200_000 + first_term, f"{principal2} {first_term}")
        check("... and its owner was told so",
              f"renewed for another 1 month at 3.65% APY, until {add_months(maturity, 1)}" in told(cd2["account_ref"], "matured"),
              told(cd2["account_ref"], "matured"))
        s, q, text, _ = broker("GET", f"/v1/bank-accounts/{cd2['id']}/certificate")
        check("... and closing it in the grace period costs nothing",
              s == 200 and q["penalty_minor"] == 0 and "renewed" in (q["penalty_free"] or ""), f"{s} {text[:300]}")
        dormant_cds = psql("SELECT count(*) FROM bank_accounts a JOIN certificates c USING (account_ref) "
                           "WHERE a.status = 'dormant'")
        check("... and no CD goes dormant, however long it's left", dormant_cds == "0", dormant_cds)

        # Past the grace period: closing early costs its penalty, never more than it earned.
        past = maturity + datetime.timedelta(days=13)
        check(f"the Broker moves on to {past}", move_to(past))
        s, q, text, _ = broker("GET", f"/v1/bank-accounts/{cd2['id']}/certificate")
        check("closing early now: a penalty (30 days' interest) capped at what it earned this term",
              s == 200 and q["penalty_free"] is None and 0 < q["penalty_minor"] == q["earned_minor"]
              and q["payout_minor"] == principal2, f"{s} {text[:300]} principal {principal2}")
        check("... which is 13 days' interest (about 0.20 a day), none of the first term's",
              240 <= q["earned_minor"] <= 280, str(q))
        s, _, text, _ = broker("POST", f"/v1/bank-accounts/{cd2['id']}/certificate/close",
                               {"pay_to": chk["account_ref"]}, user="bob")
        check("someone else can't close it (404)", s == 404, f"{s} {text[:200]}")
        before = posted(chk["account_ref"])
        fees = int(psql("SELECT ledger_posted('GL:fee-income')"))
        s, js, text, _ = req(b, "GET", f"/accounts/api/accounts/{cd2['id']}/certificate")
        check("Account Management shows what closing pays",
              s == 200 and js["payout"] == f"{principal2 // 100:,}.{principal2 % 100:02d}", f"{s} {text[:200]}")
        s, js, text, _ = req(b, "POST", f"/accounts/api/accounts/{cd2['id']}/certificate/close",
                             body={"pay_to": chk["account_ref"]})
        check("... and closes it early, into the owner's checking",
              s == 200 and js["message"] == f"{cd2['account_ref']} is closed: its money went to {chk['account_ref']}.",
              f"{s} {text[:200]}")
        check("... which gets back exactly what the term began with",
              posted(chk["account_ref"]) == before + principal2 and posted(cd2["account_ref"]) == 0
              and psql(f"SELECT status FROM bank_accounts WHERE id = {cd2['id']}") == "closed",
              f"{before} -> {posted(chk['account_ref'])}, principal {principal2}")
        check("... the penalty to the Bank's fee income",
              int(psql("SELECT ledger_posted('GL:fee-income')")) == fees + q["penalty_minor"], str(q))
        check("... and its owner told",
              told(cd2["account_ref"], "matured").endswith(
                  f"was closed early: {principal2 // 100:,}.{principal2 % 100:02d} USD was paid into "
                  f"{chk['account_ref']}, after an early-close penalty of "
                  f"{q['penalty_minor'] // 100}.{q['penalty_minor'] % 100:02d} USD."),
              told(cd2["account_ref"], "matured"))
        s, _, text, _ = broker("POST", f"/v1/bank-accounts/{cd2['id']}/certificate/close",
                               {"pay_to": chk["account_ref"]})
        check("... and once closed, not again (409)", s == 409, f"{s} {text[:200]}")
        s, _, text, _ = broker("GET", f"/v1/bank-accounts/{chk['id']}/certificate")
        check("a checking account has no certificate to ask about (400)", s == 400, f"{s} {text[:200]}")
        gl = psql("SELECT count(*) FROM (SELECT currency FROM ledger_lines GROUP BY currency "
                  "HAVING sum(amount_minor) <> 0) x")
        check("the books still balance, every currency", gl == "0", gl)
    finally:
        H.FUND_NEW_DEPOSITS = True
        # Deposits idle for a year (their real today) went dormant as the days closed:
        # woken while it's still later, so the areas after this one find them as they were.
        for _ in range(20):
            s, js, _, _ = broker("GET", "/v1/bank-accounts?status=dormant&limit=200", user="alice")
            if s != 200 or not js:
                break
            for a in js:
                broker("POST", f"/v1/bank-accounts/{a['id']}/reactivate", {}, user="alice")
        relaunch("broker", PAYSYS_TODAY=None)
        check("the Broker restarts on today again", wait_up(P["broker"]))
