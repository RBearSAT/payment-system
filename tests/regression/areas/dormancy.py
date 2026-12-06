"""Regression area "dormancy": a deposit unused for 12 months goes dormant, pays nothing
out, still takes money in, and wakes when its owner reactivates it."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def a_year_on(d):
    """d, 12 months on (the 28th at most, so every month has it), plus two days."""
    return d.replace(year=d.year + 1, day=min(d.day, 28)) + datetime.timedelta(days=2)


def status_of(aid, user="alice"):
    s, js, _, _ = broker("GET", f"/v1/bank-accounts/{aid}", user=user)
    return (js or {}).get("status") if s == 200 else None


def wait_status(aid, want, seconds=180):
    deadline = time.monotonic() + seconds
    while status_of(aid) != want and time.monotonic() < deadline:
        time.sleep(1)
    return status_of(aid)


def dormancy_tests(R):
    start("Dormant deposits: unused for 12 months, then reactivated")
    today = eastern_today()
    opened = {}
    for name in ("Dora Dormant", "Dan Dormant", "Fay Frozen", "Pia Payee"):
        s, js, text, _ = open_bank(name, {"kind": "deposit", "account_type": "checking"})
        opened[name] = js or {}
        check(f"(a deposit for {name}, with money in it)", s == 201, f"{s} {text[:200]}")
    dora, dan, fay, pia = (opened[n] for n in ("Dora Dormant", "Dan Dormant", "Fay Frozen", "Pia Payee"))
    if not all(a.get("id") for a in (dora, dan, fay, pia)):
        return
    used = psql(f"SELECT deposit_last_used(account_ref, created_at, reactivated_on) FROM bank_accounts "
                f"WHERE id = {dora['id']}")
    check("a deposit opened today was last used today", used == str(today), used)

    # A year and two days on: every deposit unused since today is dormant.
    later = a_year_on(today)
    relaunch("broker", PAYSYS_TODAY=str(later))
    check(f"the Broker restarts a year on ({later})", wait_up(P["broker"]))
    got = wait_status(dora["id"], "dormant")
    check("... closes the days, then makes the unused deposits dormant", got == "dormant", str(got))
    row = psql(f"SELECT status || ' ' || dormant_since FROM bank_accounts WHERE id = {dora['id']}")
    check("... dormant since the Bank's today", row == f"dormant {later}", row)
    audit = psql("SELECT actor || ' ' || detail FROM audit_log WHERE action = 'account.dormant' "
                 f"AND target = 'account {dora['account_ref']}'")
    check("... in the audit log, by the Broker, saying when it was last used",
          audit == f"broker now dormant: last used {today}, more than 12 months ago", audit)
    told = psql("SELECT owner || ' ' || count(*) FROM notices WHERE kind = 'dormant' "
                f"AND account_ref = '{dora['account_ref']}' GROUP BY owner")
    check("... and its owner gets a notice saying so", told == "regress-bot 1", told)
    card = psql("SELECT count(*) FROM bank_accounts WHERE kind = 'credit_card' AND status = 'dormant'")
    check("... and no credit card goes dormant", card == "0", card)

    def pay(frm, to, ref, amount=100):
        return broker("POST", "/v1/transfers", {
            "amount_minor": amount, "currency": "USD", "debtor_account": frm["account_ref"],
            "creditor_account": to["account_ref"], "reference": ref})
    s, _, text, _ = pay(dora, pia, "out of a dormant deposit")
    check("a payment out of a dormant deposit is refused, saying why",
          s in (400, 409) and "dormant" in text and "reactivate" in text, f"{s} {text[:200]}")
    before = psql(f"SELECT ledger_posted('{dora['account_ref']}')")
    s, _, text, _ = broker("POST", f"/v1/bank-accounts/{dora['id']}/deposits",
                           {"amount_minor": 2_500, "memo": "found money"}, user="alice")
    after = psql(f"SELECT ledger_posted('{dora['account_ref']}')")
    check("... but money still comes in (a cash deposit), and it stays dormant",
          s in (200, 201) and int(after) == int(before) + 2_500 and status_of(dora["id"]) == "dormant",
          f"{s} {text[:200]} {before} -> {after}")

    path = f"/v1/bank-accounts/{dora['id']}/reactivate"
    s, _, _, _ = broker("POST", path, {}, user="bob")
    check("someone else can't reactivate it (404)", s == 404, str(s))
    s, _, text, _ = broker("PATCH", f"/v1/bank-accounts/{dora['id']}", {"status": "active"}, user="alice")
    check("... nor is it a plain status change, even for an admin (409)", s == 409, f"{s} {text[:200]}")
    s, js, text, _ = broker("POST", path, {})
    check("its owner reactivates it: active again",
          s == 200 and js["status"] == "active", f"{s} {text[:200]}")
    row = psql(f"SELECT status || ' ' || coalesce(dormant_since::text, '-') || ' ' || reactivated_on "
               f"FROM bank_accounts WHERE id = {dora['id']}")
    check("... the months start again from the day it was reactivated", row == f"active - {later}", row)
    audit = psql("SELECT actor FROM audit_log WHERE action = 'account.reactivated' "
                 f"AND target = 'account {dora['account_ref']}'")
    check("... in the audit log, by its owner", audit == "regress-bot", audit)
    told = psql("SELECT count(*) FROM notices WHERE kind = 'reactivated' "
                f"AND account_ref = '{dora['account_ref']}' AND owner = 'regress-bot'")
    check("... and a notice that it's active again", told == "1", told)
    s, _, text, _ = broker("POST", path, {})
    check("... and again: 409, it isn't dormant", s == 409 and "not dormant" in text, f"{s} {text[:200]}")
    pia_before = int(psql(f"SELECT ledger_posted('{pia['account_ref']}')"))
    s, js, text, _ = pay(dora, pia, "out once reactivated", 300)
    pia_after = int(psql(f"SELECT ledger_posted('{pia['account_ref']}')"))
    check("... and it pays out again: a book transfer into a dormant deposit, which takes it",
          s == 201 and js.get("rail") == "book" and pia_after == pia_before + 300, f"{s} {text[:200]}")
    check("... and stays dormant: money in doesn't wake it", status_of(pia["id"]) == "dormant",
          str(status_of(pia["id"])))

    # An admin may freeze or close a dormant deposit; it's then no longer dormant.
    s, js, text, _ = broker("PATCH", f"/v1/bank-accounts/{fay['id']}", {"status": "frozen"}, user="alice")
    row = psql(f"SELECT status || ' ' || coalesce(dormant_since::text, '-') FROM bank_accounts WHERE id = {fay['id']}")
    check("an admin freezes a dormant deposit: frozen, no longer dormant",
          s == 200 and row == "frozen -", f"{s} {text[:200]} {row}")

    # Through the Bank: Account Management's list and its reactivate action (alice, admin).
    b = P["bank"]
    s, js, _, _ = req(b, "GET", "/accounts/api/accounts?status=dormant")
    rows = {r["account_ref"]: r for r in (js or {}).get("rows", [])}
    check("Account Management lists the dormant deposits, each to reactivate",
          s == 200 and dan["account_ref"] in rows and rows[dan["account_ref"]]["can_reactivate"]
          and rows[dan["account_ref"]]["status"] == "dormant" and dora["account_ref"] not in rows,
          f"{s} {list(rows)[:5]}")
    s, js, text, _ = req(b, "POST", f"/accounts/api/accounts/{dan['id']}/reactivate", body={})
    check("... and reactivates one, saying so",
          s == 200 and js["message"].endswith("is active again: it can pay out as before."), f"{s} {text[:200]}")
    s, js, _, _ = req(b, "POST", f"/accounts/api/accounts/{dan['id']}/reactivate", body={})
    check("... a second time: 400, saying it isn't dormant", s == 400 and "not dormant" in js["message"], f"{s} {js}")
    s, js, _, _ = req(b, "GET", "/accounts/summary.json")
    check("the home page's card counts dormant deposits",
          s == 200 and any(l["label"] == "Dormant" and int(l["value"]) > 0 for l in js["lines"]), f"{s} {js}")

    # Back to the real today, and every deposit made dormant here woken again, so the
    # areas after this one find their accounts as they left them.
    # Notices are kept for 12 months (by the clock): one older goes as the Broker restarts.
    psql("INSERT INTO notices (owner, kind, message, created_at) VALUES "
         "('regress-bot', 'status', 'regression: 13 months old', now() - interval '13 months'), "
         "('regress-bot', 'status', 'regression: 11 months old', now() - interval '11 months')")
    relaunch("broker", PAYSYS_TODAY=None)
    check("the Broker restarts on today again", wait_up(P["broker"]))
    deadline = time.monotonic() + 60
    left = ""
    while time.monotonic() < deadline:
        left = psql("SELECT string_agg(message, ',' ORDER BY message) FROM notices "
                    "WHERE message LIKE 'regression: % months old'")
        if left == "regression: 11 months old":
            break
        time.sleep(1)
    check("... and removes notices more than 12 months old, keeping the rest", left == "regression: 11 months old", left)
    psql("DELETE FROM notices WHERE message LIKE 'regression: % months old'")
    woke = []
    for _ in range(20):  # 200 at a time, the most a list gives
        s, js, _, _ = broker("GET", "/v1/bank-accounts?status=dormant&limit=200", user="alice")
        if s != 200 or not js:
            break
        woke += [broker("POST", f"/v1/bank-accounts/{a['id']}/reactivate", {}, user="alice")[0] for a in js]
    left = psql("SELECT count(*) FROM bank_accounts WHERE status = 'dormant'")
    check(f"... and an admin reactivates the {len(woke)} other deposits made dormant",
          s == 200 and woke and all(w == 200 for w in woke) and left == "0", f"{s} {woke[:5]} left {left}")
    s, js, text, _ = broker("PATCH", f"/v1/bank-accounts/{fay['id']}", {"status": "active"}, user="alice")
    check("... and unfreezes the frozen one", s == 200, f"{s} {text[:200]}")
