"""Regression area "rotation": seal_key_id, binding_key_id, rotation_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def seal_key_id(public_b64):
    return hashlib.sha256(base64.b64decode(public_b64)).digest()[:8].hex()


def binding_key_id(key_b64):
    """A binding key's id, as the Broker logs it (sealing::Binder::key_id_hex)."""
    return hmac.new(base64.b64decode(key_b64), b"payment-system/binding-key-id/v1",
                    hashlib.sha256).hexdigest()[:16]


SEALED_NUMBERS = ("SELECT number_sealed AS n FROM bank_accounts UNION ALL SELECT number_sealed FROM external_accounts "
                  "UNION ALL SELECT number_sealed FROM billing_accounts "
                  "UNION ALL SELECT number_sealed FROM billers WHERE number_sealed IS NOT NULL")


def rotation_tests(R, outbox):
    start("Key rotation: new seal, fingerprint and binding keys")
    broker_env, settle_env = LAUNCHED["broker"][1], LAUNCHED["settlement"][1]
    old_public, old_fp, old_private = (broker_env["SEAL_PUBLIC_KEY"], broker_env["FINGERPRINT_KEY"],
                                       settle_env["SEAL_PRIVATE_KEY"])
    old_binding = os.environ["BINDING_KEY"]
    old_seal_id, old_fp_id = seal_key_id(old_public), fingerprint_key_id(old_fp)
    check("before: the Broker records the fingerprint key it was started with",
          psql("SELECT active FROM fingerprint_key") == old_fp_id, old_fp_id)
    s, js, _, _ = broker("GET", "/settlement/rotation", auth=True, user=None)
    check("... and nothing waits for a rotation",
          s == 200 and js["items"] == [] and js["fingerprint_active"] == js["fingerprint_key"] == old_fp_id
          and js["seal_key"] == old_seal_id, f"{s} {str(js)[:200]}")
    s, _, _, _ = broker("GET", "/settlement/rotation")
    check("... a list only the Settlement app may have (the web apps' token: 403)", s == 403, str(s))

    # `keygen --rotate` makes the new keys and carries the current ones as *_OLD.
    out = subprocess.run([os.path.join(BIN, "settlement-app" + EXE), "keygen", "--rotate"], capture_output=True,
                         text=True, env={**os.environ, "SEAL_PRIVATE_KEY": old_private, "FINGERPRINT_KEY": old_fp})
    new = {}
    for line in out.stdout.splitlines():
        if "=" in line and not line.startswith("#"):
            k, v = line.strip().split("=", 1)
            new.setdefault(k, v)
    check("`keygen --rotate` prints new keys, with the current ones as *_OLD",
          out.returncode == 0 and new.get("SEAL_PRIVATE_KEY_OLD") == old_private
          and new.get("FINGERPRINT_KEY_OLD") == old_fp and new.get("FINGERPRINT_KEY") not in (None, old_fp)
          and new.get("SEAL_PUBLIC_KEY") not in (None, old_public)
          and new.get("BINDING_KEY_OLD") == old_binding and new.get("BINDING_KEY") not in (None, old_binding),
          out.stderr[-200:])
    out = subprocess.run([os.path.join(BIN, "settlement-app" + EXE), "keygen", "--rotate"], capture_output=True,
                         text=True, env={k: v for k, v in os.environ.items()
                                         if k not in ("SEAL_PRIVATE_KEY", "FINGERPRINT_KEY")})
    check("... and refuses without the current keys", out.returncode != 0 and "needs the current" in out.stderr,
          out.stderr[-200:])
    new_seal_id, new_fp_id = seal_key_id(new["SEAL_PUBLIC_KEY"]), fingerprint_key_id(new["FINGERPRINT_KEY"])
    new_bind_id = binding_key_id(new["BINDING_KEY"])

    old_fps = psql(f"SELECT string_agg(encode(f, 'hex'), ',') FROM ({FINGERPRINTS}) s").split(",")
    # A payee, to be added again later (a duplicate); and the book payee from earlier.
    payee = {"kind": "us_bank", "routing_number": "021000021", "account_number": "8800880088",
             "account_type": "checking"}
    s, rot_payee, _, _ = broker("POST", "/v1/external-accounts", {"name": "Rotation Payee", "details": payee})
    check("(a payee from before the rotation)", s == 201, str(s))
    sealed_before = psql(f"SELECT count(*) FROM ({SEALED_NUMBERS}) s")
    bob_dep = psql("SELECT account_ref FROM bank_accounts WHERE name = 'Bob Book'")
    sam_payee = psql("SELECT account_ref FROM external_accounts WHERE name = 'Sam at this Bank' AND status <> 'closed'")

    # A Broker given a fingerprint key that isn't the one the data uses refuses to start.
    relaunch("broker", FINGERPRINT_KEY=new["FINGERPRINT_KEY"])
    check("a Broker given a new FINGERPRINT_KEY without the old one doesn't start",
          stopped("broker") and f"made with fingerprint key {old_fp_id}" in log_of("broker"))

    # 1. The Broker: the new public key, the new fingerprint key, and the old one.
    relaunch("broker", SEAL_PUBLIC_KEY=new["SEAL_PUBLIC_KEY"], FINGERPRINT_KEY=new["FINGERPRINT_KEY"],
             FINGERPRINT_KEY_OLD=old_fp, BINDING_KEY=new["BINDING_KEY"], BINDING_KEY_OLD=old_binding)
    check("the Broker starts with the new keys and FINGERPRINT_KEY_OLD", wait_up(P["broker"]))
    # Bindings move to the new key at start-up, each one only if it checks with the old.
    not_new = psql("SELECT (SELECT count(*) FROM party_bindings "
                   f"WHERE encode(substring(binding from 1 for 8), 'hex') <> '{new_bind_id}') + "
                   "(SELECT count(*) FROM payment_instructions WHERE binding IS NOT NULL "
                   f"AND encode(substring(binding from 1 for 8), 'hex') <> '{new_bind_id}')")
    check("... and binds every account and instruction again with the new BINDING_KEY",
          not_new == "0" and "bindings made again with the new BINDING_KEY" in wait_log("broker", "bindings made again with the new BINDING_KEY")
          and "check with no key held" not in log_of("broker"), not_new)
    s, js, _, _ = broker("GET", "/settlement/rotation", auth=True, user=None)
    check("... and lists every sealed number, the fingerprints moving from the old key to the new",
          s == 200 and js["seal_key"] == new_seal_id and js["fingerprint_active"] == old_fp_id
          and js["fingerprint_key"] == new_fp_id and str(len(js["items"])) == sealed_before
          and all(i["reseal"] for i in js["items"]), f"{s} {len(js.get('items', []))} vs {sealed_before}")
    check("... and an account's identity prefixes, never its number",
          all(i["prefixes"] for i in js["items"]) and "8800880088" not in json.dumps(js))
    s, _, text, _ = broker("POST", "/v1/external-accounts", {"name": "Rotation Payee again", "details": payee})
    check("meanwhile, duplicates are still found (fingerprints still use the old key)",
          s == 409 and rot_payee["account_ref"] in text, f"{s} {text[:160]}")
    s, mid, _, _ = broker("POST", "/v1/external-accounts", {"name": "Sam mid-rotation", "details": {
        "kind": "us_bank", "routing_number": BANK_ROUTING, "account_number": ISSUED.get("sam saver", "0"),
        "account_type": "checking"}})
    s2, js, text, _ = broker("POST", "/v1/instructions", {"amount_minor": 100, "currency": "USD",
                             "debtor_account": R["Jane Doe"], "creditor_account": mid.get("account_ref"),
                             "reference": "mid-rotation"})
    check("... and a payee at this Bank added meanwhile is paid by book",
          s == 201 and s2 == 201 and js["rail"] == "book", f"{s} {s2} {text[:160]}")
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview")
    check("the Settlement page (still on the old key) says the Broker seals with the new one",
          s == 200 and js["key_mismatch"] and not js["rotation"], f"{s} {str(js)[:200]}")

    # 2. The Settlement app: the new private key and both fingerprint keys, with the old ones.
    out = subprocess.run([os.path.join(BIN, "settlement-app" + EXE)], capture_output=True, text=True, timeout=30,
                         env={**os.environ, "SEAL_PRIVATE_KEY": new["SEAL_PRIVATE_KEY"],
                              "FINGERPRINT_KEY": new["FINGERPRINT_KEY"]})
    check("a Settlement app given FINGERPRINT_KEY without FINGERPRINT_KEY_OLD doesn't start",
          out.returncode != 0 and "FINGERPRINT_KEY_OLD" in out.stderr, out.stderr[-200:])
    relaunch("settlement", SEAL_PRIVATE_KEY=new["SEAL_PRIVATE_KEY"], SEAL_PRIVATE_KEY_OLD=old_private,
             FINGERPRINT_KEY=new["FINGERPRINT_KEY"], FINGERPRINT_KEY_OLD=old_fp,
             BINDING_KEY=new["BINDING_KEY"], BINDING_KEY_OLD=old_binding)
    check("the Settlement app starts with the new keys and the old ones", wait_up(P["settlement"]))
    done = False
    for _ in range(60):
        s, js, _, _ = broker("GET", "/settlement/rotation", auth=True, user=None)
        if s == 200 and not js["items"] and js["fingerprint_active"] == js["fingerprint_key"]:
            done = True
            break
        time.sleep(0.5)
    check("it moves everything to the new keys by itself, at start-up", done,
          " | ".join(l for l in log_of("settlement").splitlines() if "rotation" in l)[-1500:])
    check("... the stored fingerprints now use the new key",
          psql("SELECT active FROM fingerprint_key") == new_fp_id)
    left = psql(f"SELECT count(*) FROM ({SEALED_NUMBERS}) s "
                f"WHERE encode(substring(n from 2 for 8), 'hex') <> '{new_seal_id}'")
    check("... every sealed number is sealed with the new key", left == "0", left)
    still = psql(f"SELECT count(*) FROM ({FINGERPRINTS}) s WHERE encode(f, 'hex') = ANY('{{{','.join(old_fps)}}}')")
    check("... and no fingerprint is one made with the old key", still == "0", still)
    check("... in one audit row, as the Settlement app's",
          psql("SELECT count(*) FROM audit_log WHERE action = 'keys.rotate' AND actor = 'settlement-app' "
               f"AND detail LIKE '%sealed with key {new_seal_id}%' AND detail LIKE '%from key {old_fp_id} to {new_fp_id}%'")
          == "1")
    check("... and logged", "key rotation: moved to the current keys" in wait_log("settlement", "key rotation: moved to the current keys"))
    s, _, text, _ = broker("POST", "/v1/external-accounts", {"name": "Rotation Payee again", "details": payee})
    check("after it, the same payee is still a duplicate", s == 409 and rot_payee["account_ref"] in text,
          f"{s} {text[:160]}")
    for name, debtor, creditor, user in (("from before", bob_dep, sam_payee, "bob"),
                                         ("added meanwhile", R["Jane Doe"], mid.get("account_ref"), "regress-bot")):
        s, js, text, _ = broker("POST", "/v1/instructions", {"amount_minor": 100, "currency": "USD",
                                "debtor_account": debtor, "creditor_account": creditor,
                                "reference": "after rotation"}, user=user)
        check(f"... and a payee at this Bank {name} is still paid by book", s == 201 and js["rail"] == "book",
              f"{s} {text[:160]}")
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview")
    check("the Settlement page says it's finished and the old keys may go",
          s == 200 and not js["key_mismatch"] and "finished" in (js["rotation"] or ""), f"{s} {str(js)[:200]}")

    # The outbox's files: sealed again with the new key when it's tidied (at start-up).
    files = [os.path.join(d, f) for d, _, fs in os.walk(outbox) for f in fs if f.endswith(".sealed")]
    H.SEAL_PRIVATE_KEY = new["SEAL_PRIVATE_KEY"]
    opened = []
    for f in files:
        try:
            open_sealed(f)
            opened.append(f)
        except RuntimeError:
            pass
    check(f"every file in the outbox ({len(files)}) opens with the new key alone",
          files and len(opened) == len(files), f"{len(opened)} of {len(files)}")
    check("... each logged as sealed again", "sealed a file again with the current key" in wait_log("settlement", "sealed a file again with the current key"))

    # 3. The old keys go.
    relaunch("broker", FINGERPRINT_KEY_OLD=None, BINDING_KEY_OLD=None)
    check("the Broker starts without FINGERPRINT_KEY_OLD", wait_up(P["broker"]))
    relaunch("settlement", SEAL_PRIVATE_KEY_OLD=None, FINGERPRINT_KEY=None, FINGERPRINT_KEY_OLD=None,
             BINDING_KEY_OLD=None)
    check("... and the Settlement app without the old keys", wait_up(P["settlement"]))
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview")
    check("... whose page says nothing more about keys", s == 200 and not js["key_mismatch"] and not js["rotation"],
          f"{s} {str(js)[:200]}")
    s, js, _, _ = broker("POST", "/v1/payments", {"amount_minor": 1_234, "currency": "USD",
                         "debtor_account": R["Jane Doe"], "creditor_account": rot_payee["account_ref"],
                         "reference": "after rotation"})
    s2, q = write_file("ach")
    path, text = outbox_file(outbox, "ach", int(q["written"])) if q.get("written") else (None, "")
    check("an ACH file is written after the rotation, its numbers opened with the new key",
          s == 201 and s2 == 303 and "8800880088" in text, f"{s} {s2} {q}")
    check("... and its bindings checked with the new binding key alone",
          q.get("written") and "binding" not in json.dumps(q), str(q))
    # Anything launched from here on gets the new binding key, like the Broker has.
    os.environ["BINDING_KEY"] = new["BINDING_KEY"]
