"""Regression area "request-ids": request_id_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


GOOD_ID = re.compile(r"R-[0-9a-f]{16}")


def request_id_tests(R):
    start("Request IDs: one per browser request, through every service")
    b = P["bank"]
    mark = psql("SELECT coalesce(max(id), 0) FROM audit_log")

    def transfer(port, path, ref, headers=None):
        body = {"amount": "1.25", "currency": "USD", "debtor_account": R["Jane Doe"],
                "creditor_account": R["Acme Supplies"], "reference": ref,
                "idempotency_key": str(uuid.uuid4())}
        s, js, _, _ = req(port, "POST", path, body=body, exact=port == b,
                          headers=dict({"sec-fetch-site": "same-origin"}, **(headers or {})))
        return s, (js or {}).get("id"), LAST_HEADERS.get("x-request-id", "")

    def row_id(iid):
        return psql(f"SELECT coalesce(request_id, 'NULL') FROM audit_log "
                    f"WHERE action = 'instruction.create' AND target = 'instruction {iid}'")

    # The Bank makes its own, whatever the browser says.
    s, _, _, _ = req(b, "GET", "/money/api/app", headers={"x-request-id": "R-chosen-by-the-browser"})
    rid = LAST_HEADERS.get("x-request-id", "")
    check("every answer through the Bank names its request (X-Request-Id)",
          s == 200 and GOOD_ID.fullmatch(rid), f"{s} {rid!r}")
    check("... one the Bank made, not the one the browser sent", rid != "R-chosen-by-the-browser", rid)
    req(b, "GET", "/money/api/app")
    check("... and a new one each time", LAST_HEADERS.get("x-request-id") not in ("", rid))

    # A change made through the Bank: the same ID at the component, the Broker and the log.
    s, iid, rid = transfer(b, "/money/transfers/api/transfers", "request id via bank")
    check("a transfer through the Bank is made, with its request ID", s == 200 and iid and GOOD_ID.fullmatch(rid),
          f"{s} {iid} {rid!r}")
    check("... and its audit row keeps that ID", row_id(iid) == rid, f"{row_id(iid)} vs {rid}")
    broker_log = log_of("broker")
    check("... which names the Broker's log lines for it",
          re.search(rf"request_id={re.escape(rid)}.*audit.*instruction {iid}\b", broker_log) is not None, rid)
    s, js, _, _ = req(P["money"], "GET", "/api/activity")
    mine = [r for r in (js or {}).get("rows", []) if r["target"] == f"instruction {iid}"]
    check("the Activity page shows it with the change",
          s == 200 and mine and mine[0]["request_id"] == rid, str(mine))

    # Behind the Bank, a component keeps a well-formed ID and replaces anything else.
    s, iid, got = transfer(P["instructions"], "/api/transfers", "request id kept",
                           headers={"x-request-id": "R-regress.direct_01"})
    check("a component keeps the ID the Bank sent", s == 200 and got == "R-regress.direct_01", f"{s} {got!r}")
    check("... and it reaches the audit row", row_id(iid) == "R-regress.direct_01", row_id(iid))
    for bad in ("not ok!", "short", "x" * 65, "<b>R-12345678</b>"):
        s, iid, got = transfer(P["instructions"], "/api/transfers", "request id replaced",
                               headers={"x-request-id": bad})
        check(f"an ID that isn't one ({bad[:12]!r}) is replaced with a new one",
              s == 200 and GOOD_ID.fullmatch(got) and row_id(iid) == got, f"{s} {got!r} {row_id(iid)}")
    s, _, _, _ = broker("GET", "/v1/transactions?limit=1", headers={"x-request-id": "R-straight-to-broker"})
    check("the Broker answers with the caller's ID too",
          s == 200 and LAST_HEADERS.get("x-request-id") == "R-straight-to-broker", str(LAST_HEADERS.get("x-request-id")))

    # Error pages give it as a reference to quote.
    s, _, page, _ = req(b, "GET", "/money/no-such-page")
    rid = LAST_HEADERS.get("x-request-id", "")
    check("the Bank's error page gives the request ID as a reference",
          s == 404 and GOOD_ID.fullmatch(rid) and f"Reference: <code>{rid}</code>" in page, f"{s} {rid!r}")

    # Every change made over HTTP since: an ID on each row (the column checks its form).
    n = psql(f"SELECT count(*) FROM audit_log WHERE id > {mark} AND request_id IS NULL")
    check("every audit row made by a request has its ID", n == "0", n)
    try:
        psql("INSERT INTO audit_log (actor, via, action, target, request_id) "
             "VALUES ('alice', 'web apps', 'x.test', 'nothing', 'bad id')")
        refused = False
    except RuntimeError:
        refused = True
    check("... and the database refuses one that isn't well-formed", refused)

    # The Settlement app's background rounds name theirs, so a round's calls go together.
    ids = psql("SELECT request_id FROM audit_log WHERE actor = 'settlement-app' "
               "AND request_id IS NOT NULL GROUP BY request_id ORDER BY max(id) DESC LIMIT 20").split()
    nulls = psql("SELECT count(*) FROM audit_log WHERE actor = 'settlement-app' AND request_id IS NULL")
    settlement_log = log_of("settlement")
    check("the correspondent's results (a Settlement round) are logged with the round's ID",
          ids and nulls == "0" and any(f"round{{request_id={i}}}" in settlement_log for i in ids),
          f"{ids} nulls={nulls}")
