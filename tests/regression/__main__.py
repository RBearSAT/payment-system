"""Runs the regression: STEPS (the areas, in order, with what each needs) and main().

    python tests/regression.py [--keep] [--no-build] [--only AREAS] [--today YYYY-MM-DD]
"""
from .harness import *  # noqa: F401,F403
from . import harness as H  # noqa: F401
from .areas.access import access_tests
from .areas.api import api_tests
from .areas.audit import audit_tests
from .areas.bank import bank_tests
from .areas.base import accounts_tests, instruction_tests
from .areas.billers import biller_switch_tests
from .areas.book import book_payee_tests
from .areas.cancel_change import cancel_change_tests
from .areas.certificates import certificate_tests
from .areas.correspondent import correspondent_tests
from .areas.database import database_tests
from .areas.deposit_close import deposit_close_tests
from .areas.dormancy import dormancy_tests
from .areas.notices import notices_tests
from .areas.fingerprint_recovery import fingerprint_recovery_tests
from .areas.funding import deposit_funding_tests
from .areas.fx import fx_tests
from .areas.idempotency import idempotency_tests
from .areas.identity import identity_tests
from .areas.interest import interest_tests
from .areas.leak import leak_tests
from .areas.ledger import ledger_tests
from .areas.migration import migration_tests, past_migration_tests
from .areas.owners import owner_tests
from .areas.pace import pace_tests
from .areas.payment_dates import payment_date_tests
from .areas.products import deposit_product_tests
from .areas.recovery import recovery_tests
from .areas.request_ids import request_id_tests
from .areas.rotation import rotation_tests
from .areas.settlement import settlement_file_tests
from .areas.settlement_api import settlement_api_tests
from .areas.stuck_batches import stuck_batch_tests
from .areas.tls import tls_tests
from .areas.tokens import token_overlap_tests
from .areas.web import web_tests
from .areas.web_fx import web_fx_tests
from .areas.wrong_user import injection_tests, malformed_tests, tampering_tests, wrong_user_tests

# The areas after the accounts and instructions every one needs: (name, run, what it
# needs first). In this order; a full run runs them all.
STEPS = [
    ("owners", lambda c: owner_tests(), ()),
    ("fx", lambda c: fx_tests(c["R"]), ()),
    ("settlement", lambda c: settlement_file_tests(c["R"], c["I"], c["outbox"]), ()),
    ("book", lambda c: book_payee_tests(c["R"]), ("settlement",)),
    ("billers", lambda c: biller_switch_tests(c["R"]), ("owners",)),
    ("correspondent", lambda c: correspondent_tests(c["R"], c["I"], c["outbox"]), ("fx", "settlement")),
    ("recovery", lambda c: recovery_tests(c["R"], c["outbox"]), ("settlement",)),
    ("stuck-batches", lambda c: stuck_batch_tests(c["R"]), ("settlement", "fx")),
    ("idempotency", lambda c: idempotency_tests(c["R"]), ()),
    ("pace", lambda c: pace_tests(c["R"]), ()),
    ("migration", lambda c: (migration_tests(c["keys"], c["R"]), past_migration_tests()), ("settlement",)),
    ("settlement-api", lambda c: settlement_api_tests(c["R"]), ("settlement",)),
    ("ledger", lambda c: ledger_tests(c["R"]), ("settlement",)),
    ("deposit-close", lambda c: deposit_close_tests(c["R"]), ()),
    ("products", lambda c: deposit_product_tests(c["R"]), ()),
    ("funding", lambda c: deposit_funding_tests(c["R"]), ()),
    ("payment-dates", lambda c: payment_date_tests(c["R"]), ("fx", "settlement", "billers")),
    ("cancel-change", lambda c: cancel_change_tests(c["R"]), ("fx", "settlement", "billers")),
    ("access", lambda c: access_tests(c["R"]), ()),
    ("wrong-user", lambda c: (wrong_user_tests(c["R"]), injection_tests(c["R"]),
                             malformed_tests(c["R"]), tampering_tests(c["R"])), ()),
    ("tls", lambda c: tls_tests(), ()),
    ("database", lambda c: database_tests(c["keys"]), ()),
    ("audit", lambda c: audit_tests(c["R"]), ("settlement",)),
    ("request-ids", lambda c: request_id_tests(c["R"]), ("settlement", "correspondent")),
    ("web", lambda c: web_tests(c["R"]), ("owners", "billers", "settlement")),
    ("web-fx", lambda c: web_fx_tests(c["R"]), ("fx", "correspondent")),
    ("bank", lambda c: bank_tests(), ()),
    ("api", lambda c: api_tests(), ()),
    ("identity", lambda c: identity_tests(), ()),
    # Late: it moves the Broker's today on for a while, posting what's due by then.
    ("interest", lambda c: interest_tests(c["R"]), ()),
    # After it: it moves the Broker's today on a year, then wakes every deposit it put to sleep.
    ("dormancy", lambda c: dormancy_tests(c["R"]), ()),
    ("notices", lambda c: notices_tests(c["R"]), ()),
    # After them: it moves the Broker's today on past a CD's maturity, then wakes what went dormant.
    ("certificates", lambda c: certificate_tests(c["R"]), ()),
    ("leak", lambda c: leak_tests(c["outbox"]), ("settlement", "migration")),
    ("tokens", lambda c: token_overlap_tests(), ()),
    # Last: afterwards the other Settlement apps, which hold only the old key, can't open
    # anything.
    ("rotation", lambda c: rotation_tests(c["R"], c["outbox"]), ("settlement", "book", "billers")),
    ("fingerprint-recovery", lambda c: fingerprint_recovery_tests(c["R"]), ("settlement", "book", "billers")),
]

# CI runs the areas in shards, in parallel, each with its own stack (`--shard N`). Every
# area but "leak" is in exactly one shard (a new area must be added to one); a shard also
# runs what its areas need, and "leak" last, which scans everything that shard did. Each
# shard's areas take about 60s on CI (`time:` at the end of a run shows them).
SHARDS = [
    ("audit", "identity", "tls", "access", "database", "deposit-close", "idempotency", "pace", "notices"),
    ("owners", "settlement", "book", "billers", "migration", "products", "funding", "interest", "dormancy", "certificates", "tokens",
     "rotation", "fingerprint-recovery"),
    ("fx", "correspondent", "recovery", "stuck-batches", "settlement-api", "ledger", "payment-dates",
     "cancel-change", "request-ids", "web", "web-fx", "bank", "api", "wrong-user"),
]
EVERY_SHARD = ("leak",)


def check_shards():
    """Every area in exactly one shard, so the shards together run them all."""
    names = [n for n, _, _ in STEPS]
    placed = [a for shard in SHARDS for a in shard]
    dup = sorted({a for a in placed if placed.count(a) > 1})
    unknown = sorted(set(placed) - set(names))
    missing = [n for n in names if n not in placed and n not in EVERY_SHARD]
    if dup or unknown or missing or set(EVERY_SHARD) & set(placed):
        sys.exit(f"SHARDS in {__file__} is out of date: in more than one {dup}, unknown {unknown}, "
                 f"in none {missing}")


def main():
    ap = argparse.ArgumentParser(prog="tests/regression.py",
                                 description="End-to-end regression test for the payment system.")
    ap.add_argument("--keep", action="store_true", help="keep logs, keys and outbox files")
    ap.add_argument("--no-build", action="store_true", help="don't run cargo build first")
    ap.add_argument("--only", metavar="AREAS",
                    help="comma-separated areas to run (with what they need), e.g. billers,web; "
                         f"one of: {', '.join(n for n, _, _ in STEPS)}. The full run is what counts: "
                         "a PR runs it all")
    ap.add_argument("--today", metavar="YYYY-MM-DD", type=datetime.date.fromisoformat,
                    help="run as if the Bank's today were this day (a weekend day too), to check "
                         "the payment-date rules on a known day; needs debug builds")
    ap.add_argument("--shard", metavar="N", type=int, choices=range(1, len(SHARDS) + 1),
                    help=f"run shard N of {len(SHARDS)} (SHARDS: CI runs them in parallel; together "
                         "they run every area)")
    args = ap.parse_args()
    check_shards()
    if args.shard and args.only:
        ap.error("--shard and --only don't go together")
    if args.shard:
        args.only = ",".join(SHARDS[args.shard - 1] + EVERY_SHARD)
    if args.today:
        H.FIXED_TODAY = args.today
        os.environ["PAYSYS_TODAY"] = args.today.isoformat()
        print(f"today is fixed at {args.today} ({args.today.strftime('%A')})", flush=True)
    else:
        os.environ.pop("PAYSYS_TODAY", None)
    only = None
    if args.only:
        only = {a.strip() for a in args.only.split(",") if a.strip()}
        unknown = only - {n for n, _, _ in STEPS}
        if unknown:
            ap.error(f"unknown areas: {', '.join(sorted(unknown))}")
        # What they need, run first (in the usual order).
        # (Later areas need earlier ones; one pass from the end catches what those need.)
        for n, _, needs in reversed(STEPS):
            if n in only:
                only |= set(needs)
    if not args.no_build:
        print("building...", flush=True)
        subprocess.run(["cargo", "build", "--workspace", "--locked", "--quiet"], cwd=REPO, check=True)
    H.WORK = tempfile.mkdtemp(prefix="paysys-regression-")
    H.CERTS = os.path.join(H.WORK, "certs")
    certgen(H.CERTS)
    certgen(os.path.join(H.WORK, "other-certs"))  # a second CA, which must not be trusted
    # The CA's key is kept: the Broker's and the Ingress's certificates are issued again
    # from it before anything starts, so every test after this runs on renewed ones.
    renew = lambda folder, *names: subprocess.run(
        [os.path.join(BIN, "settlement-app" + EXE), "certgen", "renew", folder, *names],
        capture_output=True, text=True)
    ca_before = open(os.path.join(H.CERTS, "ca.crt"), encoding="utf-8").read()
    broker_before = open(os.path.join(H.CERTS, "broker.crt"), encoding="utf-8").read()
    out = renew(H.CERTS, "broker", "web")
    check("certgen keeps the CA's key, and `certgen renew` issues certificates again from it",
          os.path.exists(os.path.join(H.CERTS, "ca.key")) and out.returncode == 0
          and open(os.path.join(H.CERTS, "broker.crt"), encoding="utf-8").read() != broker_before
          and open(os.path.join(H.CERTS, "ca.crt"), encoding="utf-8").read() == ca_before, out.stderr[-200:])
    out = renew(H.CERTS, "nope")
    check("... a name it doesn't know is refused", out.returncode != 0 and "no certificate called nope" in out.stderr)
    other = os.path.join(H.WORK, "other-certs")
    shutil.copy(os.path.join(H.CERTS, "ca.key"), os.path.join(other, "ca.key"))
    out = renew(other)
    check("... and so is a ca.key that isn't ca.crt's", out.returncode != 0 and "isn't the key of" in out.stderr,
          out.stderr[-200:])
    os.remove(os.path.join(other, "ca.key"))
    out = renew(other)
    check("... and a folder from an older certgen (no ca.key)", out.returncode != 0 and "older certgen" in out.stderr,
          out.stderr[-200:])
    ca_url = urllib.parse.quote(os.path.join(H.CERTS, "ca.crt").replace(os.sep, "/"), safe="/:")
    H.ADMIN_URL = (f"postgres://payments:regress@localhost:{DB_PORT}/payments"
                 f"?sslmode=verify-full&sslrootcert={ca_url}")
    print(f"starting Postgres ({DB_CONTAINER}) on port {DB_PORT}...", flush=True)
    timings = []  # (what, seconds): where the time goes, to balance CI's shards
    started = time.monotonic()
    start_db()
    try:
        outbox, keys = boot()
        timings.append(("boot", time.monotonic() - started))
        # Every area needs the accounts and instructions these make.
        t = time.monotonic()
        A = accounts_tests()
        R, I = instruction_tests(A)
        timings.append(("base", time.monotonic() - t))
        ctx = {"R": R, "I": I, "outbox": outbox, "keys": keys}
        for name, run, _ in STEPS:
            if only is None or name in only:
                t = time.monotonic()
                run(ctx)
                timings.append((name, time.monotonic() - t))
    except Exception as e:  # report and stop, don't hang
        import traceback
        traceback.print_exc()
        check("suite ran to the end", False, repr(e))
    finally:
        for _, p, log in procs:
            p.kill()
            p.wait()
            log.close()
        subprocess.run(["docker", "stop", DB_CONTAINER], capture_output=True)
        subprocess.run(["docker", "volume", "rm", "-f", DB_VOLUME], capture_output=True)
    total = len(results)
    failed = [r for r in results if not r[2]]
    print(f"\n{total - len(failed)}/{total} passed")
    by = {}
    for sec, _, ok, _ in results:
        by.setdefault(sec, [0, 0])
        by[sec][0 if ok else 1] += 1
    for sec, (p, f) in by.items():
        print(f"  {sec}: {p} passed" + (f", {f} FAILED" if f else ""))
    print(f"time: {time.monotonic() - started:.0f}s; " + ", ".join(f"{n} {s:.0f}s" for n, s in timings))
    for sec, name, _, d in failed:
        print(f"FAILED [{sec}] {name}: {d}")
    if args.keep:
        with open(os.path.join(H.WORK, "results.json"), "w", encoding="utf-8") as f:
            json.dump(results, f, ensure_ascii=False, indent=1)
        print(f"logs, keys and outbox kept in {H.WORK}")
    else:
        shutil.rmtree(H.WORK, ignore_errors=True)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    main()
