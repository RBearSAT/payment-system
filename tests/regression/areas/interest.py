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
    check("... and the two month ends say what they paid and charged",
          s == 200 and set(ends) >= {str(month1_end), str(month2_end)}
          and all(m["interest_paid_minor"] > 0 and m["interest_paid_to"] > 0 for m in ends.values())
          and ends[str(month2_end)]["fees_charged"] >= 1 and ends[str(month2_end)]["fees_waived"] >= 1,
          str(ends)[:400])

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

    # Back to the real today: the days already closed stay closed.
    relaunch("broker", PAYSYS_TODAY=None)
    check("the Broker restarts on today again", wait_up(P["broker"]))
    s, js, _, _ = broker("GET", DAYS + "?limit=1", user="alice")
    check("... and closes nothing more: the later days are closed already",
          s == 200 and js and js[0]["day"] == str(month2_end), f"{s} {str(js)[:200]}")
