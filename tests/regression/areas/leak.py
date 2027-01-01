"""Regression area "leak": leak_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def leak_tests(outbox):
    start("No plain numbers outside the files")
    for db, label in (("payments", "database dump has none"), ("legacy", "... nor does the migrated one's")):
        dump = subprocess.run(["docker", "exec", "-e", f"PGPASSWORD={DB_PASSWORD}", DB_CONTAINER,
                               "pg_dump", "-U", "payments", db],
                              capture_output=True, text=True, encoding="utf-8").stdout
        found = [p for p in PLAIN if p in dump]
        check(label, dump and not found, str(found))
    leaked = [p for p in PLAIN if any(p in b for b in bodies)]
    check(f"none of {len(bodies)} HTTP responses has one", not leaked, str(leaked))
    for _, _, log in procs:
        log.flush()
    logs = "".join(open(os.path.join(H.WORK, f"{n}.log"), encoding="utf-8", errors="replace").read()
                   for n, _, _ in procs)
    check("no service log has one", not [p for p in PLAIN if p in logs], str([p for p in PLAIN if p in logs]))
    paths = [os.path.join(r, f) for r, _, fs in os.walk(outbox) for f in fs if f != "outbox-id"]
    raw = [open(p, "rb").read() for p in paths]
    on_disk = [p for p in PLAIN if any(p.encode() in b for b in raw)]
    check("no outbox file on disk has one: they're all sealed",
          paths and all(p.endswith(".sealed") for p in paths) and not on_disk,
          str([os.path.basename(p) for p in paths if not p.endswith(".sealed")] + on_disk))
    files = "".join(open_sealed(p) for p in paths if p.endswith(".sealed"))
    check("... yet opened they do have them (the scan works)", "123456789" in files and "5550001" in files)
    check("no temporary files left in the outbox", not any(f.endswith(".tmp") for _, _, fs in os.walk(outbox) for f in fs))
