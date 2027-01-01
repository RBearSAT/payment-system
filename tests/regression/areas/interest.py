"""Regression area "interest": closing days, deposit interest and monthly fees."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401

import decimal
from decimal import Decimal

DAYS = "/v1/deposit-days"


def month_after(d):
    """The first day of the month after d's."""
    return (d.replace(day=28) + datetime.timedelta(days=4)).replace(day=1)


def daily(balance_minor, apy_bps):
    """One day's interest, in cents to 8 places, as the Broker works it out: balance x r / 365,
    r = 12 x ((1 + APY)^(1/12) - 1), with Postgres's 1.0 / 12."""
    if balance_minor <= 0 or apy_bps <= 0:
        return Decimal(0)
    with decimal.localcontext() as c:
        c.prec = 50
        r = 12 * ((1 + Decimal(apy_bps) / Decimal(10000)) ** Decimal("0.08333333333333333333") - 1)
        return (Decimal(balance_minor) * r / 365).quantize(Decimal("0.00000001"), decimal.ROUND_HALF_UP)


def cents(x):
    return int(x.quantize(Decimal(1), decimal.ROUND_HALF_UP))


def wait_closed_through(day, seconds=90):
    """The newest closed day, once it's `day` (or whatever it is after `seconds`)."""
    deadline = time.monotonic() + seconds
    while True:
        s, js, _, _ = broker("GET", DAYS + "?limit=1", user="alice")
        newest = js[0]["day"] if s == 200 and js else None
        if newest == str(day) or time.monotonic() > deadline:
            return newest
        time.sleep(0.5)


def interest_tests(R):
    start("Closing days: interest and monthly fees")
    today = eastern_today()
    yesterday = today - datetime.timedelta(days=1)
    newest = wait_closed_through(yesterday, 30)
    s, js, _, _ = broker("GET", DAYS, user="alice")
    check("the Broker closed yesterday by itself as it started (and nothing before: no history made up)",
          s == 200 and newest == str(yesterday) and js[0]["closed_by"] == "broker"
          and psql(f"SELECT count(*) FROM deposit_days WHERE day < '{yesterday}'") == "0",
          f"{s} {str(js)[:300]}")
    s, js, _, _ = broker("GET", DAYS, user="bob")
    check(f"GET {DAYS} is for admins (403 for bob)", s == 403, str(s))
    s, js, _, _ = broker("POST", DAYS + "/close", {}, user="alice")
    check("asking to close the days waiting now: none are (today isn't over)", s == 200 and js == {"closed": []},
          f"{s} {js}")
    s, _, _, _ = broker("POST", DAYS + "/close", {}, user="bob")
    check("... and only an admin may ask (403)", s == 403, str(s))
    s, js, _, _ = broker("GET", DAYS + "?limit=0", user="alice")
    check("... a limit out of range: 400", s == 400, str(s))
    check("closing a day is in the audit log",
          psql(f"SELECT count(*) FROM audit_log WHERE action = 'deposit.day_closed' AND target = 'day {yesterday}'")
          == "1")

    # A product that pays 5.00% APY and charges 5.00 a month unless the balance stays at
    # 1,000.00, and two deposits on it: one below the waiver, one above.
    nonce = secrets.token_hex(3)
    terms = {"apy_bps": 500, "monthly_fee_minor": 500, "fee_waiver_balance_minor": 100_000,
             "min_opening_minor": 0, "overdraft_limit_minor": 0, "monthly_withdrawal_limit": None}
    s, prod, text, _ = broker("POST", "/v1/deposit-products",
                              {"name": f"Interest Checking {nonce}", "kind": "checking", "terms": terms},
                              user="alice")
    check("a product paying 5.00% APY with a 5.00 fee, waived at 1,000.00", s == 201, f"{s} {text[:200]}")
    if s != 201:
        return
    H.FUND_NEW_DEPOSITS = False
    try:
        accts = {}
        for name, minor in (("Ivy Low", 50_000), ("Ian High", 200_000)):
            s, js, text, _ = open_bank(name, {"kind": "deposit", "product_id": prod["id"],
                                              "opening_deposit": {"source": "cash", "amount_minor": minor}})
            accts[name] = (js or {}).get("id"), (js or {}).get("account_ref")
            check(f"{name} opens on it with {minor // 100}.00 cash", s == 201, f"{s} {text[:200]}")
    finally:
        H.FUND_NEW_DEPOSITS = True
    (low_id, low), (high_id, high) = accts["Ivy Low"], accts["Ian High"]
    if not (low and high):
        return
    s, js, _, _ = broker("GET", f"/v1/bank-accounts/{low_id}/interest", user="regress-bot")
    check("its owner sees no interest earned yet (no day closed since it opened)",
          s == 200 and js == {"accrued_minor": 0, "since": None, "through": None}, f"{s} {js}")
    s, _, _, _ = broker("GET", f"/v1/bank-accounts/{low_id}/interest", user="bob")
    check("... someone else gets 404", s == 404, str(s))

    # The pages, through the Accounts app's API (the React frontend's Days page and statement).
    b = P["bank"]
    bob_h = {"cookie": f"__Host-session={session_for('bob', H.USER_PW.get('bob') or H.BOB_PW)}"}
    days_link = {"label": "Days", "href": "/accounts/days"}
    s, js, _, _ = req(b, "GET", "/accounts/api/app")
    check("Account Management's menu has Days for an admin", s == 200 and days_link in js["nav"], f"{s} {js}")
    s, js, _, _ = req(b, "GET", "/accounts/api/app", headers=bob_h)
    check("... and not for bob", s == 200 and days_link not in js["nav"], f"{s} {js}")
    s, js, _, _ = req(b, "GET", "/accounts/api/days")
    check("GET /accounts/api/days: the closed days, yesterday's closed by the Bank",
          s == 200 and js["rows"] and js["rows"][0]["day"] == str(yesterday)
          and js["rows"][0]["closed_by"] == "the Bank" and js["limit"] == 62, f"{s} {str(js)[:300]}")
    s, js, _, _ = req(b, "GET", "/accounts/api/days", headers=bob_h)
    check("... bob is refused: only admins", s in (400, 403) and "admins" in js["message"], f"{s} {js}")
    s, js, _, _ = req(b, "POST", "/accounts/api/days/close", body={})
    check("POST /accounts/api/days/close: none waiting, and it says so",
          s == 200 and js["message"].startswith("No days were waiting"), f"{s} {js}")
    s, js, _, _ = req(b, "POST", "/accounts/api/days/close", body={}, headers=bob_h)
    check("... and bob may not", s in (400, 403) and js["message"] == "Only admins may close days", f"{s} {js}")
    s, js, _, _ = req(b, "GET", f"/accounts/api/accounts/{low_id}")
    check("the statement shows no interest line before a day has closed",
          s == 200 and js["account"]["interest"] == "", f"{s} {str(js)[:300]}")

    # A few days into next month: interest earned since the month end, not yet paid.
    month2_start = month_after(today)
    mid = month2_start + datetime.timedelta(days=3)
    relaunch("broker", PAYSYS_TODAY=str(mid))
    check("the Broker restarts a few days into next month", wait_up(P["broker"]))
    last = mid - datetime.timedelta(days=1)
    newest = wait_closed_through(last)
    check(f"... and closes the days through {last}", newest == str(last), str(newest))
    earned = cents(Decimal(psql(f"SELECT coalesce(sum(accrued), 0) FROM deposit_accruals "
                                f"WHERE account_ref = '{low}' AND day >= '{month2_start}'")))
    want = (f"{earned // 100}.{earned % 100:02d} earned {month2_start} through {last}, "
            "paid at the end of the month")
    s, js, _, _ = req(b, "GET", f"/accounts/api/accounts/{low_id}")
    check("the statement: interest earned since the month end, not yet paid",
          s == 200 and earned > 0 and js["account"]["interest"] == want,
          f"{s} {(js or {}).get('account', {}).get('interest')!r} vs {want!r}")
    s, js, _, _ = req(b, "GET", "/accounts/api/days?limit=40")
    ends = [d for d in (js or {}).get("rows", []) if d["month_end"]]
    check("the Days page: the month end, with what it paid and charged",
          s == 200 and ends and ends[0]["day"] == str(month2_start - datetime.timedelta(days=1))
          and ends[0]["month_end"]["month"] == (month2_start - datetime.timedelta(days=1)).strftime("%B %Y"),
          str(ends)[:300])

    # Move the Bank's today on to the first of the month after next: the Broker closes
    # every day from today to then by itself, two month ends among them.
    month1_end = month_after(today) - datetime.timedelta(days=1)
    month2_end = month_after(month_after(today)) - datetime.timedelta(days=1)
    later = month2_end + datetime.timedelta(days=1)
    relaunch("broker", PAYSYS_TODAY=str(later))
    check("the Broker restarts on a later today", wait_up(P["broker"]))
    newest = wait_closed_through(month2_end)
    check(f"... and closes every day missed, through {month2_end}", newest == str(month2_end), str(newest))
    days = psql(f"SELECT count(*) FROM deposit_days WHERE day BETWEEN '{today}' AND '{month2_end}'")
    check("... each of them once", days == str((month2_end - today).days + 1), days)
    s, js, _, _ = broker("GET", DAYS + "?limit=366", user="alice")
    ends = {d["day"]: d["month_end"] for d in (js or []) if d["month_end"]}
    # A month end closed before these deposits existed (yesterday, when today is the
    # 1st) has nothing paid. Judge the two months this test closed.
    paid = (str(month1_end), str(month2_end))
    check("... and the two month ends say what they paid and charged",
          s == 200 and all(day in ends for day in paid)
          and all(ends[day]["interest_paid_minor"] > 0 and ends[day]["interest_paid_to"] > 0
                  for day in paid)
          and ends[str(month2_end)]["fees_charged"] >= 1 and ends[str(month2_end)]["fees_waived"] >= 1,
          str(ends)[:400])

    told = psql("SELECT string_agg(message, ' | ' ORDER BY id) FROM notices "
                f"WHERE kind = 'statement' AND account_ref = '{low}' AND owner = 'regress-bot'")
    want = [f"Your statement for {low} for {d.strftime('%B %Y')} is ready." for d in (month1_end, month2_end)]
    check("... and each month end tells the owner its statement is ready, once a month",
          told == " | ".join(want), str(told))

    # What the Broker kept for each day, against the formula.
    rows = psql(f"SELECT day || '|' || balance_minor || '|' || apy_bps || '|' || accrued FROM deposit_accruals "
                f"WHERE account_ref = '{low}' ORDER BY day").splitlines()
    kept = [r.split("|") for r in rows]
    check("each day keeps the low deposit's balance and the day's interest to 1/10^8 of a cent",
          len(kept) == (month2_end - today).days + 1
          and all(Decimal(a) == daily(int(b), int(apy)) for _, b, apy, a in kept),
          str([(d, b, a, str(daily(int(b), 500))) for d, b, _, a in kept
               if Decimal(a) != daily(int(b), 500)][:3]))
    m1 = [r for r in kept if r[0] <= str(month1_end)]
    m2 = [r for r in kept if r[0] > str(month1_end)]
    i1 = cents(sum(Decimal(r[3]) for r in m1))
    check("... at 50,000 cents until the first month's interest is paid",
          all(int(r[1]) == 50_000 for r in m1) and all(int(r[1]) == 50_000 + i1 for r in m2),
          str(sorted({r[1] for r in kept})))
    i2 = cents(sum(Decimal(r[3]) for r in m2))
    expect_i1 = cents(sum(daily(50_000, 500) for _ in m1))
    check(f"the first month pays the days' interest, rounded to the cent ({i1} cents)",
          i1 == expect_i1 and i1 > 0, f"{i1} vs {expect_i1}")

    def statement(aid):
        return broker("GET", f"/v1/bank-accounts/{aid}/ledger?limit=200", user="regress-bot")[1] or []

    lines = statement(low_id)
    month1, month2 = month1_end.strftime("%B %Y"), month2_end.strftime("%B %Y")
    got = [(l["kind"], l["memo"], l["amount_minor"]) for l in reversed(lines)]
    check("the low deposit's statement: its cash, two months' interest, and the second month's fee",
          got == [("cash_deposit", "opening deposit", 50_000), ("interest", f"Interest for {month1}", i1),
                  ("interest", f"Interest for {month2}", i2), ("fee", f"Monthly fee for {month2}", -500)],
          str(got))
    check("... no fee for the month it opened in", not any(k == "fee" and month1 in m for k, m, _ in got))
    check("... each dated at the very end of its month (US Eastern)",
          all(psql(f"SELECT (at AT TIME ZONE 'America/New_York')::date FROM ledger_entries WHERE id = {l['entry_id']}")
              == (str(month1_end) if month1 in l["memo"] else str(month2_end))
              for l in lines if l["kind"] in ("interest", "fee")))
    hi = [(l["kind"], l["memo"]) for l in statement(high_id)]
    check("the high deposit kept 1,000.00 or more all month: interest, but its fee waived",
          ("interest", f"Interest for {month2}") in hi and not any(k == "fee" for k, _ in hi), str(hi))
    s, js, _, _ = broker("GET", f"/v1/bank-accounts/{low_id}/interest", user="regress-bot")
    check("... and nothing is waiting to be paid once a month end has paid it",
          s == 200 and js["accrued_minor"] == 0 and js["since"] is None, f"{s} {js}")
    gl = psql("SELECT ledger_posted('GL:interest-expense') || ' ' || ledger_posted('GL:fee-income')").split()
    check("the Bank's books: interest paid from GL:interest-expense, fees into GL:fee-income",
          int(gl[0]) <= -(i1 + i2) and int(gl[1]) >= 500, str(gl))
    s, js, _, _ = broker("POST", DAYS + "/close", {}, user="alice")
    check("asking again: nothing waiting", s == 200 and js["closed"] == [], f"{s} {js}")

    monthly_statement_tests(low_id, low, today, month1_end, month2_end, later, i1, i2, len(m1))
    ledger_view_tests(low, month1_end, month2_end, i1)

    # Back to the real today: the days already closed stay closed.
    relaunch("broker", PAYSYS_TODAY=None)
    check("the Broker restarts on today again", wait_up(P["broker"]))
    s, js, _, _ = broker("GET", DAYS + "?limit=1", user="alice")
    check("... and closes nothing more: the later days are closed already",
          s == 200 and js and js[0]["day"] == str(month2_end), f"{s} {str(js)[:200]}")
    s, _, _, _ = broker("GET", f"/v1/bank-accounts/{low_id}/statements/{month2_end:%Y-%m}")
    check("... where next month's statement hasn't begun: 404", s == 404, str(s))


def monthly_statement_tests(aid, ref, opened, month1_end, month2_end, later, i1, i2, days1):
    """The low deposit's monthly statements, with the Broker's today at `later` (the first
    of the month after its two closed month ends): from the Broker, then as the Accounts
    app's page API and PDF give them."""
    start("Monthly statements: closed months and month to date, as a page and a PDF")
    k1, k2, k3 = f"{month1_end:%Y-%m}", f"{month2_end:%Y-%m}", f"{later:%Y-%m}"
    path = f"/v1/bank-accounts/{aid}/statements"
    s, js, _, _ = broker("GET", path)
    got = [(m["month"], m["is_final"]) for m in (js or {}).get("months", [])]
    check("its owner lists its months, newest first: from the month it opened to today's, only today's not final",
          s == 200 and got == [(k3, False), (k2, True), (k1, True)], f"{s} {got}")
    s, _, _, _ = broker("GET", path, user="bob")
    check("... someone else gets 404", s == 404, str(s))
    s, _, _, _ = broker("GET", path, user="alice")
    check("... an admin may", s == 200, str(s))

    s, m1, text, _ = broker("GET", f"{path}/{k1}")
    p = (m1 or {}).get("period", {})
    lines = [(l["kind"], l["amount_minor"], l["balance_after_minor"]) for l in (m1 or {}).get("lines", [])]
    check("the month it opened: its cash and the month's interest, the totals adding up",
          s == 200 and p.get("first_day") == f"{k1}-01" and p.get("last_day") == str(month1_end) and p.get("is_final")
          and m1["opening_balance_minor"] == 0 and m1["credits_minor"] == 50_000 + i1 and m1["debits_minor"] == 0
          and m1["interest_paid_minor"] == i1 and m1["fees_minor"] == 0 and m1["closing_balance_minor"] == 50_000 + i1
          and lines == [("cash_deposit", 50_000, 50_000), ("interest", i1, 50_000 + i1)] and not m1["truncated"],
          f"{s} {text[:400]}")
    d = (m1 or {}).get("daily") or {}
    check("... and its days: each from the day it opened, at 50,000 cents",
          d.get("days") == days1 and d.get("lowest_minor") == 50_000 and d.get("average_minor") == 50_000
          and d.get("interest_earned_minor") == i1, str(d))
    s, m2, text, _ = broker("GET", f"{path}/{k2}")
    close2 = 50_000 + i1 + i2 - 500
    lines = [(l["kind"], l["amount_minor"], l["balance_after_minor"]) for l in (m2 or {}).get("lines", [])]
    check("the next month opens where it closed, with its interest and fee",
          s == 200 and m2["opening_balance_minor"] == 50_000 + i1 and m2["credits_minor"] == i2
          and m2["debits_minor"] == 500 and m2["fees_minor"] == 500 and m2["closing_balance_minor"] == close2
          and lines == [("interest", i2, 50_000 + i1 + i2), ("fee", -500, close2)], f"{s} {text[:400]}")
    s, m3, text, _ = broker("GET", f"{path}/{k3}")
    check("today's month: begun, nothing posted, not final",
          s == 200 and m3["period"]["is_final"] is False and m3["opening_balance_minor"] == close2
          and m3["closing_balance_minor"] == close2 and m3["lines"] == [], f"{s} {text[:300]}")
    before = (opened.replace(day=1) - datetime.timedelta(days=1)).strftime("%Y-%m")
    for month, want, why in ((before, 404, "before it opened"), ("2026-13", 400, "not a month"),
                             ("2026-1", 400, "not written YYYY-MM")):
        s, _, _, _ = broker("GET", f"{path}/{month}")
        check(f"... {month!r} ({why}): {want}", s == want, str(s))
    s, _, _, _ = broker("GET", f"{path}/{k1}", user="bob")
    check("... and someone else's statement: 404", s == 404, str(s))

    # Through the Bank: the page's API and the PDF (alice, an admin, signed in).
    b = P["bank"]
    api = f"/accounts/api/accounts/{aid}/statements"
    s, js, _, _ = req(b, "GET", api)
    check("GET /accounts/api/accounts/:id/statements: the months, labelled",
          s == 200 and js["account_ref"] == ref
          and [(m["month"], m["label"], m["is_final"]) for m in js["months"]]
          == [(k3, f"{later:%B %Y}", False), (k2, f"{month2_end:%B %Y}", True), (k1, f"{month1_end:%B %Y}", True)],
          f"{s} {str(js)[:300]}")
    s, v, text, _ = req(b, "GET", f"{api}/{k2}")
    money = lambda m: f"{m // 100:,}.{m % 100:02d}"  # noqa: E731
    check("... one month, on Mock National Bank's letterhead, its totals in words",
          s == 200 and v["bank"] == "Mock National Bank" and v["status"] == "Final statement"
          and v["label"] == f"{month2_end:%B %Y}" and v["pdf_name"] == f"MNB-{ref}-{k2}.pdf"
          and [(r["label"], r["amount"]) for r in v["summary"]]
          == [("Opening balance", money(50_000 + i1)), ("Money in", money(i2)), ("Money out", "-5.00"),
              ("Closing balance", money(close2))]
          and "Monthly fee: 5.00 charged." in v["notes"], f"{s} {text[:500]}")
    s, v, text, _ = req(b, "GET", f"{api}/{k1}")
    check("... the month it opened: no fee, and the interest paid on its last day",
          s == 200 and "Monthly fee: none in the month the account opened." in v["notes"]
          and any(n.startswith(f"Interest: {money(i1)} earned over {days1} day") for n in v["notes"]),
          f"{s} {text[:500]}")
    s, v, _, _ = req(b, "GET", f"{api}/{k3}")
    check("... today's month says it isn't final", s == 200 and v["status"].endswith("not final"), f"{s} {v}")
    s, js, _, _ = req(b, "GET", f"{api}/2026-13")
    check("... a month that isn't one: 400, saying how to write it",
          s == 400 and "YYYY-MM" in js["message"], f"{s} {js}")
    s, _, text, _ = req(b, "GET", f"{api}/{k2}/pdf")
    hd = dict(H.LAST_HEADERS)
    check("the PDF: a download named for the account and month",
          s == 200 and text.startswith("%PDF-") and hd.get("content-type") == "application/pdf"
          and hd.get("content-disposition") == f'attachment; filename="MNB-{ref}-{k2}.pdf"',
          f"{s} {hd} {text[:40]!r}")
    bob_h = {"cookie": f"__Host-session={session_for('bob', H.USER_PW.get('bob') or H.BOB_PW)}"}
    s, _, _, _ = req(b, "GET", f"{api}/{k2}/pdf", headers=bob_h)
    check("... not for bob: 404", s == 404, str(s))
    s, _, _, _ = req(b, "GET", f"{api}/{k2}", headers=bob_h)
    check("... nor the page's", s == 404, str(s))
    s, _, text, _ = req(b, "GET", "/static/mnb-logo.svg", anon=True)
    check("the Bank serves the logo (on every page and the favicon)",
          s == 200 and text.lstrip().startswith("<svg") and H.LAST_HEADERS.get("content-type") == "image/svg+xml",
          f"{s} {H.LAST_HEADERS.get('content-type')}")
    s, _, text, _ = req(b, "GET", "/static/mnb-logo-print.svg", anon=True)
    check("... and its print version", s == 200 and text.lstrip().startswith("<svg"), str(s))


def ledger_view_tests(low, month1_end, month2_end, i1):
    """The Bank's books (admins), with the Broker's today after the two month ends: the
    trial balance now and at the first month end, a GL account's lines a page at a time,
    and the customers behind a rolled-up row; then the Money app's Ledger page API."""
    start("The ledger for admins: trial balance, GL lines, customers")
    tb = "/v1/ledger/trial-balance"
    s, js, text, _ = broker("GET", tb, user="alice")
    blocks = {b["currency"]: b for b in (js or {}).get("currencies", [])}
    check("the trial balance now: a block per currency, USD first, each summing to zero",
          s == 200 and js["currencies"][0]["currency"] == "USD"
          and all(b["total_minor"] == 0 and sum(r["balance_minor"] for r in b["rows"]) == 0 for b in blocks.values()),
          f"{s} {text[:400]}")
    usd = {r["account"]: r for r in blocks.get("USD", {}).get("rows", [])}
    posted = lambda a: int(psql(f"SELECT ledger_posted('{a}')"))  # noqa: E731
    want_dep = psql("SELECT coalesce(sum(l.amount_minor), 0) FROM ledger_lines l JOIN bank_accounts b "
                    "ON b.account_ref = l.account WHERE b.kind = 'deposit' AND l.currency = 'USD'")
    usd_posted = dict(l.split("|") for l in psql(
        "SELECT account || '|' || sum(amount_minor) FROM ledger_lines WHERE account LIKE 'GL:%' "
        "AND currency = 'USD' GROUP BY account").splitlines())
    check("... each GL account's balance is what's posted to it in dollars, and customers' deposits are one row",
          {a: str(r["balance_minor"]) for a, r in usd.items() if a.startswith("GL:")} == usd_posted
          and "deposits" in usd and str(usd["deposits"]["balance_minor"]) == want_dep
          and usd["GL:interest-expense"]["balance_minor"] < 0 and usd["GL:fee-income"]["balance_minor"] > 0
          and not any(a.startswith("ACC-") for a in usd), str(usd)[:400])
    names = list(usd)
    tail = [a for a in names if not a.startswith("GL:")]
    check("... GL accounts by name, then the customers' rows",
          names[:len(names) - len(tail)] == sorted(a for a in names if a.startswith("GL:"))
          and tail in (["deposits"], ["deposits", "cards"]), str(names))
    s, js, text, _ = broker("GET", f"{tb}?as_of={month1_end}", user="alice")
    usd1 = {r["account"]: r for b in (js or {}).get("currencies", []) if b["currency"] == "USD" for r in b["rows"]}
    want = psql("SELECT coalesce(sum(l.amount_minor), 0) FROM ledger_lines l JOIN ledger_entries e ON e.id = l.entry_id "
                "WHERE l.account = 'GL:interest-expense' AND e.at < "
                f"(('{month1_end}'::date + 1)::timestamp AT TIME ZONE 'America/New_York')")
    check("as of the first month end: closed, balanced, and interest expense as it stood then",
          s == 200 and js["as_of"] == str(month1_end) and js["day_closed"] is True
          and all(b["total_minor"] == 0 for b in js["currencies"])
          and str(usd1.get("GL:interest-expense", {}).get("balance_minor", 0)) == want
          and usd1.get("GL:fee-income", {}).get("balance_minor", 0) < usd["GL:fee-income"]["balance_minor"],
          f"{s} {text[:300]} want {want}")
    for q, why in ((f"as_of={broker_today()}", "today isn't over"), ("as_of=2026-02-30", "not a day")):
        s, _, _, _ = broker("GET", f"{tb}?{q}", user="alice")
        check(f"... {q} ({why}): 400", s == 400, str(s))
    s, _, _, _ = broker("GET", tb)
    check("... and only admins see the books: 403 for regress-bot", s == 403, str(s))

    lines = "/v1/ledger/lines"
    s, js, text, _ = broker("GET", f"{lines}?account=GL:fee-income&limit=200", user="alice")
    fee = [l for l in (js or {}).get("lines", []) if low in l["others"]]
    check("GL:fee-income's lines: the low deposit's fee, against it, newest first",
          s == 200 and len(fee) == 1 and fee[0]["amount_minor"] == 500 and fee[0]["kind"] == "fee"
          and fee[0]["others"] == [low]
          and [l["at"] for l in js["lines"]] == sorted((l["at"] for l in js["lines"]), reverse=True)
          and js["balances"] == [{"currency": "USD", "balance_minor": posted("GL:fee-income")}],
          f"{s} {text[:400]}")
    s, p1, _, _ = broker("GET", f"{lines}?account=GL:interest-expense&limit=1", user="alice")
    s2, p2, _, _ = broker("GET", f"{lines}?account=GL:interest-expense&limit=1&before={(p1 or {}).get('next_before')}",
                          user="alice")
    check("... a page at a time: the next page starts after the last line",
          s == 200 and s2 == 200 and len(p1["lines"]) == 1 and p1["next_before"] == p1["lines"][0]["line_id"]
          and len(p2["lines"]) == 1 and p2["lines"][0]["line_id"] != p1["lines"][0]["line_id"]
          and p2["lines"][0]["at"] <= p1["lines"][0]["at"], f"{p1} {p2}")
    first = month1_end.replace(day=1)
    s, js, _, _ = broker("GET", f"{lines}?account=GL:interest-expense&from={first}&to={month1_end}&limit=200",
                         user="alice")
    check("... from and to: only the first month's interest",
          s == 200 and js["lines"] and all(l["memo"] == f"Interest for {month1_end:%B %Y}" for l in js["lines"])
          and any(low in l["others"] and l["amount_minor"] == -i1 for l in js["lines"]), f"{s} {str(js)[:300]}")
    for q, want, why in (("account=ACC-00000001", 400, "a customer's account"),
                         ("account=GL:cash'--", 400, "not a GL name"),
                         ("account=GL:cash&limit=201", 400, "too many"),
                         ("account=GL:cash&from=2026-12-02&to=2026-12-01", 400, "from after to"),
                         ("account=GL:no-such-account", 200, "a name nothing is posted to: no lines")):
        s, js, _, _ = broker("GET", f"{lines}?{q}", user="alice")
        check(f"... {why}: {want}", s == want and (want != 200 or js["lines"] == []), f"{s} {js}")

    s, js, text, _ = broker("GET", "/v1/ledger/customers?kind=deposits", user="alice")
    rows = {r["account_ref"]: r for r in (js or {}).get("rows", [])}
    check("the customer deposits behind the row: each with its balance, adding up to it",
          s == 200 and low in rows and rows[low]["balance_minor"] == posted(low)
          and sum(r["balance_minor"] for r in rows.values()) == usd["deposits"]["balance_minor"],
          f"{s} {text[:300]}")
    s, _, _, _ = broker("GET", "/v1/ledger/customers?kind=everyone", user="alice")
    check("... a kind it doesn't know: 400", s == 400, str(s))

    # Through the Bank: Money's Ledger page API (alice, an admin). The Money app's today is
    # the real one, so a far-off day is the one that isn't over.
    b = P["bank"]
    s, js, _, _ = req(b, "GET", "/money/api/app")
    check("Money's menu has Ledger", s == 200 and {"label": "Ledger", "href": "/money/ledger"} in js["nav"],
          f"{s} {js}")
    s, js, text, _ = req(b, "GET", "/money/api/ledger")
    usdv = next((x for x in (js or {}).get("blocks", []) if x["currency"] == "USD"), {})
    check("GET /money/api/ledger: debits and credits, balanced, customers' rows open their accounts",
          s == 200 and js["as_of_label"] == "Now" and usdv.get("balanced") is True
          and usdv["total_debit"] == usdv["total_credit"]
          and any(r["account"] == "deposits" and r["is_customers"] and r["label"] == "Customer deposits"
                  for r in usdv["rows"]), f"{s} {text[:400]}")
    s, js, _, _ = req(b, "GET", "/money/api/ledger?as_of=2999-01-01")
    check("... a day that isn't over: 400, saying to pick one that is", s == 400 and "over" in js["message"],
          f"{s} {js}")
    s, js, _, _ = req(b, "GET", "/money/api/ledger/lines?account=GL%3Afee-income")
    check("... a GL account's lines, labelled", s == 200 and js["label"] == "Fee income" and js["rows"]
          and js["balances"][0].endswith("USD credit"), f"{s} {str(js)[:300]}")
    s, js, _, _ = req(b, "GET", "/money/api/ledger/customers?kind=deposits")
    check("... the customer deposits", s == 200 and any(r["account_ref"] == low for r in js["rows"]), f"{s}")
    bob_h = {"cookie": f"__Host-session={session_for('bob', H.USER_PW.get('bob') or H.BOB_PW)}"}
    s, _, _, _ = req(b, "GET", "/money/api/ledger", headers=bob_h)
    check("... and not for bob (Money is for admins)", s in (400, 403, 404), str(s))


def broker_today():
    """The Broker's today while it runs with PAYSYS_TODAY: the day after the newest it closed."""
    s, js, _, _ = broker("GET", DAYS + "?limit=1", user="alice")
    return datetime.date.fromisoformat(js[0]["day"]) + datetime.timedelta(days=1)
