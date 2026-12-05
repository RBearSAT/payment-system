"""Regression area "fingerprint-recovery": fingerprint_recovery_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def fingerprint_recovery_tests(R):
    """A fingerprint key lost for good: the Broker starts only when FINGERPRINT_KEY_LOST
    names it, and an admin's `settlement-app recover-fingerprints` makes every fingerprint
    again from the sealed numbers."""
    start("Recovering a lost fingerprint key")
    lost = LAUNCHED["broker"][1]["FINGERPRINT_KEY"]
    lost_id = fingerprint_key_id(lost)
    check("before: the stored fingerprints use the Broker's key",
          psql("SELECT active FROM fingerprint_key") == lost_id, lost_id)
    out = subprocess.run([os.path.join(BIN, "settlement-app" + EXE), "keygen"], capture_output=True, text=True)
    new = next(l.split("=", 1)[1].strip() for l in out.stdout.splitlines() if l.startswith("FINGERPRINT_KEY="))
    new_id = fingerprint_key_id(new)
    payee = {"kind": "us_bank", "routing_number": "021000021", "account_number": "7700770077",
             "account_type": "checking"}
    s, before, _, _ = broker("POST", "/v1/external-accounts", {"name": "Recovery Payee", "details": payee})
    check("(a payee from before the key was lost)", s == 201, str(s))
    old_fps = psql(f"SELECT string_agg(encode(f, 'hex'), ',') FROM ({FINGERPRINTS}) s").split(",")
    count = psql(f"SELECT count(*) FROM ({FINGERPRINTS}) s")

    relaunch("broker", FINGERPRINT_KEY=new)
    check("a Broker given another FINGERPRINT_KEY, the old one lost, doesn't start",
          stopped("broker") and f"FINGERPRINT_KEY_LOST={lost_id}" in log_of("broker"))
    relaunch("broker", FINGERPRINT_KEY_LOST="00" * 8)
    check("... nor with FINGERPRINT_KEY_LOST naming some other key", stopped("broker"))
    relaunch("broker", FINGERPRINT_KEY_LOST=lost_id)
    check("with FINGERPRINT_KEY_LOST naming the active key, it starts",
          wait_up(P["broker"]) and "the fingerprint key is lost" in wait_log("broker", "the fingerprint key is lost"))
    s, _, text, _ = broker("POST", "/v1/external-accounts", {"name": "Recovery Payee again", "details": payee})
    check("... but adds no account meanwhile (503: nothing can be checked for duplicates)",
          s == 503 and "recover-fingerprints" in text, f"{s} {text[:160]}")
    s, js, _, _ = broker("GET", "/settlement/rotation", auth=True, user=None)
    check("... and lists every fingerprint to recover, each with one identity",
          s == 200 and js["recover"] and js["fingerprint_active"] == lost_id and js["fingerprint_key"] == new_id
          and js["items"] and all(len(i["prefixes"]) == 1 for i in js["items"])
          and "7700770077" not in json.dumps(js), f"{s} {str(js)[:200]}")
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview")
    check("the Settlement page says the key is lost and how to recover",
          s == 200 and "recover-fingerprints" in (js["rotation"] or ""), f"{s} {str(js)[:200]}")
    time.sleep(1)
    check("... and the Settlement app doesn't recover them by itself",
          psql("SELECT active FROM fingerprint_key") == lost_id)

    cmd = lambda **env: subprocess.run(
        [os.path.join(BIN, "settlement-app" + EXE), "recover-fingerprints"], capture_output=True, text=True,
        timeout=60, env={k: v for k, v in {**os.environ, **LAUNCHED["settlement"][1], **env}.items() if v is not None})
    out = cmd(FINGERPRINT_KEY=None)
    check("`recover-fingerprints` needs the Broker's FINGERPRINT_KEY",
          out.returncode != 0 and "needs FINGERPRINT_KEY" in out.stderr, out.stderr[-200:])
    out = cmd(FINGERPRINT_KEY=lost)
    check("... and refuses any other", out.returncode != 0 and "give this command the Broker's" in out.stderr,
          out.stderr[-200:])
    out = cmd(FINGERPRINT_KEY=new)
    check("with it, every fingerprint is made again", out.returncode == 0 and "made again" in out.stdout,
          (out.stdout + out.stderr)[-300:])
    check("... the stored fingerprints now use the new key", psql("SELECT active FROM fingerprint_key") == new_id)
    still = psql(f"SELECT count(*) FROM ({FINGERPRINTS}) s WHERE encode(f, 'hex') = ANY('{{{','.join(old_fps)}}}')")
    check("... none is one made with the lost key, and none went missing",
          still == "0" and psql(f"SELECT count(*) FROM ({FINGERPRINTS}) s") == count, f"{still} {count}")
    check("... in one audit row (keys.recover)",
          psql("SELECT count(*) FROM audit_log WHERE action = 'keys.recover' AND actor = 'settlement-app' "
               f"AND detail LIKE '%key {lost_id} was lost%'") == "1")
    out = cmd(FINGERPRINT_KEY=new)
    check("running it again: nothing to recover", out.returncode != 0 and "nothing to recover" in out.stderr,
          out.stderr[-200:])

    relaunch("broker", FINGERPRINT_KEY_LOST=None)
    check("the Broker starts without FINGERPRINT_KEY_LOST", wait_up(P["broker"]))
    s, _, text, _ = broker("POST", "/v1/external-accounts", {"name": "Recovery Payee again", "details": payee})
    check("after it, the same payee is still a duplicate", s == 409 and before["account_ref"] in text,
          f"{s} {text[:160]}")
    bob_dep = psql("SELECT account_ref FROM bank_accounts WHERE name = 'Bob Book'")
    sam = psql("SELECT account_ref FROM external_accounts WHERE name = 'Sam at this Bank' AND status <> 'closed'")
    s, js, text, _ = broker("POST", "/v1/instructions", {"amount_minor": 100, "currency": "USD",
                            "debtor_account": bob_dep, "creditor_account": sam,
                            "reference": "after recovery"}, user="bob")
    check("... and a payee at this Bank is still paid by book", s == 201 and js["rail"] == "book",
          f"{s} {text[:160]}")
