"""Regression area "recovery": recovery_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def recovery_tests(R, outbox):
    """Batches left claimed (a crash, or an upload whose fate wasn't known) are finished by
    the Settlement app once stale. Each is claimed here through the API, as if the app had
    died, then backdated past RECOVER_MINUTES."""
    start("Settlement app: batches left claimed")
    mine = open(os.path.join(outbox, "outbox-id"), encoding="utf-8").read().strip()
    other = open(os.path.join(H.WORK, "outbox-wrongbic", "outbox-id"), encoding="utf-8").read().strip()
    check("each Settlement app's outbox has its own id", re.fullmatch(r"O-[0-9a-f]{16}", mine) is not None
          and re.fullmatch(r"O-[0-9a-f]{16}", other) is not None and mine != other, f"{mine} {other}")

    def claim_stale(rail, iid, box=mine):
        s, js, text, _ = broker("POST", "/settlement/batches", {"rail": rail, "outbox": box}, auth=True)
        b = (js or {}).get("batch") or {}
        mine = [it["instruction"]["id"] for it in (js or {}).get("items", [])]
        ok = s == 201 and b and mine == [iid]
        if ok:
            psql(f"UPDATE settlement_batches SET updated_at = now() - interval '{RECOVER_MINUTES + 1} minutes' "
                 f"WHERE id = {b['id']}")
        return ok, b, f"{s} {text[:200]}"

    def wait_batch(bid, seconds=20):
        deadline = time.time() + seconds
        while True:
            js = broker("GET", "/settlement", auth=True)[1]
            got = [b for b in js["batches"] if b["id"] == bid]
            if (got and got[0]["status"] != "claimed") or time.time() > deadline:
                return got[0] if got else {}
            time.sleep(1)

    # 1. Claimed, and no file was ever written: released, its payment pending again.
    s, p1, text, _ = fx_instr("payment", 1_111, "EUR", R["Jane Doe"], R["Belgique SA"], "claimed, no file")
    ok, b1, why = claim_stale("sepa", p1.get("id"))
    check("(a SEPA batch left claimed with no file, backdated)", ok, why)
    if ok:
        got = wait_batch(b1["id"])
        check("no file in the outbox: released", got.get("status") == "released"
              and "never written" in (got.get("error") or ""), str(got)[:300])
        check("... and its payment is pending again",
              broker("GET", f"/v1/transactions/{p1['id']}")[1]["status"] == "pending")
        set_status(p1["id"], "cancelled")

    # 2. Claimed, its file in the outbox, but the correspondent never got it: released,
    # the file taken out.
    s, p2, text, _ = fx_instr("payment", 2_222, "EUR", R["Jane Doe"], R["Belgique SA"], "claimed, never sent")
    ok, b2, why = claim_stale("sepa", p2.get("id"))
    check("(a SEPA batch left claimed, its file written but never sent)", ok, why)
    if ok:
        d = os.path.join(outbox, "sepa")
        os.makedirs(d, exist_ok=True)
        name = f"sepa-{b2['id']:06d}-unsent.xml"
        with open(os.path.join(d, name), "w", encoding="utf-8") as f:
            f.write("<Document/>")
        # A half-written file of the same batch doesn't count.
        open(os.path.join(d, f".{name}.tmp"), "w").close()
        got = wait_batch(b2["id"])
        check("the correspondent never got it: released", got.get("status") == "released"
              and "never got" in (got.get("error") or ""), str(got)[:300])
        check("... and the unsent file taken out of the outbox", not os.path.exists(os.path.join(d, name)))
        os.remove(os.path.join(d, f".{name}.tmp"))
        if broker("GET", f"/v1/transactions/{p2['id']}")[1]["status"] == "pending":
            set_status(p2["id"], "cancelled")

    # 3. Claimed, its file in the outbox, on a rail that's sent from here (checks): written,
    # with the file's own name and hash.
    s, rb, _, _ = add_biller("Recovery Check Co", "other", addr("3 Mend St", "Salem", "OR", "97301"))
    s, bill, _, _ = open_bill(rb["id"], "RECOVER77")
    PLAIN.add("RECOVER77")
    s, p3, text, _ = instr("bill_payment", 333, "USD", R["Jane Doe"], bill.get("account_ref"), "claimed, written")
    ok, b3, why = claim_stale("check", p3.get("id"))
    check("(a check batch left claimed after its file was written)", ok, why)
    if ok:
        d = os.path.join(outbox, "check")
        os.makedirs(d, exist_ok=True)
        name = f"check-{b3['id']:06d}-recovered.csv"
        contents = "check_number\n"
        with open(os.path.join(d, name), "w", encoding="utf-8", newline="") as f:
            f.write(contents)
        got = wait_batch(b3["id"])
        check("its file is in the outbox: written, with that file's name and SHA-256",
              got.get("status") == "written" and got.get("file_name") == name
              and got.get("file_sha256") == hashlib.sha256(contents.encode()).hexdigest(), str(got)[:300])
        s, _, text, _ = broker("POST", f"/v1/transactions/{p3['id']}/result",
                               {"status": "failed", "reason": "recovery test"}, auth=True, user="alice")
        check("... and its payment takes a bank result as usual", s == 200, f"{s} {text[:120]}")
        # Planted in plain text, as an older version would have left it: not the app's own.
        for f in (name, name + ".sealed"):
            if os.path.exists(os.path.join(d, f)):
                os.remove(os.path.join(d, f))
    n = psql("SELECT count(*) FROM audit_log WHERE actor = 'settlement-app' AND action LIKE 'settlement.%' "
             "AND detail LIKE '%left claimed%'")
    check("... each logged as the Settlement app's own", int(n or 0) >= 2, n)

    # 4. Claimed by another outbox: neither app may judge it from its own, so neither does.
    start("Settlement app: another outbox's batch")
    s, _, text, _ = broker("POST", "/settlement/batches", {"rail": "sepa", "outbox": "outbox-1"}, auth=True)
    check("a claim's outbox must be an outbox id (400)", s == 400 and "outbox" in text, f"{s} {text[:120]}")
    gone = "O-" + "0" * 15 + "1"
    s, p4, text, _ = fx_instr("payment", 4_444, "EUR", R["Jane Doe"], R["Belgique SA"], "claimed elsewhere")
    ok, b4, why = claim_stale("sepa", p4.get("id"), box=gone)
    check("(a SEPA batch claimed by an outbox neither app has, backdated, no file anywhere)", ok, why)
    if ok:
        check("... the batch names the outbox that claimed it", b4.get("outbox") == gone, str(b4)[:200])
        time.sleep(4)
        got = [b for b in broker("GET", "/settlement", auth=True)[1]["claimed"] if b["id"] == b4["id"]]
        check("neither Settlement app releases it, though neither has its file: it could have been sent",
              got and got[0]["status"] == "claimed", str(got)[:200])
        for label, path, body in (("released", "release", {"error": "x"}),
                                  ("marked written", "written", {"file_name": "sepa-x.xml", "file_sha256": "a" * 64,
                                                                 "correspondent_file_id": "F-1"})):
            s, _, text, _ = broker("POST", f"/settlement/batches/{b4['id']}/{path}", dict(body, outbox=mine),
                                   auth=True)
            check(f"... and the Broker refuses it {label} by another outbox (409, naming the one that claimed it)",
                  s == 409 and gone in text, f"{s} {text[:160]}")
            s, _, text, _ = broker("POST", f"/settlement/batches/{b4['id']}/{path}", body, auth=True)
            check(f"... or {label} by a caller naming no outbox (409)", s == 409 and gone in text, f"{s} {text[:120]}")
        s, js, text, _ = broker("POST", f"/settlement/batches/{b4['id']}/release",
                                {"error": "recovery test", "outbox": gone}, auth=True)
        check("with that outbox, it's released as usual", s == 200 and js["status"] == "released", f"{s} {text[:120]}")
        set_status(p4["id"], "cancelled")
