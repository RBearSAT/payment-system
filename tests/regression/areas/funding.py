"""Regression area "funding": first_weekday_of_next_month, deposit_funding_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def first_weekday_of_next_month(d):
    nxt = (d.replace(day=1) + datetime.timedelta(days=32)).replace(day=1)
    while nxt.weekday() >= 5:
        nxt += datetime.timedelta(days=1)
    return nxt


def deposit_funding_tests(R):
    """Opening deposits (cash now, or a transfer that funds a pending deposit when it's
    posted), overdrafts, and savings withdrawal limits."""
    start("Deposit products: opening deposits, overdrafts and withdrawal limits")
    P_ = "/v1/deposit-products"

    def add(name, kind, terms):
        s, js, text, _ = broker("POST", P_, {"name": name, "kind": kind, "terms": terms}, user="alice")
        assert s == 201, f"adding {name}: {s} {text}"
        return js

    def acct(a):
        return broker("GET", acct_path(a), user="alice")[1]

    def cancel(iid, user="alice"):
        """Cancel pending transfer `iid` as whoever made it (an opening deposit: the admin)."""
        not_sent_yet(iid)
        return broker("POST", f"/v1/transfers/{iid}/cancel", user=user)

    def opening(a):
        """The instruction made to fund deposit `a`."""
        iid = psql(f"SELECT id FROM payment_instructions WHERE creditor_account = '{a['account_ref']}' "
                   f"AND reference = 'opening deposit'")
        return broker("GET", f"/v1/transactions/{iid}", user="alice")[1] if iid else {}

    plus = add("Regress Plus Checking", "checking", {"min_opening_minor": 10_000, "overdraft_limit_minor": 50_000})
    saver = add("Regress Limited Savings", "savings", {"monthly_withdrawal_limit": 2})
    H.FUND_NEW_DEPOSITS = False
    try:
        def open_on(name, product, deposit=None, owner="regress-bot"):
            details = {"kind": "deposit", "product_id": product["id"]}
            if deposit:
                details["opening_deposit"] = deposit
            return broker("POST", "/v1/bank-accounts", {"name": name, "details": details, "owner": owner},
                          user="alice")

        # A product with a minimum needs an opening deposit of at least that.
        s, _, text, _ = open_on("Xfund", plus)
        check("a product with a minimum refuses a deposit without an opening deposit (400)",
              s == 400 and "needs an opening deposit of at least 100.00 USD" in text, f"{s} {text[:200]}")
        s, _, text, _ = open_on("Xfund", plus, {"source": "cash", "amount_minor": 9_999})
        check("... and one below the minimum (400)", s == 400 and "at least 100.00" in text, f"{s} {text[:200]}")
        for label, dep, contains in (
                ("a bill as the source", {"source": "BIL-00001001", "amount_minor": 10_000}, "cash"),
                ("no amount", {"source": "cash", "amount_minor": 0}, "between"),
                ("a source that doesn't exist", {"source": "ACC-99999999", "amount_minor": 10_000}, "doesn't exist"),
                ("someone else's account", {"source": R["Jane Doe"], "amount_minor": 10_000}, "own accounts"),
                ("a credit card", {"source": R["Carla Card"], "amount_minor": 10_000}, "comes from a deposit")):
            owner = "bob" if label == "someone else's account" else "regress-bot"
            s, _, text, _ = open_on("Xfund", plus, dep, owner=owner)
            check(f"... {label} as its opening deposit is refused (400)", s == 400 and contains in text,
                  f"{s} {text[:200]}")
        n = psql("SELECT count(*) FROM bank_accounts WHERE name = 'Xfund'")
        check("... and nothing refused was opened", n == "0", n)

        # Cash: posted as it opens.
        s, cashed, text, _ = open_on("Cass Cash", plus, {"source": "cash", "amount_minor": 10_000})
        check("cash: it opens active with the money in it",
              s == 201 and cashed["status"] == "active" and cashed["balance_minor"] == 10_000, f"{s} {text[:300]}")
        a = psql(f"SELECT detail FROM audit_log WHERE action = 'ledger.cash_deposit' "
                 f"AND target = 'account {cashed['account_ref']}'") if s == 201 else ""
        check("... logged as its opening deposit", a == "100.00 USD paid in: opening deposit", a)
        check("... and it may spend its balance plus its overdraft (100.00 + 500.00)",
              s == 201 and cashed["product"]["overdraft_limit_minor"] == 50_000, str(cashed.get("product")))

        # A transfer from the owner's own deposit: pending until it's posted.
        s, booked, text, _ = open_on("Bea Booked", plus, {"source": R["Jane Doe"], "amount_minor": 20_000})
        check("from the owner's deposit: it opens pending funding, at 0.00",
              s == 201 and booked["status"] == "pending_funding" and booked["balance_minor"] == 0, f"{s} {text[:300]}")
        if s != 201:
            return
        fund = opening(booked)
        check("... with a transfer into it, by book, pending, made by the admin who opened it",
              fund.get("kind") == "transfer" and fund.get("rail") == "book" and fund.get("status") == "pending"
              and fund.get("amount_minor") == 20_000 and fund.get("debtor_account") == R["Jane Doe"]
              and fund.get("submitted_by") == "alice", str(fund)[:300])
        s, _, text, _ = instr("payment", 100, "USD", booked["account_ref"], R["Jane Doe"], "too soon")
        check("a pending deposit can't pay anything out (400)",
              s == 400 and "waiting for its opening deposit" in text, f"{s} {text[:200]}")
        s, _, text, _ = acct_status(booked, "active")
        check("... nobody makes it active by hand (409)", s == 409, f"{s} {text[:160]}")
        s, _, text, _ = acct_status(booked, "frozen")
        check("... nor freezes it (409)", s == 409, f"{s} {text[:160]}")
        s, _, text, _ = acct_status(booked, "closed")
        check("... nor closes it while its opening deposit is on its way (409)",
              s == 409 and "pending" in text, f"{s} {text[:160]}")
        s, js, _, _ = broker("GET", "/v1/bank-accounts?status=pending_funding", user="alice")
        check("... and it's listed under ?status=pending_funding",
              s == 200 and booked["account_ref"] in [x["account_ref"] for x in js], str(s))
        books_due(fund["id"])
        a = acct(booked)
        check("once the transfer is posted, it's active with the money in it",
              a["status"] == "active" and a["balance_minor"] == 20_000, json.dumps(a)[:300])
        a = psql(f"SELECT actor || ': ' || detail FROM audit_log WHERE action = 'account.status' "
                 f"AND target = 'account {booked['account_ref']}'")
        check("... the Broker logged it", a == "broker: now active: its opening deposit (at least 100.00 USD) arrived", a)

        # A transfer from the owner's US bank account: an ACH pull.
        s, pulled, text, _ = open_on("Paul Pulled", plus, {"source": R["Pat Payee"], "amount_minor": 15_000})
        fund = opening(pulled) if s == 201 else {}
        check("from the owner's US bank account: pending funding, with an ACH pull into it",
              s == 201 and pulled["status"] == "pending_funding" and fund.get("rail") == "ach"
              and fund.get("status") == "pending", f"{s} {text[:200]} {str(fund)[:200]}")
        if fund:
            cancel(fund["id"])
            a = acct(pulled)
            check("... if the pull is cancelled, it stays pending", a["status"] == "pending_funding", a["status"])
            s, js, text, _ = broker("POST", f"/v1/bank-accounts/{pulled['id']}/deposits",
                                    {"amount_minor": 9_000, "memo": "part"}, user="alice")
            check("... cash below the minimum leaves it pending",
                  s == 200 and js["status"] == "pending_funding", f"{s} {text[:200]}")
            s, js, text, _ = broker("POST", f"/v1/bank-accounts/{pulled['id']}/deposits",
                                    {"amount_minor": 1_000, "memo": "rest"}, user="alice")
            check("... and once it reaches the minimum, it's active", s == 200 and js["status"] == "active",
                  f"{s} {text[:200]}")

        s, empty, text, _ = open_on("Ellie Empty", plus, {"source": R["Jane Doe"], "amount_minor": 10_000})
        if s == 201:
            cancel(opening(empty)["id"])
            s, js, text, _ = acct_status(empty, "closed")
            check("a pending deposit with nothing on its way and nothing in it can be closed",
                  s == 200 and js["status"] == "closed", f"{s} {text[:160]}")

        # No minimum: a transfer funds it, but it's active from the start.
        s, basic, text, _ = open_bank("Nina NoMin", {"kind": "deposit", "account_type": "checking",
                                                     "opening_deposit": {"source": R["Jane Doe"],
                                                                         "amount_minor": 500}})
        check("with no minimum, a deposit opened with a transfer is active at once",
              s == 201 and basic["status"] == "active" and opening(basic).get("status") == "pending",
              f"{s} {text[:200]}")

        # Overdraft: a checking product's limit counts towards what it may spend.
        s, od, text, _ = open_on("Olly Overdraft", plus, {"source": "cash", "amount_minor": 10_000})
        s, t1, text, _ = instr("transfer", 55_000, "USD", od["account_ref"], cashed["account_ref"], "into overdraft")
        check("with 100.00 and a 500.00 overdraft, 550.00 goes",
              s == 201 and t1["status"] == "completed", f"{s} {text[:200]}")
        a = acct(od)
        check("... leaving it 450.00 overdrawn", a["balance_minor"] == -45_000, json.dumps(a)[:200])
        s, t2, text, _ = instr("transfer", 5_001, "USD", od["account_ref"], cashed["account_ref"], "past overdraft")
        check("... and 50.01 more is past its overdraft: failed on its date",
              s == 201 and t2["status"] == "failed" and "had 50.00 USD available" in (t2.get("failure_reason") or ""),
              f"{s} {text[:300]}")
        check("... and its available shows the overdraft left (50.00)",
              acct(od)["balance_minor"] - acct(od)["held_minor"] + 50_000 == 5_000, str(acct(od))[:200])
        s, _, text, _ = acct_status(od, "closed")
        check("... and while overdrawn it can't close (409)", s == 409 and "overdrawn" in text, f"{s} {text[:160]}")

        # Withdrawal limits: savings payments out, counted by their payment date's month.
        s, sv, text, _ = open_on("Sid Saver", saver, {"source": "cash", "amount_minor": 100_000})
        check("(a savings deposit allowing 2 payments out a month)",
              s == 201 and sv["product"]["monthly_withdrawal_limit"] == 2, f"{s} {text[:200]}")
        s2, sv2, _, _ = open_on("Sue Sender", saver, {"source": "cash", "amount_minor": 100_000})
        if s != 201 or s2 != 201:
            return

        def out(ref, date=None, frm=sv):
            body = {"amount_minor": 100, "currency": "USD", "debtor_account": frm["account_ref"],
                    "creditor_account": cashed["account_ref"], "reference": ref}
            if date:
                body["payment_date"] = date.isoformat()
            return broker("POST", "/v1/transfers", body)
        when = first_weekday_of_next_month(TODAY)
        s, w1, text, _ = out("w1", when)
        s, w2, text, _ = out("w2", when)
        check("two payments out in a month are fine", s == 201 and w1.get("id"), f"{s} {text[:200]}")
        s, _, text, _ = out("w3", when)
        check("... a third dated that month is refused (409)",
              s == 409 and "may make 2 payments out a month" in text and when.strftime("%B %Y") in text,
              f"{s} {text[:200]}")
        later = first_weekday_of_next_month(when)
        s, w3, text, _ = out("w3", later)
        check("... but one dated next month is fine", s == 201, f"{s} {text[:200]}")
        if s == 201:
            s, _, text, _ = broker("POST", f"/v1/transfers/{w3['id']}/change", {"payment_date": when.isoformat()})
            check("... and moving it into the full month is refused (409)",
                  s == 409 and "may make 2" in text, f"{s} {text[:200]}")
            cancel(w3["id"], user="regress-bot")
        # Checked again as it's sent: two made under a limit of 2, then the deposit moves to
        # a version allowing 1. (Posting re-dates each to today: both count in one month.)
        s, a1, _, _ = out("a1", later, frm=sv2)
        s, a2, _, _ = out("a2", later, frm=sv2)
        check("(two payments out made from another savings deposit, for one month)",
              a1.get("status") == "pending" and a2.get("status") == "pending", f"{a1} {a2}"[:200])
        s, v2, text, _ = broker("POST", f"{P_}/{saver['id']}/versions",
                                {"terms": {"monthly_withdrawal_limit": 1}}, user="alice")
        s, _, text, _ = broker("PUT", f"/v1/bank-accounts/{sv2['id']}/product",
                               {"version_id": v2["current"]["id"]}, user="alice")
        check("(it moves to a version allowing 1 a month)", s == 200, f"{s} {text[:160]}")
        s, _, text, _ = out("a3", later, frm=sv2)
        check("... a third that month is refused when made (409)",
              s == 409 and "may make 1 payment out a month" in text, f"{s} {text[:200]}")
        if a1.get("id") and a2.get("id"):
            books_due(a1["id"])
            books_due(a2["id"])
            st = psql(f"SELECT status || ':' || coalesce(failure_reason, '') FROM payment_instructions "
                      f"WHERE id IN ({a1['id']}, {a2['id']}) ORDER BY id").split("\n")
            check("... and of the two already made, the one over the new limit fails as it's sent",
                  st[0].startswith("completed") and st[1].startswith("failed:not sent:")
                  and "may make 1 payment out a month" in st[1], str(st))
    finally:
        H.FUND_NEW_DEPOSITS = True
