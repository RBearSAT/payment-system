"""Regression area "correspondent": wait_final, correspondent_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def wait_final(ids, seconds=30):
    """Wait for the instructions to get their bank results; returns id -> instruction."""
    deadline = time.time() + seconds
    while True:
        got = {i: broker("GET", f"/v1/transactions/{i}")[1] for i in ids}
        if all(g and g["status"] in ("completed", "failed") for g in got.values()) or time.time() > deadline:
            return got
        time.sleep(1)


def correspondent_tests(R, I, outbox):
    corr = {"authorization": f"Bearer {H.CORRESPONDENT_TOKEN}"}
    start("Correspondent: files go to it")
    s, js, _, _ = broker("GET", "/settlement", auth=True)
    sent = [b for b in js["batches"] if b["rail"] in ("bacs", "sepa") and b["status"] == "written"]
    check("the Bacs and SEPA files were sent: each batch keeps the correspondent's id for its file",
          len(sent) >= 2 and all(re.fullmatch(r"F-[0-9a-f]{16}", b.get("correspondent_file_id") or "") for b in sent),
          str(sent)[:300])
    ach = [b for b in js["batches"] if b["rail"] == "ach" and b["status"] == "written"]
    check("... and ACH files weren't", ach and all(b.get("correspondent_file_id") is None for b in ach))
    s, rj, text, _ = open_ext("REJECT ME", {"kind": "other_bank", "country": "JP", "bic": "MHCBJPJT",
                                            "account_number": "1112223"}, "JPY")
    PLAIN.add("1112223")
    check("(a payee the mock's banks turn down)", s == 201, f"{s} {text[:160]}")
    wires = {}
    for label, amt, cur, c in [("ok", 15_000, "JPY", R["Tokyo Trading"]), ("closed", 50_013, "CAD", R["Maple Ltd"]),
                               ("rejected", 2_000, "JPY", rj.get("account_ref"))]:
        s, w, text, _ = fx_instr("payment", amt, cur, R["Jane Doe"], c, f"wire {label}")
        check(f"(a wire: {label})", s == 201 and w["rail"] == "wire", f"{s} {text[:200]}")
        wires[label] = w if s == 201 else {}
    s, q = write_file("wire")
    _, text = outbox_file(outbox, "wire", int(q["written"])) if "written" in q else (None, "")
    check("Wire: the file is written and sent", bool(text), str(q))
    if wires.get("ok"):
        s, _, msg, _ = set_status(wires["ok"]["id"], "completed")
        check("a person can't record a wire's result: the correspondent reports it (409)",
              s == 409 and "correspondent" in msg, f"{s} {msg[:160]}")
        s, ov, _, _ = req(P["settlement"], "GET", "/api/overview")
        aw = next((a for a in ov["awaiting"] if a["id"] == str(wires["ok"]["id"])), None)
        check("... and the Settlement page offers no buttons for it", (aw and aw["from_correspondent"])
              or wires["ok"]["id"] not in [i["id"] for i in broker("GET", "/v1/transactions?status=submitted")[1]])
    try:
        root = ET.fromstring(text or "<x/>")
        ns = {"p": root.tag.split("}")[0][1:]}
        amts = {(e.get("Ccy"), e.text) for e in root.iter(f"{{{ns['p']}}}InstdAmt")}
        check("Wire: pain.001.001.09, each amount in its own currency's decimals (¥ have none)",
              ns["p"].endswith("pain.001.001.09") and amts == {("JPY", "15000"), ("CAD", "500.13"), ("JPY", "2000")},
              str(amts))
        others = [e.text for e in root.iter(f"{{{ns['p']}}}Id")]
        check("Wire: paid from the nostro in each currency, at the correspondent",
              "PST-NOSTRO-JPY" in others and "PST-NOSTRO-CAD" in others and "<BICFI>MOCKUS33XXX</BICFI>" in text,
              str(others))
        check("Wire: to the beneficiary's bank and account", "<BICFI>MHCBJPJT</BICFI>" in text
              and "<BICFI>ROYCCAT2</BICFI>" in text and "7654321" in others and "0001234567" in others)
        check("Wire: never the customer's own account", not any(n in text for n in ISSUED.values()))
    except ET.ParseError as e:
        check("Wire: parses as XML", False, str(e))

    start("Correspondent: results")
    ids = [i["id"] for i in I.get("bacs", []) + I.get("sepa", [])] + [w["id"] for w in wires.values() if w]
    got = wait_final(ids)
    check("Settlement collects the correspondent's results by itself",
          all(g["status"] in ("completed", "failed") for g in got.values()),
          str({i: g["status"] for i, g in got.items()}))
    check("... Bacs and SEPA payments completed",
          all(got[i["id"]]["status"] == "completed" for i in I.get("bacs", []) + I.get("sepa", [])))
    if all(wires.values()):
        ok, closed, rejected = (got[wires[k]["id"]] for k in ("ok", "closed", "rejected"))
        check("... a wire completed", ok["status"] == "completed" and "failure_reason" not in ok, str(ok)[:200])
        check("... an amount ending in .13 failed: \"account closed\"",
              closed["status"] == "failed" and closed.get("failure_reason") == "account closed", str(closed)[:300])
        check("... a payee called REJECT ME failed: \"beneficiary bank rejected\"",
              rejected["status"] == "failed" and rejected.get("failure_reason") == "beneficiary bank rejected",
              str(rejected)[:300])
        check("the rate stays the one quoted: ¥15,000 for $100.84 at 148.7475",
              ok["fx"]["rate"] == "148.7475" and ok["fx"]["source_amount_minor"] == 10_084, str(ok.get("fx")))
    n = psql("SELECT count(*) FROM audit_log WHERE actor = 'settlement-app' AND via = 'settlement' "
             "AND action = 'instruction.status'")
    check("... logged as the Settlement app's own", int(n or 0) >= len(ids), n)
    n = psql("SELECT count(*) FROM audit_log WHERE detail = 'submitted → failed: account closed'")
    check("... with the reason", n == "1", n)
    s, _, text, _ = broker("POST", f"/v1/transactions/{ids[0]}/result", {"status": "completed", "reason": "x"},
                           auth=True, user="alice")
    check("only a failed result has a reason (400)", s == 400, f"{s} {text[:120]}")

    start("Correspondent: an upload whose answer is lost")
    s, lose, text, _ = open_ext("LOSE THE ANSWER", {"kind": "eu_bank", "iban": "AT611904300234573201"})
    PLAIN.add("AT611904300234573201")
    check("(a payee whose file the mock takes, then answers 503 as if the reply were lost)",
          s == 201, f"{s} {text[:160]}")
    s, lp, text, _ = fx_instr("payment", 1_500, "EUR", R["Jane Doe"], lose.get("account_ref"), "lost answer")
    check("(a SEPA payment to it)", s == 201 and lp["rail"] == "sepa", f"{s} {text[:160]}")
    s, q = write_file("sepa")
    batch = [b for b in broker("GET", "/settlement", auth=True)[1]["batches"] if str(b["id"]) == q.get("written")]
    check("no answer to the upload: Settlement asks the correspondent, which has the file, so the batch is "
          "written (not released and sent again)",
          batch and batch[0]["status"] == "written"
          and re.fullmatch(r"F-[0-9a-f]{16}", batch[0].get("correspondent_file_id") or ""), f"{q} {str(batch)[:300]}")
    if batch:
        s, found, _, _ = req(P["correspondent"], "GET",
                             "/files?name=" + urllib.parse.quote(batch[0]["file_name"]), headers=corr)
        check("... the correspondent finds it by its name, with the same id",
              s == 200 and found["file_id"] == batch[0]["correspondent_file_id"], f"{s} {found}")
    s, _, _, _ = req(P["correspondent"], "GET", "/files?name=never-sent.xml", headers=corr)
    check("... and a name it never got is 404", s == 404, str(s))
    check("... asking needs the token (401)", req(P["correspondent"], "GET", "/files?name=x")[0] == 401)
    if s == 201 or lp:
        got = wait_final([lp["id"]])[lp["id"]]
        check("... and the payment completes, once", got["status"] == "completed", str(got)[:200])

    start("Correspondent: the nostro accounts")
    s, nos, text, _ = req(P["correspondent"], "GET", "/nostro", headers=corr)
    paid = {a["currency"]: a["opening_minor"] - a["balance_minor"] for a in (nos or {}).get("accounts", [])}
    rows = psql("SELECT currency, sum(amount_minor) FROM payment_instructions "
                "WHERE rail IN ('bacs', 'sepa', 'wire') AND status = 'completed' GROUP BY currency")
    want = {c: int(v) for c, v in (r.split("|") for r in rows.splitlines() if r)}
    check("each nostro is down by exactly what completed in its currency",
          s == 200 and want and all(paid.get(c, 0) == want.get(c, 0) for c in set(paid) | set(want)),
          f"paid {paid}, completed {want}")
    check("... and failed payments took nothing (no CAD left the nostro)", paid.get("CAD") == 0, str(paid))
    check("the nostro needs the token (401)", req(P["correspondent"], "GET", "/nostro")[0] == 401)
    s, _, page, _ = req(P["correspondent"], "GET", "/")
    check("the mock's page says it's a MOCK, with the balances", s == 200 and "MOCK" in page and "JPY" in page)

    start("Correspondent: a restart forgets nothing")
    files_before = re.search(r"(\d+) file\(s\) received", page)
    nos = req(P["correspondent"], "GET", "/nostro", headers=corr)[1]
    restart("correspondent")
    check("the mock starts again", wait_up(P["correspondent"]))
    s, nos2, _, _ = req(P["correspondent"], "GET", "/nostro", headers=corr)
    check("... with the same nostro accounts, entries and all", s == 200 and nos2 == nos,
          f"{s} {str(nos2)[:200]}")
    s, _, page2, _ = req(P["correspondent"], "GET", "/")
    files_after = re.search(r"(\d+) file\(s\) received", page2)
    check("... and the same files", files_before and files_after and files_before[1] == files_after[1]
          and int(files_after[1]) > 0, f"{files_before and files_before[0]} / {files_after and files_after[0]}")
    if batch:
        fid = batch[0]["correspondent_file_id"]
        s, found, _, _ = req(P["correspondent"], "GET",
                             "/files?name=" + urllib.parse.quote(batch[0]["file_name"]), headers=corr)
        check("... a file it took before is still found by name, with its id",
              s == 200 and found["file_id"] == fid, f"{s} {found}")
        s, res, _, _ = req(P["correspondent"], "GET", f"/files/{fid}/results", headers=corr)
        check("... and still answered: done, its payment completed",
              s == 200 and res["status"] == "done" and [p["completed"] for p in res["payments"]] == [True],
              f"{s} {str(res)[:200]}")
    state = open(os.path.join(H.MOCK_STATE, "state.json"), encoding="utf-8").read()
    check("what it keeps holds no account numbers", not [p for p in PLAIN if p in state],
          str([p for p in PLAIN if p in state]))
    check("... and no temporary file is left", not os.path.exists(os.path.join(H.MOCK_STATE, "state.json.tmp")))

    start("Correspondent: booked at its rate, and reconciled")
    ok = got_ok = None
    if wires.get("ok"):
        ok = wires["ok"]
        got_ok = broker("GET", f"/v1/transactions/{ok['id']}")[1]
        check("a completed wire says what its yen cost: at the correspondent's 150.25, $99.83",
              got_ok.get("settled") == {"rate": "150.25", "usd_minor": 9_983}, str(got_ok.get("settled")))
        lines = psql("SELECT account || ' ' || currency || ' ' || amount_minor FROM ledger_lines l "
                     f"JOIN ledger_entries e ON e.id = l.entry_id WHERE e.instruction_id = {ok['id']} ORDER BY l.id")
        check("... booked so: Jane pays the $100.84 quoted and the $25.00 wire fee, the yen cost $99.83, "
              "the $1.01 between is the Bank's exchange gain, the fee its income, and the yen leave the JPY nostro",
              lines.splitlines() == [f"{R['Jane Doe']} USD -12584", "GL:fx-conversion USD 9983",
                                     "GL:fx-gain-loss USD 101", "GL:fee-income USD 2500",
                                     "GL:fx-conversion JPY -15000", "GL:nostro:jpy JPY 15000"], lines)
        n = psql("SELECT count(*) FROM audit_log WHERE target = 'instruction " + str(ok["id"]) + "' AND detail = "
                 "'submitted → completed, at the correspondent''s rate 150.25: cost 99.83 USD, quoted 100.84 USD'")
        check("... and logged with the rate and both amounts", n == "1", n)
    s, _, text, _ = broker("POST", f"/v1/transactions/{ids[0]}/result", {"status": "completed"}, auth=True,
                           user=None)
    check("a payment abroad's result without what its currency cost is refused (400)",
          s == 400 and "conversion" in text, f"{s} {text[:160]}")
    ach_id = I["ach"][0]["id"] if I.get("ach") else ids[0]
    s, _, text, _ = broker("POST", f"/v1/transactions/{ach_id}/result",
                           {"status": "completed", "conversion": {"rate": "1", "usd_minor": 5}}, auth=True, user="alice")
    check("... and one at home with a conversion (400)", s == 400 and "only a completed payment abroad" in text,
          f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", f"/v1/transactions/{ids[0]}/result",
                           {"status": "completed", "conversion": {"rate": "-1", "usd_minor": 5}}, auth=True, user=None)
    check("... or a rate that isn't one (400)", s == 400 and "rate" in text, f"{s} {text[:160]}")
    s, nl, text, _ = broker("GET", "/settlement/nostro?since=2000-01-01T00:00:00Z", auth=True)
    check("the Broker lists the ledger's nostro movements (Settlement token), signed as the statement",
          s == 200 and ok and {"instruction_id": ok["id"], "currency": "JPY", "amount_minor": -15_000}.items()
          <= next((x for x in nl["lines"] if x["instruction_id"] == ok["id"]), {}).items(), f"{s} {text[:300]}")
    check("... with the exchange gain so far", s == 200 and nl["fx_gain_loss_minor"] > 0, str(nl.get("fx_gain_loss_minor")))
    check("... and only to the Settlement app (403)", broker("GET", "/settlement/nostro?since=2000-01-01T00:00:00Z")[0] == 403)
    s, ov, _, _ = req(P["settlement"], "GET", "/api/overview")
    check("the Settlement page: the nostro accounts match the ledger, payment for payment",
          s == 200 and ov["nostro"] and ov["nostro"]["differences"] == 0 and ov["nostro"]["fx_gain_loss"],
          str(ov and (ov["nostro"], ov["nostro_error"]))[:400])
    # A booking the correspondent never made: the failed CAD wire, as if it had been paid.
    closed = wires.get("closed") or {}
    if closed:
        psql("BEGIN; INSERT INTO ledger_entries (kind, instruction_id, actor, memo) VALUES "
             f"('settled', {closed['id']}, 'regression', 'a booking the correspondent never made'); "
             "INSERT INTO ledger_lines (entry_id, account, currency, amount_minor) VALUES "
             "(currval('ledger_entries_id_seq'), 'GL:nostro:cad', 'CAD', 500), "
             "(currval('ledger_entries_id_seq'), 'GL:fx-conversion', 'CAD', -500); COMMIT;")
        s, ov, _, _ = req(P["settlement"], "GET", "/api/overview")
        n = (ov or {}).get("nostro") or {}
        diffs = [d for c in n.get("rows", []) for d in c["differences"]]
        check("a ledger booking the correspondent's statement doesn't have is flagged on the page",
              n.get("differences") == 1
              and f"#{closed['id']}: the ledger moved -5.00 CAD, the correspondent's statement nothing" in diffs,
              str(n)[:500])
        logged = False
        for _ in range(20):
            log = open(os.path.join(H.WORK, "settlement.log"), encoding="utf-8", errors="replace").read()
            if "don't match the correspondent's statement" in log:
                logged = True
                break
            time.sleep(0.5)
        check("... and logged by the poller (payments abroad keep going)", logged)
        psql(f"DELETE FROM ledger_lines WHERE entry_id IN (SELECT id FROM ledger_entries "
             f"WHERE instruction_id = {closed['id']}); DELETE FROM ledger_entries WHERE instruction_id = {closed['id']}")
        s, ov, _, _ = req(P["settlement"], "GET", "/api/overview")
        check("... and the page is clean again once it's gone", (ov.get("nostro") or {}).get("differences") == 0)

    start("Correspondent: refused files")
    s, _, text, _ = req(P["correspondent"], "POST", "/files", headers=corr,
                        body={"rail": "sepa", "file_name": "bad.xml", "contents": "<Document/>"})
    check("the mock refuses a malformed file (400)", s == 400 and "pain.001" in text, f"{s} {text[:160]}")
    s, p, text, _ = fx_instr("payment", 4242, "EUR", R["Jane Doe"], R["Belgique SA"], "refused file")
    check("(a SEPA payment for a Settlement app that names the wrong bank)", s == 201, f"{s} {text[:160]}")
    s, q = write_file("sepa", port=P["wrongbic"])
    check("a file the correspondent refuses isn't written: its batch is released", "failed" in q, str(q))
    batch = [b for b in broker("GET", "/settlement", auth=True)[1]["batches"] if str(b["id"]) == q.get("failed")]
    check("... with the correspondent's reason", batch and batch[0]["status"] == "released"
          and "debtor agent" in (batch[0]["error"] or ""), str(batch)[:300])
    left = os.listdir(os.path.join(H.WORK, "outbox-wrongbic", "sepa")) \
        if os.path.isdir(os.path.join(H.WORK, "outbox-wrongbic", "sepa")) else []
    check("... the unsent file is taken out of the outbox", left == [], str(left))
    if s == 201 or p:
        check("... and the payment is pending again", broker("GET", f"/v1/transactions/{p['id']}")[1]["status"]
              == "pending")
        set_status(p["id"], "cancelled")
