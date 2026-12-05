"""Regression area "stuck-batches": stuck_batch_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def stuck_batch_tests(R):
    """A batch claimed by an outbox that's gone for good: an admin finishes it by hand on
    the Settlement batch page (released, or marked written), never by guessing abroad."""
    start("Settlement: finishing another outbox's batch by hand")
    gone = "O-00000000deadbeef"   # no Settlement app has this outbox

    def claim(rail, iid, stale=True):
        s, js, text, _ = broker("POST", "/settlement/batches", {"rail": rail, "outbox": gone}, auth=True)
        b = (js or {}).get("batch") or {}
        ok = s == 201 and [it["instruction"]["id"] for it in js.get("items", [])] == [iid]
        if ok and stale:
            psql(f"UPDATE settlement_batches SET updated_at = now() - interval '11 minutes' WHERE id = {b['id']}")
        return ok, b, f"{s} {text[:200]}"

    page = lambda bid: req(P["settlement"], "GET", f"/api/batches/{bid}")
    finish = lambda bid, **body: req(P["settlement"], "POST", f"/api/batches/{bid}/finish", body=body)

    # At home: checks, a rail nothing else is waiting on here (each claim takes only ours).
    s, sb, _, _ = add_biller("Stuck Check Co", "other", addr("4 Stall St", "Salem", "OR", "97301"))
    s, bill, _, _ = open_bill(sb["id"], "STUCK0042")
    PLAIN.add("STUCK0042")
    s, p1, text, _ = instr("bill_payment", 444, "USD", R["Jane Doe"], bill.get("account_ref"), "stuck, at home")
    ok, b1, why = claim("check", p1.get("id"))
    check("(a check batch claimed by an outbox that's gone, backdated)", ok, why)
    if not ok:
        return
    s, js, _, _ = page(b1["id"])
    f = js.get("finish") or {}
    check("its page offers release or written, once you've checked whether the file was sent",
          s == 200 and f.get("claimed_by") == gone and f.get("can_release") and f.get("can_write")
          and f.get("needs_confirm") and "isn't this app's" in f.get("note", ""), f"{s} {f}")
    s, js, text, _ = finish(b1["id"], action="release", reason="its pod is gone")
    check("... not without that check (400)", s == 400 and "Confirm you checked" in text, f"{s} {text[:160]}")
    s, js, text, _ = finish(b1["id"], action="release", reason="  ", confirmed=True)
    check("... nor without a reason", s == 400 and "Say why" in text, f"{s} {text[:160]}")
    s, js, text, _ = broker("POST", f"/settlement/batches/{b1['id']}/finish",
                            {"action": "release", "claimed_by": gone, "reason": "x"}, auth=True, user="bob")
    check("the Broker lets only an admin finish one by hand (bob: 403)", s == 403, f"{s} {text[:160]}")
    s, js, text, _ = finish(b1["id"], action="release", reason="its pod is gone", confirmed=True)
    check("alice releases it", s == 200 and "released by hand" in js.get("message", ""), f"{s} {text[:160]}")
    row = psql(f"SELECT status || '|' || by_hand || '|' || error FROM settlement_batches WHERE id = {b1['id']}")
    check("... released, by hand, with her reason", row == "released|true|released by hand: its pod is gone", row)
    s, ins, _, _ = broker("GET", f"/v1/transactions/{p1['id']}")
    check("... and its payment is pending again", ins.get("status") == "pending", str(ins.get("status")))
    audit = psql("SELECT actor || '|' || detail FROM audit_log WHERE action = 'settlement.finish_by_hand' "
                 f"AND target = 'batch {b1['id']}'")
    check("... in one audit row, as alice's, naming the outbox and why",
          audit.startswith("alice|released, 1 instructions back to pending, for outbox " + gone)
          and audit.endswith("its pod is gone"), audit)
    s, js, _, _ = page(b1["id"])
    check("... and its page offers nothing more", s == 200 and js.get("finish") is None, str(js.get("finish")))

    # Marked written: it was sent, so the bank's answers are recorded as usual.
    ok, b2, why = claim("check", p1.get("id"))
    check("(claimed again by the gone outbox)", ok, why)
    if ok:
        s, js, text, _ = finish(b2["id"], action="written", reason="sent by hand on Monday", confirmed=True)
        check("alice marks one written", s == 200 and "marked written" in js.get("message", ""), f"{s} {text[:160]}")
        row = psql("SELECT status || '|' || by_hand || '|' || (file_name IS NULL) || '|' || (file_sha256 IS NULL) "
                   f"FROM settlement_batches WHERE id = {b2['id']}")
        check("... written, by hand, with no file details (no one has them)", row == "written|true|true|true", row)
        s, _, text, _ = req(P["settlement"], "POST", f"/api/results/{p1['id']}", body={"status": "completed"})
        check("... and its payment takes a bank result", s == 200, f"{s} {text[:160]}")

    # Too fresh: its outbox may still be at work.
    s, p3, _, _ = instr("bill_payment", 555, "USD", R["Jane Doe"], bill.get("account_ref"), "stuck, fresh")
    ok, b3, why = claim("check", p3.get("id"), stale=False)
    check("(another, claimed just now)", ok, why)
    if ok:
        s, js, _, _ = page(b3["id"])
        f = js.get("finish") or {}
        check("one claimed just now can't be finished yet", not f.get("can_release") and not f.get("can_write")
              and "may still be at work" in f.get("note", ""), str(f))
        s, _, text, _ = broker("POST", f"/settlement/batches/{b3['id']}/finish",
                               {"action": "release", "claimed_by": gone, "reason": "x"}, auth=True, user="alice")
        check("... and the Broker refuses it too (409)", s == 409 and "minutes" in text, f"{s} {text[:160]}")
        s, _, text, _ = broker("POST", f"/settlement/batches/{b3['id']}/finish",
                               {"action": "release", "claimed_by": "O-0000000000000001", "reason": "x"},
                               auth=True, user="alice")
        check("... as it does one naming the wrong outbox", s == 409 and "isn't claimed by" in text, f"{s} {text[:160]}")
        psql(f"UPDATE settlement_batches SET updated_at = now() - interval '11 minutes' WHERE id = {b3['id']}")
        finish(b3["id"], action="release", reason="tidy up", confirmed=True)

    # Abroad: the correspondent is asked; it never got this one, so it can only be released.
    s, p4, text, _ = fx_instr("payment", 1_234, "EUR", R["Jane Doe"], R["Belgique SA"], "stuck, abroad")
    ok, b4, why = claim("sepa", p4.get("id"))
    check("(a SEPA batch claimed by the gone outbox)", ok, why)
    if ok:
        s, js, _, _ = page(b4["id"])
        f = js.get("finish") or {}
        check("abroad, the correspondent never got its file: release only, no tick needed",
              f.get("can_release") and not f.get("can_write") and not f.get("needs_confirm")
              and "never got a file" in f.get("note", ""), str(f))
        s, _, text, _ = finish(b4["id"], action="written", reason="I think it went")
        check("... so it can't be marked written (400)", s == 400 and "can't be marked written" in text,
              f"{s} {text[:160]}")
        s, _, text, _ = broker("POST", f"/settlement/batches/{b4['id']}/finish",
                               {"action": "written", "claimed_by": gone, "reason": "x"}, auth=True, user="alice")
        check("... and the Broker wants the correspondent's file for one abroad (400)",
              s == 400 and "goes to the correspondent" in text, f"{s} {text[:160]}")
        s, js, text, _ = finish(b4["id"], action="release", reason="never reached the correspondent")
        check("alice releases it", s == 200, f"{s} {text[:160]}")
    s, js, _, _ = req(P["correspondent"], "GET", "/files?prefix=sepa-",
                      headers={"authorization": f"Bearer {H.CORRESPONDENT_TOKEN}"})
    check("the correspondent lists its files by how their names start",
          s == 200 and js["files"] and all(x["file_name"].startswith("sepa-") for x in js["files"]), f"{s} {str(js)[:160]}")
    for iid in (p3.get("id"), p4.get("id")):
        if iid:
            set_status(iid, "cancelled")
