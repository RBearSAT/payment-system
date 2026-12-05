"""Regression area "settlement-api": settlement_api_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def settlement_api_tests(R):
    start("Settlement API: authentication")
    s, _, _, _ = broker("GET", "/settlement", anon=True)
    check("no token (401)", s == 401)
    s, _, text, _ = broker("GET", "/settlement")
    check("the web apps' token isn't enough (403)", s == 403 and "Settlement app" in text, f"{s} {text[:120]}")
    s, _, _, _ = broker("GET", "/settlement", token="wrong-token-wrong-token-wrong-token")
    check("wrong token (401)", s == 401)
    s, _, _, _ = req(P["broker"], "GET", "/settlement", headers={"authorization": H.TOKEN})
    check("token without 'Bearer' (401)", s == 401)
    s, _, _, _ = broker("POST", "/settlement/batches", {"rail": "ach"}, anon=True)
    check("claim without token (401)", s == 401)
    s, _, _, _ = broker("POST", "/settlement/batches", {"rail": "ach"})
    check("claim with the web apps' token (403)", s == 403)
    s, _, text, _ = broker("POST", "/settlement/batches", {"rail": "ach"}, auth=True, user="bob")
    check("claim for someone who isn't an admin (403)", s == 403 and "only admins" in text, f"{s} {text[:120]}")
    s, _, text, _ = broker("POST", "/settlement/batches/1/release", {"error": "x"}, auth=True, user="bob")
    check("... and a release (403)", s == 403 and "only admins" in text, f"{s} {text[:120]}")
    # A check-only biller of its own: nothing else is waiting on the check rail by now.
    s, sb, _, _ = add_biller("Settlement Api Co", "other", addr("1 Api Way", "Boise", "ID", "83702"))
    s, api_bill, _, _ = open_bill(sb["id"], "SETTLEAPI42")
    PLAIN.add("SETTLEAPI42")
    api = api_bill["account_ref"]
    instr("bill_payment", 55, "USD", R["Jane Doe"], api, "pending-count")
    s, js, text, _ = broker("GET", "/settlement", auth=True)
    check("right token (200), with key id and pending counts",
          s == 200 and re.fullmatch(r"[0-9a-f]{16}", js["seal_key_id"])
          and {"rail": "check", "count": 1} in js["pending"], text[:200])
    set_status([i for i in broker("GET", "/v1/transactions?status=pending")[1] if i["reference"] == "pending-count"][0]["id"],
               "cancelled")

    start("Settlement API: batch rules")
    # Isolated checks, claimed directly through the API.
    s, a, _, _ = instr("bill_payment", 101, "USD", R["Jane Doe"], api, "api-1")
    s, b, _, _ = instr("bill_payment", 102, "USD", R["Sam Saver"], api, "api-2")
    s, js, text, _ = broker("POST", "/settlement/batches", {"rail": "check", "limit": 1}, auth=True)
    batch = js["batch"]
    check("claim with limit 1 takes one instruction (the oldest), 201", s == 201 and batch["instruction_count"] == 1
          and len(js["items"]) == 1 and js["items"][0]["instruction"]["id"] == a["id"],
          f"{s} count={batch and batch['instruction_count']} items={len(js['items'])} first={js['items'][0]['instruction']['id'] if js['items'] else None} a={a['id']}")
    item = js["items"][0]
    check("claim carries sealed numbers only (no plain text)",
          not any(p in text for p in PLAIN) and len(base64.b64decode(item["debtor"]["number_sealed"])) > 41)
    claimed_id = item["instruction"]["id"]
    s, ins, _, _ = broker("GET", f"/v1/transactions/{claimed_id}")
    check("claimed instruction is submitted, in the batch",
          ins["status"] == "submitted" and ins["batch_id"] == batch["id"])
    s, _, text, _ = set_status(claimed_id, "completed")
    check("complete while the batch is only claimed refused (409)", s == 409, text[:160])
    s, _, text, _ = set_status(claimed_id, "cancelled")
    check("cancel a submitted instruction refused (409)", s == 409, text[:160])
    bid = batch["id"]
    s, _, text, _ = broker("POST", f"/settlement/batches/{bid}/written",
                           {"file_name": "check-x.csv", "file_sha256": "nothex"}, auth=True)
    check("written with a bad hash refused (400)", s == 400, text[:120])
    s, _, text, _ = broker("POST", f"/settlement/batches/{bid}/written",
                           {"file_name": "../etc/passwd", "file_sha256": "a" * 64}, auth=True)
    check("written with a path in the file name refused (400)", s == 400, text[:120])
    s, js, text, _ = broker("POST", f"/settlement/batches/{bid}/written",
                            {"file_name": "check-api.csv", "file_sha256": "a" * 64}, auth=True)
    check("written", s == 200 and js["status"] == "written", text[:120])
    s, _, _, _ = broker("POST", f"/settlement/batches/{bid}/written",
                        {"file_name": "check-api.csv", "file_sha256": "a" * 64}, auth=True)
    check("written twice refused (409)", s == 409)
    s, _, _, _ = broker("POST", f"/settlement/batches/{bid}/release", {"error": "late"}, auth=True)
    check("release after written refused (409)", s == 409)
    s, _, text, _ = broker("POST", f"/v1/transactions/{claimed_id}/result", {"status": "completed"})
    check("a web app can't record a bank result (403)", s == 403 and "Settlement app" in text, f"{s} {text[:120]}")
    s, _, text, _ = broker("POST", f"/v1/transactions/{claimed_id}/result", {"status": "completed"}, auth=True,
                           user="regress-bot")
    check("with the Settlement token, a person who isn't an admin can't either: the Broker checks (403)",
          s == 403 and "only admins" in text, f"{s} {text[:120]}")
    s, _, text, _ = broker("POST", f"/v1/transactions/{claimed_id}/result", {"status": "completed"}, auth=True,
                           user=None)
    check("... nor the Settlement app with no one named: only a correspondent result comes unnamed (403)",
          s == 403 and "admin" in text, f"{s} {text[:120]}")
    s, _, _, _ = broker("POST", f"/v1/transactions/{claimed_id}/result", {"status": "completed"}, anon=True)
    check("nor can a caller without a token (401)", s == 401)
    s, js, _, _ = set_status(claimed_id, "completed")
    check("complete once written (Settlement token)", s == 200 and js["status"] == "completed")
    s, _, _, _ = set_status(claimed_id, "failed")
    check("completed -> failed refused (409)", s == 409)
    # The other one: claim and release.
    s, js, _, _ = broker("POST", "/settlement/batches", {"rail": "check", "limit": 1}, auth=True)
    other = js["items"][0]["instruction"]["id"]
    bid2 = js["batch"]["id"]
    s, js, _, _ = broker("POST", f"/settlement/batches/{bid2}/release", {"error": "test release"}, auth=True)
    check("release", s == 200 and js["status"] == "released")
    s, ins, _, _ = broker("GET", f"/v1/transactions/{other}")
    check("released instruction is pending again, out of the batch",
          ins["status"] == "pending" and ins["batch_id"] is None)
    s, _, _, _ = broker("POST", f"/settlement/batches/{bid2}/written",
                        {"file_name": "x.csv", "file_sha256": "a" * 64}, auth=True)
    check("written after release refused (409)", s == 409)
    s, _, _, _ = broker("POST", "/settlement/batches/999999/release", {"error": "x"}, auth=True)
    check("unknown batch (404)", s == 404)
    s, _, _, _ = broker("POST", "/settlement/batches", {"rail": "swift"}, auth=True)
    check("unknown rail (400)", s == 400)
    s, _, text, _ = broker("POST", "/settlement/batches", {"rail": "card"}, auth=True)
    check("the card rail has no file any more: cards are bills (400)",
          s == 400 and "cards are bills" in text, f"{s} {text[:120]}")
    s, _, _, _ = set_status(other, "cancelled")
    check("released instruction can be cancelled", s == 200)

    start("Bindings: what a file is made from can't be changed in the database alone")
    s, t, _, _ = instr("bill_payment", 103, "USD", R["Jane Doe"], api, "bind-1")
    tid = t["id"] if s == 201 else 0
    check("a new instruction is bound when it's made",
          psql(f"SELECT binding IS NOT NULL FROM payment_instructions WHERE id = {tid}") == "t")
    check("... and so is the bill it pays, and the account it's paid from",
          psql(f"SELECT count(*) FROM party_bindings WHERE account_ref IN ('{api}', '{R['Jane Doe']}')") == "2")
    check("everything from before bindings was bound once, at the first start",
          psql("SELECT count(*) FROM binding_backfills") == "1"
          and psql("SELECT count(*) FROM payment_instructions WHERE binding IS NULL") == "0")
    saved = psql(f"SELECT encode(binding, 'hex') FROM payment_instructions WHERE id = {tid}")

    def claim_check():
        s, js, text, _ = broker("POST", "/settlement/batches", {"rail": "check"}, auth=True)
        js = js if isinstance(js, dict) else {}
        taken = [i["instruction"]["id"] for i in js.get("items", [])]
        why = [k["reason"] for k in js.get("skipped", []) if k["instruction_id"] == tid]
        if js.get("batch"):
            broker("POST", f"/settlement/batches/{js['batch']['id']}/release", {"error": "bindings test"}, auth=True)
        return tid in taken, why

    for label, do, undo in (
            ("its amount", f"UPDATE payment_instructions SET amount_minor = 99999 WHERE id = {tid}",
             f"UPDATE payment_instructions SET amount_minor = 103 WHERE id = {tid}"),
            ("the account it's paid from", f"UPDATE payment_instructions SET debtor_account = '{R['Sam Saver']}' WHERE id = {tid}",
             f"UPDATE payment_instructions SET debtor_account = '{R['Jane Doe']}' WHERE id = {tid}"),
            ("the biller's mailing address", f"UPDATE billers SET address_line1 = '9 Thief Lane' WHERE id = {sb['id']}",
             f"UPDATE billers SET address_line1 = '1 Api Way' WHERE id = {sb['id']}"),
            ("its binding, taken away", f"UPDATE payment_instructions SET binding = NULL WHERE id = {tid}",
             f"UPDATE payment_instructions SET binding = decode('{saved}', 'hex') WHERE id = {tid}"),
            ("the bill's binding, taken away", f"UPDATE party_bindings SET binding = decode('00', 'hex') WHERE account_ref = '{api}'",
             None)):
        before = psql(f"SELECT encode(binding, 'hex') FROM party_bindings WHERE account_ref = '{api}'")
        psql(do)
        taken, why = claim_check()
        check(f"{label} changed in the database: the claim leaves it out, pending, and says why",
              not taken and why and "isn't as the Broker wrote it" in why[0]
              and psql(f"SELECT status FROM payment_instructions WHERE id = {tid}") == "pending", f"{taken} {why}")
        psql(undo or f"UPDATE party_bindings SET binding = decode('{before}', 'hex') WHERE account_ref = '{api}'")
        taken, why = claim_check()
        check("... and takes it again once it's put back", taken and not why, f"{taken} {why}")
    check("each one left out is in the audit log",
          psql(f"SELECT count(*) FROM audit_log WHERE action = 'settlement.binding_failed' "
               f"AND target = 'instruction {tid}'") == "5")
    first = psql(f"SELECT detail FROM audit_log WHERE action = 'database.change' AND target = "
                 f"'payment_instructions {tid}' AND actor = 'payments' ORDER BY id LIMIT 1")
    check("the database logs a change to who pays whom, whoever makes it (its columns; the amount "
          "and date with their values)", re.fullmatch(r"changed amount_minor \(amount_minor \d+ → \d+\)", first),
          first)
    # A change the Broker makes itself is bound again: the biller's new address.
    s, _, text, _ = broker("PATCH", f"/v1/billers/{sb['id']}", {"address": addr("2 Api Way", "Boise", "ID", "83702")},
                           user="alice")
    taken, why = claim_check()
    check("a biller changed through the Broker: its bills are bound again, and paid", s == 200 and taken and not why,
          f"{s} {text[:120]} {taken} {why}")
    # But not when it had already been changed behind its back: that stays for an admin.
    psql(f"UPDATE billers SET city = 'Elsewhere' WHERE id = {sb['id']}")
    s, _, text, _ = broker("PATCH", f"/v1/billers/{sb['id']}", {"category": "utility"}, user="alice")
    taken, why = claim_check()
    check("... but one changed in the database first isn't bound again by a later change", s == 200 and not taken and why,
          f"{s} {text[:120]} {taken} {why}")
    psql(f"UPDATE billers SET city = 'Boise' WHERE id = {sb['id']}")
    psql(f"UPDATE billers SET category = 'other' WHERE id = {sb['id']}")
    taken, why = claim_check()
    check("... until it's put back as it was", taken and not why, f"{taken} {why}")
    set_status(tid, "cancelled")

    start("Settlement API: concurrent claims")
    for n in range(6):
        fx_instr("payment", 200 + n, "EUR", R["Jane Doe"], R["Belgique SA"], f"race-{n}")
    out = []

    def go():
        out.append(broker("POST", "/settlement/batches", {"rail": "sepa"}, auth=True)[1])
    ts = [threading.Thread(target=go) for _ in range(4)]
    [t.start() for t in ts]
    [t.join() for t in ts]
    ids = [it["instruction"]["id"] for c in out for it in c["items"]]
    check("4 simultaneous claims never share an instruction", len(ids) == len(set(ids)) and ids,
          str([len(c["items"]) for c in out]))
    for c in out:
        if c["batch"]:
            broker("POST", f"/settlement/batches/{c['batch']['id']}/release", {"error": "race test"}, auth=True)
    s, js, _, _ = broker("GET", "/v1/transactions?status=submitted")
    check("after releasing, nothing is left submitted", s == 200 and js == [])
    race = [i for i in broker("GET", "/v1/transactions?status=pending&limit=200")[1] if i["reference"].startswith("race-")]
    for i in race:
        set_status(i["id"], "cancelled")
