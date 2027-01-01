"""Regression area "database": database_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def database_tests(keys):
    start("Database privileges")
    out = broker_migrate(H.BROKER_DB_PASSWORD)
    check("`broker migrate` can run again (the role is updated, nothing re-applied)",
          out.returncode == 0 and "role broker updated" in out.stdout + out.stderr, (out.stdout + out.stderr)[-200:])
    users = set(psql("SELECT DISTINCT usename FROM pg_stat_activity "
                     "WHERE client_addr IS NOT NULL AND datname = 'payments'").split())
    check("all the Broker's connections are the broker role", users == {"broker"}, str(users))

    def as_broker(sql):
        return subprocess.run(["docker", "exec", "-e", f"PGPASSWORD={H.BROKER_DB_PASSWORD}", DB_CONTAINER, "psql",
                               "host=127.0.0.1 user=broker dbname=payments sslmode=require",
                               "-v", "ON_ERROR_STOP=1", "-tAc", sql],
                              capture_output=True, text=True, encoding="utf-8")
    out = as_broker("SELECT rolsuper, rolcreaterole, rolcreatedb FROM pg_roles WHERE rolname = current_user")
    check("the broker role has no admin attributes", out.returncode == 0 and out.stdout.strip() == "f|f|f",
          out.stdout.strip() or out.stderr.strip())
    out = as_broker("SELECT count(*) FROM external_accounts")
    check("... and can read its tables", out.returncode == 0 and out.stdout.strip().isdigit(), out.stderr.strip())
    for label, sql in (
            ("delete rows", "DELETE FROM bank_accounts WHERE false"),
            ("delete an account reference", "DELETE FROM account_refs WHERE false"),
            ("create a table", "CREATE TABLE intruder (i int)"),
            ("change a table", "ALTER TABLE external_accounts ADD COLUMN intruder int"),
            ("drop a table", "DROP TABLE settlement_batches"),
            ("rewrite the migration history", "UPDATE _sqlx_migrations SET success = success WHERE false"),
            ("rewrite the audit log", "UPDATE audit_log SET actor = 'mallory' WHERE false"),
            ("delete from the audit log", "DELETE FROM audit_log WHERE false"),
            ("rewrite the ledger", "UPDATE ledger_lines SET amount_minor = 1 WHERE false"),
            ("rewrite a ledger entry", "UPDATE ledger_entries SET actor = 'mallory' WHERE false"),
            ("delete from the ledger", "DELETE FROM ledger_lines WHERE false"),
            ("rewrite a deposit product's terms", "UPDATE deposit_product_versions SET apy_bps = 0 WHERE false"),
            ("rename a deposit product", "UPDATE deposit_products SET name = 'x' WHERE false"),
            ("change a deposit product's kind", "UPDATE deposit_products SET kind = 'savings' WHERE false"),
            ("delete a deposit product version", "DELETE FROM deposit_product_versions WHERE false"),
            ("reopen a closed day", "UPDATE deposit_days SET accrued = 0 WHERE false"),
            ("rewrite a day's interest", "UPDATE deposit_accruals SET accrued = 0 WHERE false"),
            ("rewrite a month end", "UPDATE deposit_month_ends SET fees_minor = 0 WHERE false"),
            ("forget a closed day", "DELETE FROM deposit_days WHERE false"),
            ("change who an instruction pays", "UPDATE payment_instructions SET creditor_account = 'x' WHERE false"),
            ("change an instruction's currency", "UPDATE payment_instructions SET currency = 'x' WHERE false"),
            ("change an account's routing number", "UPDATE external_accounts SET routing_number = 'x' WHERE false"),
            ("undo the bindings backfill", "UPDATE binding_backfills SET version = 0 WHERE false"),
            ("delete a binding", "DELETE FROM party_bindings WHERE false"),
            ("read the retired users' password hashes", "SELECT password_hash FROM retired_users"),
            ("run a program on the server (COPY ... PROGRAM)", "COPY (SELECT 1) TO PROGRAM 'true'"),
            ("read a server file", "SELECT pg_read_file('/etc/passwd')"),
            ("read the password hashes", "SELECT rolpassword FROM pg_authid"),
            ("create a role", "CREATE ROLE intruder"),
            ("create a database", "CREATE DATABASE intruder")):
        out = as_broker(sql)
        check(f"the broker role can't {label}", out.returncode != 0 and (
            "permission denied" in out.stderr or "must be" in out.stderr), (out.stdout + out.stderr).strip()[:160])
    # The Broker won't run with more rights than it needs.
    e = dict(os.environ, DATABASE_URL=H.ADMIN_URL, PORT="13197", SEAL_PUBLIC_KEY=keys["SEAL_PUBLIC_KEY"],
             FINGERPRINT_KEY=keys["FINGERPRINT_KEY"], SETTLEMENT_TOKEN=H.TOKEN, **H.broker_token_env(),
             IDENTITY_PUBLIC_KEY=H.IKEYS["IDENTITY_PUBLIC_KEY"])
    out = subprocess.run([os.path.join(BIN, "broker" + EXE)], env=e, capture_output=True, text=True,
                         encoding="utf-8", timeout=60)
    check("the Broker refuses to start as the database admin",
          out.returncode != 0 and "administer" in out.stdout + out.stderr, (out.stdout + out.stderr)[-200:])
    out = broker_migrate("short/pass")
    check("`broker migrate` refuses an unsafe password",
          out.returncode != 0 and "BROKER_DB_PASSWORD" in out.stdout + out.stderr, (out.stdout + out.stderr)[-200:])

    refused = subprocess.run(["docker", "exec", DB_CONTAINER, "psql", "-w", "-U", "payments", "-d", "postgres",
                              "-tAc", "SELECT 1"], capture_output=True, text=True, encoding="utf-8")
    check("a local connection without a password is refused", refused.returncode != 0, refused.stderr[-160:])
    names = subprocess.run(["docker", "exec", DB_CONTAINER, "printenv"],
                           capture_output=True, text=True, encoding="utf-8").stdout.splitlines()
    present = [line.split("=", 1)[0] for line in names
               if line.startswith("POSTGRES_PASSWORD=") or line.startswith("BROKER_DB_PASSWORD=")]
    check("the running database has no superuser or broker password", not present, ",".join(present))
    health = subprocess.run(["docker", "exec", "-e", f"PGPASSWORD={HEALTH_PASSWORD}", DB_CONTAINER, "psql",
                             "-U", "healthcheck", "-d", "postgres", "--no-password", "-tAc", "SELECT 1"],
                            capture_output=True, text=True, encoding="utf-8")
    check("the health check can ask whether Postgres is up",
          health.returncode == 0 and health.stdout.strip() == "1", (health.stdout + health.stderr)[-160:])
    row = psql("SELECT rolsuper OR rolcreaterole OR rolcreatedb OR rolreplication OR rolbypassrls "
               "OR rolconnlimit <> 5 FROM pg_roles WHERE rolname = 'healthcheck'")
    check("the health check is not an admin, and only a few connections", row == "f", row)
    pay = subprocess.run(["docker", "exec", "-e", f"PGPASSWORD={HEALTH_PASSWORD}", DB_CONTAINER, "psql",
                          "-U", "healthcheck", "-d", "payments", "--no-password", "-tAc",
                          "SELECT count(*) FROM payment_instructions"],
                         capture_output=True, text=True, encoding="utf-8")
    check("the health check can't read payments",
          pay.returncode != 0 and "permission denied" in pay.stderr, pay.stderr[-160:])
    health_id = subprocess.run(["docker", "exec", "-e", f"PGPASSWORD={HEALTH_PASSWORD}", DB_CONTAINER, "psql",
                                "-U", "healthcheck", "-d", "identity", "--no-password", "-tAc", "SELECT 1"],
                               capture_output=True, text=True, encoding="utf-8")
    check("the health check can't open Identity's database",
          health_id.returncode != 0 and "permission denied" in health_id.stderr, health_id.stderr[-160:])
