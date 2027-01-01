"""Regression area "web": grouped_by_owner, no_plain, web_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def grouped_by_owner(label, port, path, noun, totals=False):
    """An admin's list puts each owner's rows together, the first under a heading; a user's isn't grouped."""
    s, js, _, _ = req(port, "GET", path)
    rows = (js or {}).get("rows", [])
    heads = [r["head"] for r in rows if r.get("head")]
    owners = [h["owner"] for h in heads]
    check(f"{label} (an admin): grouped by owner, by name, each with how many",
          s == 200 and len(owners) >= 2 and owners == sorted(owners, key=lambda o: (o.lower(), o))
          and len(set(owners)) == len(owners) and {"bob", "regress-bot"} <= set(owners)
          and all(re.fullmatch(rf"\d+ {noun}s?", h["count"]) for h in heads), str(heads)[:300])
    if totals:
        check("... with what each owner's deposits hold", any(h["totals"].startswith("Balance ") for h in heads),
              str(heads)[:300])
    # Each owner's rows follow their heading, none of anyone else's in between.
    mixed, cur = [], None
    for r in rows:
        if r.get("head"):
            cur = r["head"]["owner"]
        elif r["owner"] != cur:
            mixed.append(r["owner"])
    check("... each owner's rows together", not mixed and all(r["head"] is None or r["head"]["owner"] == r["owner"]
                                                             for r in rows), str(mixed))
    s, js, _, _ = req(port, "GET", path, headers={"authorization": H.BOB_AUTH})
    check("... bob's own list isn't grouped", s == 200 and not any(r.get("head") for r in js["rows"]), str(s))


def no_plain(text):
    return not any(p in text for p in PLAIN)


def web_tests(R):
    start("Web apps: Account Management (the Bank's own accounts)")
    s, js, text, _ = req(P["accounts"], "GET", "/api/accounts")
    refs = [r["account_ref"] for r in (js or {}).get("rows", [])]
    check("lists the Bank's accounts with masked numbers only",
          s == 200 and R["Jane Doe"] in refs and R["Acme Supplies"] not in refs and R["City Power"] not in refs
          and no_plain(text), str([p for p in PLAIN if p in text]))
    grouped_by_owner("Accounts", P["accounts"], "/api/accounts", "account", totals=True)
    s, js, _, _ = req(P["accounts"], "POST", "/api/accounts",
                      body={"kind": "credit_card", "name": "Web Card", "credit_limit": "0"})
    check("a card with no limit is refused, saying why", s == 400 and js["error"] == "bad_request", f"{s} {js}")
    s, js, _, _ = req(P["accounts"], "POST", "/api/accounts",
                      body={"kind": "credit_card", "name": "Web Card", "credit_limit": "2,500.00"})
    newid = int(js["id"]) if s == 200 else 0
    check("issue a credit card", s == 200 and newid, f"{s} {js}")
    s, js, _, _ = broker("GET", f"/v1/bank-accounts/{newid}", user="alice")
    check("... with its limit in cents", s == 200 and js["details"]["credit_limit_minor"] == 250000, str(js)[:160])
    s, js, _, _ = req(P["accounts"], "POST", "/api/accounts",
                      body={"kind": "deposit", "name": "Ångström Savings", "account_type": "savings"})
    depid = int(js["id"]) if s == 200 else 0
    check("open a deposit (UTF-8 name)", s == 200 and depid, f"{s} {js}")
    s, js, _, _ = broker("GET", f"/v1/bank-accounts/{depid}", user="alice")
    check("... its name stored exactly", s == 200 and js["name"] == "Ångström Savings")
    s, _, _, _ = req(P["accounts"], "POST", f"/api/accounts/{depid}/status", body={"status": "frozen"})
    check("freeze it", s == 200 and broker("GET", f"/v1/bank-accounts/{depid}", user="alice")[1]["status"] == "frozen")
    req(P["accounts"], "POST", f"/api/accounts/{depid}/status", body={"status": "active"})

    start("Web apps: External accounts")
    s, js, text, _ = req(P["external"], "GET", "/api/accounts")
    rows = (js or {}).get("rows", [])
    check("lists outside accounts with masked numbers only",
          s == 200 and any(r["number"] == "XXXXX6789" for r in rows) and R["Acme Supplies"] in text
          and R["Jane Doe"] not in text and no_plain(text), str([p for p in PLAIN if p in text]))
    check("... and no cards: they're bills, in Bill Payment", not any(r["kind"] == "card" for r in rows),
          str({r["kind"] for r in rows}))
    for old, new in (("/bills?q=water", "/money/bill-payments/bills?q=water"),
                     ("/billers", "/money/bill-payments/billers"),
                     ("/bills/7/status", "/money/bill-payments/bills/7/status")):
        s, _, _, loc = req(P["external"], "GET", old)
        check(f"the old {old} goes to Bill Payment (308)", s == 308 and loc == new, f"{s} {loc}")
    s, js, text, _ = req(P["external"], "POST", "/api/accounts",
                         body={"kind": "card", "name": "Web Tester", "card_number": "4000000000000077"})
    check("a card is refused (400), its number not echoed", s == 400 and "4000000000000077" not in text, str(s))
    s, js, text, _ = req(P["external"], "POST", "/api/accounts",
                         body={"kind": "uk_bank", "name": "Web Tester", "sort_code": "12-34-5",
                               "account_number": "40000000"})
    check("a refusal doesn't echo the account number", s == 400 and "40000000" not in text, f"{s} {text[:120]}")
    s, js, text, _ = req(P["external"], "POST", "/api/accounts",
                         body={"kind": "us_bank", "name": "Web Tester", "currency": "USD",
                               "routing_number": "021000022", "account_number": "987654321",
                               "account_type": "checking"})
    check("... nor a US one's", s == 400 and "987654321" not in text, f"{s} {text[:120]}")
    s, js, _, _ = req(P["external"], "POST", "/api/accounts",
                      body={"kind": "eu_bank", "name": "Ångström AB", "currency": "EUR",
                            "iban": "FI2112345600000785"})
    check("open one (UTF-8 name)", s == 200 and js.get("id"), f"{s} {js}")
    PLAIN.add("FI2112345600000785")
    newid = int(js["id"]) if s == 200 else 0
    s, js, _, _ = broker("GET", f"/v1/external-accounts/{newid}", user="alice")
    check("... its name stored exactly", js["name"] == "Ångström AB")
    s, js, _, _ = req(P["external"], "POST", "/api/accounts",
                      body={"kind": "other_bank", "name": "Kiwi Wire", "currency": "AUD", "country": "AU",
                            "bic": "ANZBAU3M", "account_number": "0123456789"})
    check("open a wire account", s == 200 and js.get("id"), f"{s} {js}")
    PLAIN.add("0123456789")
    s, _, _, _ = req(P["external"], "POST", f"/api/accounts/{newid}/status", body={"status": "frozen"})
    check("freeze one",
          s == 200 and broker("GET", f"/v1/external-accounts/{newid}", user="alice")[1]["status"] == "frozen")
    req(P["external"], "POST", f"/api/accounts/{newid}/status", body={"status": "active"})
    grouped_by_owner("External accounts", P["external"], "/api/accounts", "account")

    start("Web apps: Bill Payment's My bills and Billers tabs")
    grouped_by_owner("My bills", P["billpay"], "/api/bills", "bill")
    s, js, text, _ = req(P["billpay"], "GET", "/api/bills")
    rows = (js or {}).get("rows", [])
    check("My bills lists bills with their billers, masked",
          s == 200 and R["City Power"] in text and any(r["number"] == "XXXXXX5678" for r in rows)
          and any(r["biller"].startswith("Biller · City Power · ") for r in rows) and no_plain(text),
          str([(r["biller"], r["number"]) for r in rows][:6]))
    cp, wc = B["City Power"], B["Water Co"]
    s, js, _, _ = req(P["billpay"], "GET", "/api/billers?q=water")
    hits = js if isinstance(js, list) else []
    check("search the directory: each match with its city and how it's paid",
          s == 200 and any(h["city"] == "Lakeview, OR" or "Lakeview" in h["city"] for h in hits)
          and any(str(h["id"]) == str(wc["id"]) and "check" in h["paid_by"] for h in hits), str(hits)[:300])
    s, js, _, _ = req(P["billpay"], "GET", "/api/billers?q=w")
    check("... too short a search says so", s == 400 and "at least 2" in js["message"], f"{s} {js}")
    s, js, _, _ = req(P["billpay"], "GET", "/api/billers?q=zzzz")
    check("... no match: an empty list", s == 200 and js == [], f"{s} {js}")
    s, js, _, _ = req(P["billpay"], "GET", f"/api/billers/{wc['id']}")
    check("choosing one gives its address", s == 200 and "8 Reservoir Rd" in json.dumps(js), f"{s} {js}")
    s, js, _, _ = req(P["billpay"], "GET", "/api/billers/999999")
    check("... a biller that isn't there: 404", s == 404, f"{s} {js}")
    s, js, text, _ = req(P["billpay"], "POST", "/api/bills",
                         body={"biller_id": wc["id"], "nickname": "Web water",
                               "customer_number": "WG7770017777777A0123456"})
    check("a refused bill doesn't echo the customer number", s == 400 and "WG7770017777777A0123456" not in text,
          f"{s} {text[:120]}")
    s, js, _, _ = req(P["billpay"], "POST", "/api/bills",
                      body={"biller_id": wc["id"], "nickname": "Web water", "customer_number": "WG777001",
                            "owner": "regress-bot"})
    check("add a bill, for regress-bot (the admin's owner field)", s == 200 and js.get("id"), f"{s} {js}")
    PLAIN.add("WG777001")
    bid = int(js["id"]) if s == 200 else 0
    s, js, _, _ = req(P["billpay"], "POST", f"/api/bills/{bid}/status", body={"status": "frozen"})
    check("freeze a bill",
          s == 200 and broker("GET", f"/v1/billing-accounts/{bid}", user="alice")[1]["status"] == "frozen", f"{s} {js}")
    s, js, text, _ = req(P["billpay"], "GET", "/api/directory")
    names = [r["name"] for r in (js or {}).get("rows", [])]
    check("Billers (an admin): the whole directory, bank details masked",
          s == 200 and "City Power" in names and "Erstwhile Cards" in names and "XXXXXX1112" in text
          and "7770001112" not in text, str(s))
    s, js, text, _ = req(P["billpay"], "GET", "/api/directory", headers={"authorization": H.BOB_AUTH})
    check("... bob (a user) gets no list, only a search", s == 200 and not js["admin"] and not js["rows"], str(s))
    s, js, text, _ = req(P["billpay"], "GET", "/api/directory?q=power", headers={"authorization": H.BOB_AUTH})
    check("... and finds a biller by name, without its bank details",
          s == 200 and any(r["name"] == "City Power" for r in js["rows"]) and "XXXXXX1112" not in text
          and "1 Grid Way" in text, str(s))
    form = {"name": "Web Sewer", "category": "utility", "line1": "5 Drain St", "city": "Reno", "state": "NV",
            "postal_code": "8950"}
    s, js, _, _ = req(P["billpay"], "POST", "/api/billers", body=form, headers={"authorization": H.BOB_AUTH})
    check("a biller with a bad ZIP is refused, saying why", s == 400 and "ZIP" in js["message"], f"{s} {js}")
    s, js, _, _ = req(P["billpay"], "POST", "/api/billers", body=dict(form, postal_code="89501"),
                      headers={"authorization": H.BOB_AUTH})
    sid = int(js["id"]) if s == 200 else 0
    check("bob adds one: for him only, paid by check, and it says where to go next",
          s == 200 and "Web Sewer is added for you only, paid by check" in js["message"], f"{s} {js}")
    s, js, _, _ = req(P["billpay"], "GET", "/api/directory", headers={"authorization": H.BOB_AUTH})
    check("... it's listed as his, waiting for review", s == 200 and any(r["name"] == "Web Sewer" for r in js["mine"]),
          str(s))
    s, js, _, _ = req(P["billpay"], "GET", "/api/directory?q=sewer")
    check("... and an admin finds it too", s == 200 and any(r["name"] == "Web Sewer" for r in js["rows"]), str(s))
    s, js, _, _ = req(P["billpay"], "GET", "/api/directory?status=review")
    check("the admin's Waiting for review list has it, with who added it",
          s == 200 and js["reviewing"] and any(r["name"] == "Web Sewer" and r["added_by"] == "bob" for r in js["rows"]),
          str(s))
    s, js, text, _ = req(P["billpay"], "POST", "/api/billers", headers={"authorization": H.BOB_AUTH},
                         body=dict(form, name="Web Pipes", postal_code="89501", routing_number="021000021",
                                   account_number="31313131", account_type="checking"))
    check("... but bob can't give one bank details (the number isn't echoed)",
          s in (400, 403) and "Only admins" in js["message"] and "31313131" not in text, f"{s} {js}")
    edit = dict(form, name="Web Sewer Co", postal_code="89501", routing_number="011000015",
                account_number="31313131", account_type="checking", status="active")
    s, js, _, _ = req(P["billpay"], "POST", f"/api/billers/{sid}", body=edit, headers={"authorization": H.BOB_AUTH})
    check("... nor change one", s in (400, 403) and "Only admins" in js["message"], f"{s} {js}")
    s, js, _, _ = req(P["billpay"], "POST", f"/api/billers/{sid}", body=edit)
    s2, b, _, _ = broker("GET", f"/v1/billers/{sid}", user="alice")
    check("an admin edits it: renamed, paid by ACH, and it says so",
          s == 200 and js["message"] == "Web Sewer Co saved: paid electronically (ACH), shared with everyone."
          and b.get("name") == "Web Sewer Co" and b.get("paid_by") == "ach", f"{s} {js} {b}")
    PLAIN.add("31313131")
    s, js, _, _ = req(P["billpay"], "GET", "/api/directory", headers={"authorization": H.BOB_AUTH})
    check("... so it's no longer bob's, waiting for review", not any("Web Sewer" in r["name"] for r in js["mine"]),
          str(s))
    s, js, _, _ = req(P["billpay"], "POST", "/api/billers", headers={"authorization": H.BOB_AUTH},
                      body=dict(form, name="Web Drains", postal_code="89502"))
    did = int(js["id"]) if s == 200 else 0
    s, js, _, _ = req(P["billpay"], "POST", f"/api/billers/{did}/clear",
                      body={"routing_number": "011000015", "account_number": "32323232", "account_type": "savings"})
    PLAIN.add("32323232")
    _, b, _, _ = broker("GET", f"/v1/billers/{did}", user="bob")
    check("an admin clears one from the review list: shared, paid by ACH",
          s == 200 and b.get("paid_by") == "ach", f"{s} {js} {str(b)[:120]}")
    s, js, _, _ = req(P["billpay"], "POST", f"/api/billers/{did}/clear",
                      body={"routing_number": "", "account_number": ""})
    check("... clearing without bank details is refused", s == 400 and "routing and account number" in js["message"],
          f"{s} {js}")

    start("Web apps: Funds Transfer (payments and transfers)")
    s, js, text, _ = req(P["instructions"], "GET", "/api/transfers")
    frm = [c["account_ref"] for c in js["from_choices"]]
    to = [c["account_ref"] for c in js["to_choices"]]
    check("Funds Transfer: the pickers list active deposit accounts, the Bank's and outside, not bills",
          R["Jane Doe"] in frm and R["Acme Supplies"] in to and R["Frozen Fred"] not in frm
          and R["Close Me UK"] not in to and R["City Power"] not in to + frm, f"{frm} {to}")
    check("... nor the Bank's cards: they're only paid, from Bill Payment",
          R["Carla Card"] not in to + frm, f"{frm} {to}")
    check("... no full numbers", no_plain(text))
    check("... it points to adding an outside account, and sends bills to Bill Payment",
          (js["add_account"] or {}).get("href") == "/accounts/external" and "Bill Payment" in js["form_note"],
          f"{js['add_account']} {js['form_note']}")
    check("... and its rows say which kind each one is", js["mixed"] and all(r["kind"] for r in js["rows"]))
    pay = {"amount": "12.34", "currency": "USD", "debtor_account": R["Jane Doe"],
           "creditor_account": R["Acme Supplies"], "reference": "web"}
    s, js, _, _ = req(P["instructions"], "POST", "/api/transfers",
                      body=dict(pay, idempotency_key=secrets.token_hex(16)))
    pid = int(js["id"]) if s == 200 and js.get("step") == "created" else 0
    check("one form: between two accounts of one person (regress-bot's) it's a transfer, and it says so",
          pid and js["message"].startswith(f"Transfer #{pid} scheduled for"), f"{s} {js}")
    b = broker("GET", f"/v1/transactions/{pid}")[1]
    check("12.34 stored as 1234 minor units, as a transfer",
          b["amount_minor"] == 1234 and b["kind"] == "transfer", str(b)[:160])
    _, other, _, _ = broker("POST", "/v1/external-accounts", {"name": "Bob's Plumber", "details": {
        "kind": "us_bank", "routing_number": "021000021", "account_number": "6600660066",
        "account_type": "checking"}}, user="bob")
    s, js, _, _ = req(P["instructions"], "POST", "/api/transfers",
                      body=dict(pay, amount="2.00", creditor_account=other["account_ref"], reference="web pay",
                                idempotency_key=secrets.token_hex(16)))
    oid = int(js["id"]) if s == 200 else 0
    check("... and to someone else's account (alice, an admin, paying bob's payee) a payment",
          oid and js["message"].startswith(f"Payment #{oid}")
          and broker("GET", f"/v1/transactions/{oid}")[1]["kind"] == "payment", f"{s} {js}")
    if oid:
        set_status(oid, "cancelled")
    not_sent_yet(pid)
    s, js, _, _ = req(P["instructions"], "GET", "/api/transfers?status=pending")
    row = next((r for r in js["rows"] if r["id"] == str(pid)), None)
    check("a pending one can be cancelled", row and row["can_cancel"] and not row["awaiting_bank"], str(row)[:200])
    s, js, _, _ = req(P["disbursements"], "GET", "/api/disbursements")
    check("Disbursements doesn't list payments or transfers",
          s == 200 and not any(r["reference"] in ("web", "web pay") for r in js["rows"]), str(s))
    s, js, _, _ = req(P["disbursements"], "POST", f"/api/disbursements/{pid}/cancel", body={})
    check("... and can't cancel one", s != 200 and broker("GET", f"/v1/transactions/{pid}")[1]["status"] == "pending",
          f"{s} {js}")
    s, js, _, _ = req(P["instructions"], "POST", "/api/transfers",
                      body=dict(pay, amount="1.00", debtor_account=R["Pat Payee"],
                                idempotency_key=secrets.token_hex(16)))
    check("a payment between two outside accounts is refused, saying why",
          s == 400 and "one side must be one of its own" in js["message"], f"{s} {js}")
    s, js, _, _ = req(P["instructions"], "POST", f"/api/transfers/{pid}/cancel", body={})
    check("cancel one", s == 200 and broker("GET", f"/v1/transactions/{pid}")[1]["status"] == "cancelled", f"{s} {js}")
    s, js, _, _ = req(P["instructions"], "POST", "/api/transfers",
                      body=dict(pay, amount="5.00", creditor_account=R["Sam Saver"], reference="web book",
                                idempotency_key=secrets.token_hex(16)))
    tid = int(js["id"]) if s == 200 else 0
    check("a transfer between two Bank accounts is booked on its date, and says so",
          tid and "booked that day" in js["message"], f"{s} {js}")
    if tid:
        books_due(tid)
    check("... and is, that day", broker("GET", f"/v1/transactions/{tid}")[1]["status"] == "completed")
    s, js, _, _ = req(P["disbursements"], "POST", "/api/disbursements",
                      body={"amount": "75.00", "currency": "USD", "debtor_account": R["Jane Doe"],
                            "creditor_account": R["Sid Savings"], "reference": "web refund",
                            "idempotency_key": secrets.token_hex(16)})
    did = int(js["id"]) if s == 200 else 0
    b = broker("GET", f"/v1/transactions/{did}")[1] if did else {}
    check("create a disbursement", b.get("kind") == "disbursement" and b.get("rail") == "ach", f"{s} {js}")
    if did:
        set_status(did, "cancelled")
    s, js, text, _ = req(P["billpay"], "GET", "/api/bill-payments")
    frm = [c["account_ref"] for c in js["from_choices"]]
    to = [c["account_ref"] for c in js["to_choices"]]
    check("Bill Payment: pay from the Bank's own deposits (never a card), to active bills and the Bank's cards",
          R["Jane Doe"] in frm and R["Carla Card"] not in frm and R["Acme Supplies"] not in frm
          and to and all(r.startswith("BIL-") or (r.startswith("ACC-") and r not in frm) for r in to)
          and R["City Power"] in to and R["Carla Card"] in to and R["City Power 2"] not in to,
          f"{frm} {to}")
    check("... and never an account at another bank (EXT-): those move money in Funds Transfer",
          not any(r.startswith("EXT-") for r in frm + to), f"{frm} {to}")
    check("... no full numbers (nor customer numbers)", no_plain(text))
    check("... and an Add a bill link beside the Bill picker",
          (js["add_account"] or {}).get("href") == "/money/bill-payments/bills?add=1#open", str(js["add_account"]))
    s, js, _, _ = req(P["billpay"], "POST", "/api/bill-payments",
                      body={"amount": "88.10", "currency": "USD", "debtor_account": R["Jane Doe"],
                            "creditor_account": R["City Power"], "reference": "web bill",
                            "idempotency_key": secrets.token_hex(16)})
    bp = int(js["id"]) if s == 200 else 0
    b = broker("GET", f"/v1/transactions/{bp}")[1] if bp else {}
    check("pay a bill", b.get("kind") == "bill_payment" and b.get("amount_minor") == 8810, f"{s} {js}")
    s, js, _, _ = req(P["billpay"], "POST", "/api/bill-payments",
                      body={"amount": "1.00", "currency": "USD", "debtor_account": R["Jane Doe"],
                            "creditor_account": R["Acme Supplies"], "reference": "not a bill",
                            "idempotency_key": secrets.token_hex(16)})
    check("a payee who isn't a biller is refused", s == 400, f"{s} {js}")
    s, js, _, _ = req(P["instructions"], "GET", "/api/transfers")
    check("the bill payment doesn't show in Funds Transfer", not any(r["reference"] == "web bill" for r in js["rows"]))
    if bp:
        not_sent_yet(bp)
        s, js, _, _ = req(P["billpay"], "POST", f"/api/bill-payments/{bp}/cancel", body={})
        check("cancel a bill payment", broker("GET", f"/v1/transactions/{bp}")[1]["status"] == "cancelled",
              f"{s} {js}")
    s, js, text, _ = req(P["settlement"], "GET", "/api/overview")
    check("Settlement's overview lists batches without numbers", s == 200 and "released" in text and no_plain(text),
          str(s))
    check("... and offers no 'book' file", "book" not in [r.get("rail") for r in js.get("rails", [])],
          str([r.get("rail") for r in js.get("rails", [])]))

    start("Money hub")
    s, summ, _, _ = broker("GET", "/summary", user="alice")  # the hub is alice's: everyone's
    s2, hub, _, _ = req(P["money"], "GET", "/api/overview")
    cards = {c["name"]: c for c in (hub or {}).get("cards", [])}
    check("hub loads, all six components up", s2 == 200 and sum(c["up"] for c in cards.values()) >= 6,
          str({n: c["up"] for n, c in cards.items()}))
    for name in ("Funds Transfer", "Disbursements", "Bill Payment", "External accounts"):
        check(f"... with a card for {name}", name in cards)
    written = summ["files_written"]
    check("hub shows files written from the Broker",
          any(st["label"] == "Files written" and st["value"] == str(written)
              for c in cards.values() for st in c["stats"]), str(written))
    comp = sum(c["count"] for c in summ["instructions"]
               if c["kind"] in ("payment", "transfer") and c["status"] == "completed")
    ft = {st["label"]: st["value"] for st in cards.get("Funds Transfer", {}).get("stats", [])}
    check("the Funds Transfer card counts payments and transfers together, as the Broker does",
          ft.get("Completed") == str(comp), f"{ft} vs {comp}")
    fams = {c["family"] for c in summ["accounts"]}
    check("the Broker's summary counts accounts by family", fams == {"bank", "external", "billing"}, str(fams))
