"""Regression area "migration": lpsql, past_migration_tests, migration_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


FAMILIES_MIGRATION = "20261128000000_account_families.sql"


def lpsql(sql, db="legacy"):
    """psql on the legacy database, as the admin."""
    return psql_in(db, sql)


def past_migration_tests():
    """What the one-off data migrations left behind, checked on the database the suite
    ran on. (They converted bills from before the biller directory, closed external cards
    when cards became bills, and opened the ledger with balances; the cluster has run
    them, and a new database has nothing for them to convert, so their rules are what's
    left to keep.)"""
    start("Migration: what past migrations leave in force")
    want = {
        "billing_accounts_open_has_biller": "an open bill always has a biller",
        "external_accounts_cards_closed": "an external card is never open",
        "billers_private_until_electronic": "a biller is private exactly while it has no bank details",
        "fx_fee_with_fx": "a payment abroad always records its fee",
        "billers_merged_retired": "only a retired biller was merged into another",
        "entry_instruction": "a ledger entry for a payment names it",
    }
    have = set(psql("SELECT conname FROM pg_constraint").split())
    for name, rule in want.items():
        check(f"{rule} ({name})", name in have)
    trig = psql("SELECT count(*) FROM pg_trigger WHERE tgname = 'ledger_lines_balance'")
    check("every ledger entry must balance (ledger_lines_balance)", trig == "1", trig)
    off = psql("SELECT count(*) FROM (SELECT entry_id, currency FROM ledger_lines GROUP BY entry_id, currency "
               "HAVING sum(amount_minor) <> 0) x")
    check("... and every entry the suite posted does", off == "0", off)
    try:
        psql("UPDATE external_accounts SET status = 'active' WHERE kind = 'card'")
        n = psql("SELECT count(*) FROM external_accounts WHERE kind = 'card' AND status <> 'closed'")
        check("... the rules hold on the data too: no open external card", n == "0", n)
    except RuntimeError as e:
        check("... the rules hold on the data too: reopening a card is refused", "cards_closed" in str(e), str(e)[:160])
    n = psql("SELECT count(*) FROM billing_accounts WHERE biller_id IS NULL AND status <> 'closed'")
    check("... and no open bill without a biller", n == "0", n)


def migration_tests(keys, R):
    """A database from before the account families: its accounts become EXT-, keep their
    instructions, and the Settlement app re-seals their numbers under the new references."""
    import hashlib
    start("Migration: old accounts become EXT-")
    psql("CREATE DATABASE legacy")
    files = sorted(f for f in os.listdir(MIGRATIONS) if f.endswith(".sql"))
    older = files[:files.index(FAMILIES_MIGRATION)]
    # The migrations as `broker migrate` applied them before this one: the same SQL, and
    # sqlx's bookkeeping (a SHA-384 of each file), so only the new one is left to run.
    psql_in("legacy", stdin="""CREATE TABLE _sqlx_migrations (
        version BIGINT PRIMARY KEY, description TEXT NOT NULL,
        installed_on TIMESTAMPTZ NOT NULL DEFAULT now(), success BOOLEAN NOT NULL,
        checksum BYTEA NOT NULL, execution_time BIGINT NOT NULL);""")
    for f in older:
        sql = open(os.path.join(MIGRATIONS, f), "rb").read()
        psql_in("legacy", stdin=sql.decode("utf-8"))
        version, desc = f[:-4].split("_", 1)
        lpsql(f"INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) "
              f"VALUES ({version}, '{desc.replace('_', ' ')}', true, "
              f"'\\x{hashlib.sha384(sql).hexdigest()}', 1)")
    # Old accounts, ACC- under the old scheme. Their seals are real ones (bound to these
    # references) taken from the Bank's own accounts in the main database, so the
    # Settlement app can open them; the numbers they hold are known from the ACH file.
    lpsql("SELECT setval('account_ref_seq', 5000)")
    old = {}
    for name, kind, src in (("Legacy Lou", "us_bank", "Jane Doe"), ("Legacy Liz", "us_bank", "Sam Saver"),
                            ("Legacy Uma", "uk_bank", "Carla Card")):
        ref = R[src]
        seal = psql(f"SELECT encode(number_sealed, 'hex') FROM bank_accounts WHERE account_ref = '{ref}'")
        cols = ("routing_number, account_type", "'021000021', 'checking'") if kind == "us_bank" else \
            ("sort_code", "'123456'")
        lpsql(f"INSERT INTO accounts (account_ref, name, currency, kind, {cols[0]}, number_sealed, number_masked, "
              f"fingerprint) VALUES ('{ref}', '{name}', '{'USD' if kind == 'us_bank' else 'GBP'}', '{kind}', "
              f"{cols[1]}, decode('{seal}', 'hex'), 'XXXXXX0000', decode(repeat('{len(old):02x}', 32), 'hex'))")
        old[name] = (ref, "EXT-" + ref[4:], seal)
    lou, liz = old["Legacy Lou"], old["Legacy Liz"]
    lpsql(f"INSERT INTO payment_instructions (kind, amount_minor, currency, debtor_account, creditor_account, "
          f"reference, rail) VALUES ('payment', 1234, 'USD', '{lou[0]}', '{liz[0]}', 'legacy pending', 'ach')")
    legacy_url = H.ADMIN_URL.replace("/payments?", "/legacy?")
    out = broker_migrate(H.BROKER_DB_PASSWORD, url=legacy_url)
    check("`broker migrate` on a database with accounts but no owner for them is refused, saying "
          "EXISTING_DATA_OWNER is needed", out.returncode != 0 and "EXISTING_DATA_OWNER" in out.stderr + out.stdout,
          (out.stdout + out.stderr)[-300:])
    out = broker_migrate(H.BROKER_DB_PASSWORD, url=legacy_url, owner="not a name!")
    check("... and an owner that isn't a user name is refused", out.returncode != 0
          and "EXISTING_DATA_OWNER" in out.stderr + out.stdout, (out.stdout + out.stderr)[-300:])
    out = broker_migrate(H.BROKER_DB_PASSWORD, url=legacy_url, owner="regress-bot")
    check("`broker migrate` applies the account families and owners to an older database",
          out.returncode == 0, (out.stdout + out.stderr)[-400:])
    if out.returncode != 0:
        return
    check("... every old account now belongs to EXISTING_DATA_OWNER (regress-bot)",
          lpsql("SELECT string_agg(DISTINCT owner, ',') FROM external_accounts") == "regress-bot")
    check("... and so does the old instruction, which the audit log has no record of",
          lpsql("SELECT string_agg(DISTINCT submitted_by, ',') FROM payment_instructions") == "regress-bot")
    check("... the old accounts table is gone", lpsql("SELECT to_regclass('accounts') IS NULL") == "t")
    rows = lpsql("SELECT account_ref || '|' || kind || '|' || coalesce(scheme, '') || '|' || sealed_ref "
                 "FROM external_accounts ORDER BY id").splitlines()
    check("... each account is now EXT-, same number, still sealed under its old reference",
          rows == [f"{lou[1]}|us_bank||{lou[0]}", f"{liz[1]}|us_bank||{liz[0]}",
                   f"{old['Legacy Uma'][1]}|foreign_bank|bacs|{old['Legacy Uma'][0]}"], str(rows))
    ins = lpsql("SELECT debtor_account || '|' || creditor_account || '|' || status FROM payment_instructions")
    check("... and its instructions point at the new references", ins == f"{lou[1]}|{liz[1]}|pending", ins)
    check("... and no ACC- account is left behind",
          lpsql("SELECT count(*) FROM account_refs WHERE family <> 'external'") == "0")

    start("Migration: re-sealing under the new references")
    burl = f"https://127.0.0.1:{P['broker2']}"
    legacy_db = H.DB_URL.replace("/payments?", "/legacy?")
    tls = dict(TLS_CERT=os.path.join(H.CERTS, "broker.crt"), TLS_KEY=os.path.join(H.CERTS, "broker.key"))
    launch("broker2", "broker", dict(DATABASE_URL=legacy_db, PORT=str(P["broker2"]), **tls,
                                     SEAL_PUBLIC_KEY=keys["SEAL_PUBLIC_KEY"], FINGERPRINT_KEY=keys["FINGERPRINT_KEY"],
                                     SETTLEMENT_TOKEN=H.TOKEN, **H.broker_token_env(),
                                     IDENTITY_PUBLIC_KEY=H.IKEYS["IDENTITY_PUBLIC_KEY"]))
    check("a Broker starts on the migrated database", wait_up(P["broker2"]))
    s, js, _, _ = broker("GET", "/settlement/reseal", auth=True, port=P["broker2"])
    check("it lists the three numbers waiting to be re-sealed (Settlement token)",
          s == 200 and len(js["items"]) == 3, f"{s} {str(js)[:200]}")
    s, _, _, _ = broker("GET", "/settlement/reseal", port=P["broker2"])
    check("... and only to the Settlement app (403)", s == 403, str(s))
    outbox2 = os.path.join(H.WORK, "outbox-legacy")
    os.makedirs(outbox2, exist_ok=True)
    launch("settlement2", "settlement-app", dict(
        BROKER_URL=burl, PORT=str(P["settlement2"]), SEAL_PRIVATE_KEY=keys["SEAL_PRIVATE_KEY"],
        SETTLEMENT_TOKEN=H.TOKEN, OUTBOX_DIR=outbox2, BROKER_CA=os.path.join(H.CERTS, "ca.crt"),
        RECOVER_STALE_MINUTES="0",
        IDENTITY_URL=f"http://127.0.0.1:{P['identity']}", SESSION_CHECK_TOKEN=H.IKEYS["SESSION_CHECK_TOKEN"]))
    check("its Settlement app starts", wait_up(P["settlement2"]))
    for _ in range(30):
        if lpsql("SELECT count(*) FROM external_accounts WHERE sealed_ref <> account_ref") == "0":
            break
        time.sleep(1)
    rows = lpsql("SELECT account_ref || '|' || sealed_ref || '|' || encode(number_sealed, 'hex') "
                 "FROM external_accounts ORDER BY id").splitlines()
    check("the Settlement app re-seals every number under its EXT- reference, at start-up",
          [r.split("|")[:2] for r in rows] == [[o[1], o[1]] for o in old.values()]
          and all(r.split("|")[2] != o[2] for r, o in zip(rows, old.values())), str([r[:40] for r in rows]))
    log = wait_log("settlement2", "re-sealed account numbers", "count=3")
    check("... and logs how many", "re-sealed account numbers" in log and "count=3" in log, log[-300:])
    s, js, _, _ = broker("GET", "/settlement/reseal", auth=True, port=P["broker2"])
    check("... leaving none waiting", s == 200 and js["items"] == [], str(js)[:120])
    s, _, text, _ = broker("POST", "/settlement/reseal", {"items": [{"account_ref": lou[1], "sealed_ref": lou[0],
                                                                      "number_sealed": "AAAA"}]},
                           auth=True, port=P["broker2"])
    check("a re-seal that no longer matches is refused (nothing changes)", s in (400, 409)
          and lpsql(f"SELECT sealed_ref FROM external_accounts WHERE account_ref = '{lou[1]}'") == lou[1],
          f"{s} {text[:160]}")

    # The new seal opens: pay the old account from a new ACC- account, and write the file.
    s, acc, text, _ = open_bank("Legacy Bank", {"kind": "deposit", "account_type": "checking"}, port=P["broker2"])
    check("a new Bank account opens on the migrated database, numbered after the old ones",
          s == 201 and int(acc["account_ref"][4:]) > 5000, f"{s} {text[:160]}")
    s, pay, text, _ = instr("payment", 4321, "USD", acc["account_ref"], lou[1], "to a migrated account",
                            port=P["broker2"])
    check("... and pays a migrated account by ACH", s == 201 and pay["rail"] == "ach", f"{s} {text[:160]}")
    s, q = write_file("ach", port=P["settlement2"])
    check("the ACH file is written; the old EXT -> EXT instruction is left out (the Bank no longer moves "
          "money between two outside accounts)", "written" in q and q.get("skipped") == "1", str(q))
    if "written" in q:
        _, text = outbox_file(outbox2, "ach", int(q["written"]))
        lou_entry = [e for e in nacha_entries(text) if e[1] == "021000021"]
        want = ISSUED.get("jane doe")
        check("... and the migrated account's number opened from its new seal",
              want and len(lou_entry) == 1 and lou_entry[0][2] == want and lou_entry[0][3] == 4321,
              str([(e[1], e[3]) for e in lou_entry]))
    s, js, _, _ = broker("GET", "/v1/transactions?status=pending", port=P["broker2"])
    left = [i for i in js if i["reference"] == "legacy pending"] if s == 200 else []
    check("the old instruction is still pending: dated the day it was made, so it's being sent "
          "(no cancel, 409)",
          len(left) == 1 and broker("POST", f"/v1/payments/{left[0]['id']}/cancel", port=P["broker2"])[0] == 409,
          str(left))
