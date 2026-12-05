"""Regression area "settlement": verify_nacha, settlement_file_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def verify_nacha(text, entries):
    lines = text.split("\n")
    if lines and lines[-1] == "":
        lines.pop()
    problems = []
    if any(len(l) != 94 for l in lines):
        problems.append("a record isn't 94 characters")
    if len(lines) % 10:
        problems.append("not a multiple of 10 records")
    det = [l for l in lines if l[0] == "6"]
    if len(det) != 2 * entries:
        problems.append(f"{len(det)} entries for {entries} instructions")
    h = sum(int(l[3:11]) for l in det) % 10**10
    fc = [l for l in lines if l[0] == "9" and not set(l) == {"9"}][0]
    debit = sum(int(l[29:39]) for l in det if l[1:3] in ("27", "37"))
    credit = sum(int(l[29:39]) for l in det if l[1:3] in ("22", "32"))
    if int(fc[21:31]) != h:
        problems.append("entry hash wrong")
    if int(fc[31:43]) != debit or int(fc[43:55]) != credit:
        problems.append("file totals wrong")
    if int(fc[13:21]) != len(det):
        problems.append("entry count wrong")
    if int(fc[7:13]) != len(lines) // 10:
        problems.append("block count wrong")
    if debit != credit:
        problems.append("debits don't equal credits")
    for l in det:
        if (sum(int(c) * w for c, w in zip(l[3:11], [3, 7, 1] * 3)) + int(l[11])) % 10:
            problems.append("bad routing check digit in an entry")
    # Batches: a PPD one (class 200), then a CIE one for bill payments (class 220, credits
    # only), each with its own control record that adds up.
    batches, cur = [], None
    for l in lines:
        if l[0] == "5":
            cur = {"head": l, "det": []}
        elif l[0] == "6" and cur is not None:
            cur["det"].append(l)
        elif l[0] == "8" and cur is not None:
            cur["control"] = l
            batches.append(cur)
            cur = None
    if int(fc[1:7]) != len(batches):
        problems.append("batch count wrong")
    if [b["head"][50:53] for b in batches] not in (["PPD"], ["CIE"], ["PPD", "CIE"]):
        problems.append(f"unexpected batches {[b['head'][50:53] for b in batches]}")
    for n, b in enumerate(batches, 1):
        h, c, sec = b["head"], b["control"], b["head"][50:53]
        want_class = "220" if sec == "CIE" else "200"
        if h[1:4] != want_class or c[1:4] != want_class:
            problems.append(f"{sec} batch isn't service class {want_class}")
        if int(h[87:94]) != n or int(c[87:94]) != n:
            problems.append(f"{sec} batch numbered wrong")
        d = sum(int(l[29:39]) for l in b["det"] if l[1:3] in ("27", "37"))
        cr = sum(int(l[29:39]) for l in b["det"] if l[1:3] in ("22", "32"))
        if sec == "CIE" and d:
            problems.append("a debit in the CIE batch")
        if (int(c[4:10]) != len(b["det"]) or int(c[10:20]) != sum(int(l[3:11]) for l in b["det"]) % 10**10
                or int(c[20:32]) != d or int(c[32:44]) != cr):
            problems.append(f"{sec} batch control doesn't add up")
    return problems, debit


def settlement_file_tests(R, I, outbox):
    start("Settlement app: skipped accounts")
    # An ACH pull whose debtor is frozen after creation.
    s, sally, _, _ = open_ext("Skip Sally", {"kind": "us_bank", "routing_number": "021000021",
                                             "account_number": "8642097531", "account_type": "checking"})
    PLAIN.add("8642097531")
    s, sk, _, _ = instr("transfer", 700, "USD", sally["account_ref"], R["Jane Doe"], "skip-frozen")
    acct_status(sally, "frozen")
    s, q = write_file("ach")
    check("ACH file written, frozen-account instruction left out",
          "written" in q and q.get("skipped") == "1", str(q))
    ach_batch = int(q["written"])
    s, ins, _, _ = broker("GET", f"/v1/transactions/{sk['id']}")
    check("left-out instruction is still pending", ins["status"] == "pending" and ins["batch_id"] is None)
    acct_status(sally, "active")
    s, q = write_file("ach")
    check("after unfreezing, it goes in the next file", "written" in q and q.get("skipped") == "0", str(q))
    ach_batch2 = int(q["written"])
    s, q = write_file("ach")
    check("nothing left: empty ACH redirect", q.get("empty") == "ach", str(q))
    s, js, _, _ = req(P["settlement"], "POST", "/api/files", body={"rail": "book"})
    check("there's no 'book' file to write (400)", s == 400, f"{s} {js}")

    start("Settlement app: every rail's file")
    path, text = outbox_file(outbox, "ach", ach_batch)
    probs, debit = verify_nacha(text, len(I["ach"]))
    check("NACHA: structure, counts, entry hash, totals, check digits", not probs, "; ".join(probs))
    check("NACHA: holds the edge amount $99,999,999.99", "9999999999" in text)
    check("NACHA: sent to the Bank's routing number, as the originating bank",
          text.split("\n")[0][3:13].strip() == BANK_ROUTING,
          text.split("\n")[0][:40])
    entries = nacha_entries(text)
    ours = [e for e in entries if e[1] == BANK_ROUTING]
    check("NACHA: the Bank's own accounts are entries at its own routing number, with their issued numbers",
          len(ours) == len(I["ach"]) and all(re.fullmatch(r"\d{10}|" + BANK_BIN + r"\d{8}", e[2]) for e in ours),
          str([(e[1], len(e[2])) for e in entries]))
    for e in ours:
        ISSUED.setdefault(e[5].lower(), e[2])
        PLAIN.add(e[2])
    deposits = [ISSUED.get(n) for n in ("jane doe", "sam saver")]
    check("NACHA: issued numbers are random, not counted up (two opened in a row aren't neighbours)",
          all(deposits) and abs(int(deposits[0]) - int(deposits[1])) > 1
          and not any(d.startswith("100000000") for d in deposits), str(len([d for d in deposits if d])))
    check("NACHA: outside accounts' numbers decrypted into the file",
          "5550001" in text and "00012345678901234" in text)
    check("NACHA: savings accounts use codes 32/37", {"32", "37"} <= {e[0] for e in entries},
          str({e[0] for e in entries}))
    bills = [e for e in entries if e[4] == "CP12345678"]
    check("NACHA: a bill payment credits the biller's bank account, with the customer number as the ID",
          len(bills) == 1 and all(e[0] == "22" and e[1] == "021000021" and e[2] == "7770001112" for e in bills),
          str(bills))
    check("NACHA: bill payments credit the biller in a CIE batch of their own, with the payer's name",
          bills and all(e[6] == "CIE" and e[5] for e in bills)
          and all(e[6] == "PPD" for e in entries if e not in bills), str([(e[0], e[6]) for e in entries]))
    check("NACHA: no card in it: the Bank's own cards are paid by book, never by ACH",
          not any(e[2].startswith(BANK_BIN) for e in entries), str([e[2][:8] for e in entries]))
    raw = open(path, "rb").read() if path else b""
    check("the ACH file is sealed on disk: <name>.sealed, no account number in it",
          path and path.endswith(".sealed") and b"5550001" not in raw and b"NACHA" not in raw
          and not any(n.encode() in raw for n in ISSUED.values()), path)
    path2, text2 = outbox_file(outbox, "ach", ach_batch2)
    check("NACHA: second file has the skipped one", text2 and verify_nacha(text2, 1)[0] == [] and "8642097531" in text2)
    if os.name != "nt":
        check("outbox file is owner-only", (os.stat(path).st_mode & 0o777) == 0o600)

    s, q = write_file("bacs")
    path, text = outbox_file(outbox, "bacs", int(q["written"]))
    check("a file abroad is deleted from the outbox once the correspondent has it",
          path and path.startswith(H.RECEIVED) and not any(
              f.startswith(f"bacs-{int(q['written']):06d}-") for f in os.listdir(os.path.join(outbox, "bacs"))
              if os.path.isdir(os.path.join(outbox, "bacs"))), str(path))
    got = broker("GET", "/settlement", auth=True)[1]
    check("... and its SHA-256 stays with its batch",
          any(b["id"] == int(q["written"]) and b.get("file_sha256") == hashlib.sha256(text.encode()).hexdigest()
              for b in got.get("batches", [])) if text else False)
    check("... logged", "outbox: deleted a file the correspondent has" in open(
        os.path.join(H.WORK, "settlement.log"), encoding="utf-8", errors="replace").read())
    lines = text.rstrip("\n").split("\n")
    data = [l for l in lines if len(l) == 100]
    labels = [l for l in lines if len(l) == 80]
    check("Bacs: 100-character data records and 80-character labels", len(data) + len(labels) == len(lines)
          and len(data) == len(I["bacs"]) + 1, f"{len(data)} data, {len(labels)} labels, {len(lines)} lines")
    check("Bacs: a credit (99) to each payee, with its sort code and decrypted account number",
          sorted(l[:17] for l in data if l[15:17] == "99") == ["12345631415926099", "20000055779911099"],
          str([l[:17] for l in data]))
    check("Bacs: paid from the GBP nostro (400000 12345678), not the ACC- accounts",
          all(l[17:31] == "40000012345678" for l in data) and not any(n in text for n in ISSUED.values()))
    contra = [l for l in data if l[15:17] == "17"]
    check("Bacs: one contra debits the nostro with the total",
          len(contra) == 1 and contra[0][:14] == "40000012345678"
          and int(contra[0][35:46]) == sum(i["amount_minor"] for i in I["bacs"]), str(contra))
    check("Bacs: holds the edge amount £20m", "02000000000" in text)

    s, q = write_file("sepa")
    sepa_batch = int(q["written"])
    path, text = outbox_file(outbox, "sepa", sepa_batch)
    try:
        root = ET.fromstring(text)
        ns = {"p": root.tag.split("}")[0][1:]}
        nb = int(root.find("p:CstmrCdtTrfInitn/p:GrpHdr/p:NbOfTxs", ns).text)
        cs = root.find("p:CstmrCdtTrfInitn/p:GrpHdr/p:CtrlSum", ns).text
        amts = [e.text for e in root.iter(f"{{{ns['p']}}}InstdAmt")]
        total = sum(int(a.replace(".", "")) for a in amts)
        check("SEPA: pain.001.001.09, parses as XML", ns["p"].endswith("pain.001.001.09"))
        check("SEPA: NbOfTxs and CtrlSum match the transfers",
              nb == len(I["sepa"]) == len(amts) and int(cs.replace(".", "")) == total, f"{nb} {cs} {amts}")
        check("SEPA: edge amount 999999999.99", "999999999.99" in amts)
        ibans = {e.text for e in root.iter(f"{{{ns['p']}}}IBAN")}
        check("SEPA: decrypted IBANs present",
              {"DE89370400440532013000", "ES9121000418450200051332", "FR1420041010050500013M02606"} <= ibans,
              str(ibans))
        check("SEPA: paid from the EUR nostro, at the correspondent", "DE02120300000000202051" in ibans
              and "<BICFI>MOCKUS33XXX</BICFI>" in text and not any(n in text for n in ISSUED.values()))
        names = [e.text for e in root.iter(f"{{{ns['p']}}}Nm")]
        check("SEPA: names transliterated to the SEPA character set",
              "Jurgen Muller" in names and "Cafe Lumiere" in names and "Espana SL" in names, str(names))
    except ET.ParseError as e:
        check("SEPA: parses as XML", False, str(e))

    s, q = write_file("check")
    path, text = outbox_file(outbox, "check", int(q["written"])) if "written" in q else (None, "")
    rows = list(csv.DictReader(io.StringIO(text or "")))
    chk = I["check"][0]
    row = next((r for r in rows if r["check_number"] == str(chk["id"])), {})
    check("Check: a check file, one row per check", s == 303 and path and path.endswith(".csv.sealed")
          and len(rows) == len(I["check"]), f"{q} {len(rows)} rows")
    check("Check: made out to the biller and mailed to its address, the customer number as the memo",
          row.get("payee_name") == "Water Co" and row.get("address_line1") == "8 Reservoir Rd"
          and row.get("city") == "Lakeview" and row.get("state") == "OR" and row.get("postal_code") == "97630"
          and row.get("amount") == "60.50" and row.get("currency") == "USD" and row.get("memo") == "W998877"
          and row.get("debtor_ref") == R["Jane Doe"], str(row))
    check("Check: no account number of the payer's (the Bank writes it) nor anyone else's",
          ISSUED.get("jane doe") and not any(n in text for n in ISSUED.values()), "")
    s, ins, _, _ = broker("GET", f"/v1/transactions/{chk['id']}")
    check("Check: the payment is submitted, waiting for someone to record the result",
          ins.get("status") == "submitted" and ins.get("rail") == "check", str(ins)[:160])
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview")
    check("... and the Settlement overview offers to record it",
          any(a["id"] == str(chk["id"]) and a["file_written"] for a in js["awaiting"]), str(s))
    s, js, _, _ = req(P["settlement"], "POST", f"/api/results/{chk['id']}", body={"status": "completed"})
    s2, ins, _, _ = broker("GET", f"/v1/transactions/{chk['id']}")
    check("... recorded there as cashed: completed", s == 200 and ins.get("status") == "completed",
          f"{s} {js} {ins.get('status')}")

    start("Settlement app: a batch's page")
    s, js, text, _ = broker("GET", f"/settlement/batches/{ach_batch}", auth=True, user=None)
    ids = [e["instruction"]["id"] for e in js.get("entries", [])] if s == 200 else []
    check("the Broker gives the Settlement app one batch with its entries, by id",
          s == 200 and js["batch"]["id"] == ach_batch and js["batch"]["file_name"] and ids == sorted(ids)
          and len(ids) == js["batch"]["instruction_count"], f"{s} {text[:200]}")
    check("... each party named and masked, nothing sealed", s == 200 and all(
        e["debtor"].startswith(e["instruction"]["debtor_account"]) and " · " in e["creditor"]
        for e in js["entries"]) and "sealed" not in text and not any(n in text for n in PLAIN), text[:200])
    s, _, _, _ = broker("GET", f"/settlement/batches/{ach_batch}")
    check("... and only to it: a web app's token is refused", s in (401, 403), str(s))
    s, _, _, _ = broker("GET", "/settlement/batches/999999", auth=True, user=None)
    check("... a batch that isn't there is 404", s == 404, str(s))
    s, ov, _, _ = req(P["settlement"], "GET", "/api/overview")
    check("the overview lists each batch, to open its page",
          any(b["id"] == str(ach_batch) for b in ov["batches"]), str(s))
    s, bj, page, _ = req(P["settlement"], "GET", f"/api/batches/{ach_batch}")
    check("the batch page: its rail, file and hash, and every entry, masked",
          s == 200 and bj["batch"]["id"] == str(ach_batch) and bj["batch"]["file_name"] == js["batch"]["file_name"]
          and bj["batch"]["sha"] == js["batch"]["file_sha256"] and [e["id"] for e in bj["entries"]] == [str(i) for i in ids]
          and not any(n in page for n in PLAIN), str(s))
    s, fj, _, _ = req(P["instructions"], "GET", "/api/transfers")
    check("an admin's Funds Transfer list names each filed one's batch",
          s == 200 and any(r["batch"] for r in fj["rows"]), str(s))
    s, fj, _, _ = req(P["instructions"], "GET", "/api/transfers", headers={"authorization": H.BOB_AUTH})
    check("... a user's doesn't", s == 200 and not any(r["batch"] for r in fj["rows"]), str(s))
    s, _, _, _ = req(P["settlement"], "GET", "/api/batches/999999")
    check("... one that isn't there is 404", s == 404, str(s))
    s, chk2, text, _ = instr("bill_payment", 2_025, "USD", R["Jane Doe"], chk["creditor_account"], "batch page")
    s, q = write_file("check")
    cb = int(q["written"]) if "written" in q else 0
    s, bj, _, _ = req(P["settlement"], "GET", f"/api/batches/{cb}")
    check("a check batch's page offers to record each check's result there",
          s == 200 and bj["can_record"] and any(e["id"] == str(chk2["id"]) and e["awaiting"] for e in bj["entries"]),
          str(s))
    s, js, _, _ = req(P["settlement"], "POST", f"/api/results/{chk2['id']}", body={"status": "failed"})
    check("... recording one says so", s == 200 and js["message"] == f"Instruction #{chk2['id']} recorded as failed.",
          f"{s} {js}")
    s, bj, _, _ = req(P["settlement"], "GET", f"/api/batches/{cb}")
    check("... and the batch shows it failed", s == 200 and any(e["id"] == str(chk2["id"]) and e["status"] == "failed"
                                                               and not e["awaiting"] for e in bj["entries"]), str(s))
    s, js, _, _ = req(P["settlement"], "POST", f"/api/results/{chk2['id']}", body={"status": "completed"})
    check("... a second result is refused (400), saying why", s == 400 and js["error"] == "bad_request", f"{s} {js}")

    start("Settlement app: CSV formula injection")
    # The check file is the CSV one: a biller's name (anyone may add one) and the payer's
    # reference are free text in it.
    def check_rows(*ids):
        s, q = write_file("check")
        path, text = outbox_file(outbox, "check", int(q["written"])) if "written" in q else (None, "")
        rows = {r["check_number"]: r for r in csv.DictReader(io.StringIO(text or ""))}
        return [rows.get(str(i), {}) for i in ids]

    s, evil, text, _ = add_biller("=HYPERLINK(\"http://x\")", "other", addr("1 Formula St"))
    check("a biller may be named like a formula", s == 201, f"{s} {text[:120]}")
    s, evil_bill, _, _ = open_bill(evil["id"], "EVILFORMULA1")
    PLAIN.add("EVILFORMULA1")
    s, js, _, _ = instr("bill_payment", 50, "USD", R["Jane Doe"], evil_bill["account_ref"], "+cmd|' /C calc'!A0")
    row, = check_rows(js["id"])
    check("cells starting with = or + are neutralised",
          row.get("payee_name", "").startswith("'=") and row.get("reference", "").startswith("'+"),
          f"{row.get('payee_name')!r} {row.get('reference')!r}")

    # The less obvious ways in: leading spaces, a full-width "=" or "@", a leading minus.
    def neutral(cell):
        return cell.startswith("'") or not (cell[:1].isspace() or cell.lstrip()[:1] in "=+-@＝＋－＠")
    s, sly, _, _ = add_biller("－1+1 Services", "other", addr("2 Formula St"))
    s, sly_bill, _, _ = open_bill(sly["id"], "SLYFORMULA2")
    PLAIN.add("SLYFORMULA2")
    ids = [instr("bill_payment", 51, "USD", R["Jane Doe"], sly_bill["account_ref"], ref)[1]["id"]
           for ref in ("  @SUM(A1)", "＝SUM(A1)")]
    rows = check_rows(*ids)
    check("full-width signs and leading spaces are neutralised too",
          len(rows) == 2 and all(r and neutral(r["payee_name"]) and neutral(r["reference"]) for r in rows),
          str([(r.get("payee_name"), r.get("reference")) for r in rows]))

    start("Settlement app: tampered and mismatched keys")
    # Copy one account's sealed number onto another: it must not open (bound to the ref).
    s, t1, _, _ = open_ext("Tamper Target", {"kind": "us_bank", "routing_number": "021000021",
                                             "account_number": "5105105105", "account_type": "checking"})
    PLAIN.add("5105105105")
    untampered = psql(f"SELECT encode(number_sealed, 'hex') FROM external_accounts "
                      f"WHERE account_ref='{t1['account_ref']}'")
    psql(f"UPDATE external_accounts SET number_sealed=(SELECT number_sealed FROM external_accounts "
         f"WHERE account_ref='{R['Pat Payee']}') WHERE account_ref='{t1['account_ref']}'")
    s, tj, _, _ = instr("transfer", 60, "USD", t1["account_ref"], R["Jane Doe"], "tampered")
    s, q = write_file("ach")
    # Its binding no longer checks, so the Broker leaves it out before the Settlement app
    # even tries to open it (were it handed over, the seal wouldn't open either: it's
    # bound to its reference).
    check("a sealed number moved to another account: the claim leaves its instruction out (binding)",
          "written" not in q and "failed" not in q and q.get("skipped") == "1", str(q))
    s, ins, _, _ = broker("GET", f"/v1/transactions/{tj['id']}")
    check("its instruction is still pending", ins["status"] == "pending")
    s, js, _, _ = req(P["wrongkey"], "GET", "/api/overview")
    check("app with the wrong private key warns on its page",
          s == 200 and "seals account numbers with key" in (js["key_mismatch"] or ""), f"{s} {js and js['key_mismatch']}")
    s, q = write_file("ach", port=P["wrongkey"])
    check("wrong-key app can't write a file", "written" not in q, str(q))
    s, ins, _, _ = broker("GET", f"/v1/transactions/{tj['id']}")
    check("instruction still pending after the wrong-key attempt", ins["status"] == "pending")
    check("wrong-key outbox stays empty (but for its id)",
          not any([f for f in files if f != "outbox-id"] for _, _, files in os.walk(os.path.join(H.WORK, "outbox-wrong"))))
    set_status(tj["id"], "cancelled")
    # Put the number back: a key rotation would stop at one no one can open.
    psql(f"UPDATE external_accounts SET number_sealed=decode('{untampered}', 'hex') "
         f"WHERE account_ref='{t1['account_ref']}'")
    check("the Settlement app had nothing to re-seal on a fresh database",
          "re-sealed" not in open(os.path.join(H.WORK, "settlement.log"), encoding="utf-8", errors="replace").read())

    start("Instructions: lifecycle after settlement")
    # Payments abroad are answered by the correspondent (see correspondent_tests).
    sub = [i for i in broker("GET", "/v1/transactions?status=submitted&limit=200")[1]
           if i["rail"] not in ("bacs", "sepa", "wire")]
    check("everything settled is submitted", len(sub) >= 8, str(len(sub)))
    for n, i in enumerate(sub):
        want = "failed" if n % 3 == 0 else "completed"
        s, js, _, _ = set_status(i["id"], want)
        if s != 200:
            check(f"submitted -> {want} (#{i['id']})", False, str(s))
            break
    else:
        check("submitted -> completed / failed for every settled instruction", True)
    s, _, _, _ = set_status(sub[0]["id"], "completed")
    check("failed -> completed refused (409)", s == 409)
    s, _, _, _ = set_status(sub[1]["id"], "cancelled")
    check("completed -> cancelled refused (409)", s == 409)
