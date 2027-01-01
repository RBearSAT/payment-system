"""Regression area "access": http_get_raw, to_sign_in, access_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def http_get_raw(port, path, headers):
    """A GET that also returns the response headers (lower-cased): (status, headers, text)."""
    c = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
    c.request("GET", path, headers=headers)
    r = c.getresponse()
    out = r.status, {k.lower(): v for k, v in r.getheaders()}, r.read().decode("utf-8", "replace")
    c.close()
    return out


def to_sign_in(s, loc):
    return s in (302, 303) and loc.startswith("/identity/sign-in?return=")


def access_tests(R):
    start("Broker: who may call what")
    for path in ("/v1/transactions", "/v1/transactions/1", "/v1/payments", "/v1/payments/1",
                 "/v1/bill-payments", "/v1/accounts", "/v1/bank-accounts", "/v1/bank-accounts/1",
                 "/v1/external-accounts", "/v1/billing-accounts/1", "/summary"):
        s, _, _, _ = broker("GET", path, anon=True)
        check(f"GET {path} without a token (401)", s == 401, str(s))
    s, _, _, _ = broker("GET", "/v1/transactions", token="x" * 44)
    check("an unknown token (401)", s == 401)
    s, _, _, _ = req(P["broker"], "GET", "/v1/transactions",
                     headers={"authorization": f"Bearer{H.INSTRUCTION_TOKEN}"})
    check("'Bearer' without a space (401)", s == 401)
    for path in ("/health", "/health/db"):
        check(f"{path} stays open", broker("GET", path, anon=True)[0] == 200)
    s, js, _, _ = broker("GET", "/status", anon=True)
    check("/status without a token (401)", s == 401, str(s))
    check("... and says nothing about the Broker", "hostname" not in str(js) and "database" not in str(js), str(js))
    s, js, _, _ = broker("GET", "/status")
    check("/status with a component token", s == 200 and js["database"]["connected"], str(s))
    s, js, _, _ = broker("GET", "/status", auth=True)
    check("/status with SETTLEMENT_TOKEN", s == 200 and js["database"]["connected"], str(s))
    s, js, _, _ = req(P["settlement"], "GET", "/status")
    check("the Settlement app's connectivity check reaches the Broker",
          s == 200 and js["broker"]["reachable"] and js["broker"]["status"]["database"]["connected"], str(js)[:200])
    s, _, _, _ = broker("POST", "/v1/external-accounts", {"name": "Nobody", "details": {"kind": "us_bank"}}, anon=True)
    check("opening an account without a token (401)", s == 401)
    s, _, _, _ = broker("POST", "/v1/bank-accounts", {"name": "Nobody", "details": {"kind": "deposit",
                                                                                    "account_type": "checking"}},
                        auth=True)
    check("the Settlement token can't open a Bank account (403)", s == 403)
    for path in ("/v1/accounts", "/v1/bank-accounts", "/v1/external-accounts", "/v1/billing-accounts"):
        s, _, _, _ = broker("GET", path, auth=True)
        check(f"the Settlement token can't list {path} (403)", s == 403)
    s, _, _, _ = broker("GET", "/summary", auth=True)
    check("the Settlement token can't read the summary (403)", s == 403)
    s, _, _, _ = broker("POST", "/v1/payments", {"amount_minor": 5, "currency": "USD",
                                                   "debtor_account": R["Jane Doe"],
                                                   "creditor_account": R["Acme Supplies"],
                                                   "reference": "as-settlement"}, auth=True)
    check("the Settlement token can't create instructions (403)", s == 403)
    s, pend, text, _ = instr("payment", 77, "USD", R["Jane Doe"], R["Acme Supplies"], "access-cancel")
    check("(a pending payment)", s == 201, f"{s} {text[:200]}")
    s, _, _, _ = broker("POST", f"/v1/payments/{pend['id']}/cancel", auth=True)
    check("the Settlement token can't cancel (403)", s == 403)
    s, js, _, _ = broker("GET", f"/v1/transactions/{pend['id']}", auth=True)
    check("but can read instructions", s == 200 and js["status"] == "pending")
    s, _, _, _ = broker("POST", f"/v1/payments/{pend['id']}/cancel", anon=True)
    check("cancel without a token (401)", s == 401)
    check("cancel with the instruction token", set_status(pend["id"], "cancelled")[0] == 200)
    s, _, _, _ = broker("POST", "/v1/payments", {"amount_minor": 5, "currency": "USD",
                                                 "debtor_account": R["Jane Doe"],
                                                 "creditor_account": R["Acme Supplies"],
                                                 "reference": "as-account"}, token=H.ACCOUNT_TOKEN)
    check("the Accounts token can't create a payment (403)", s == 403, str(s))
    s, _, _, _ = broker("POST", "/v1/bank-accounts", {"name": "Not theirs", "details": {"kind": "deposit",
                                                                                         "account_type": "checking"}},
                        token=H.INSTRUCTION_TOKEN, user="alice")
    check("the instruction token can't open a Bank account (403)", s == 403, str(s))
    s, _, _, _ = broker("GET", "/v1/accounts?limit=1", token=H.ACCOUNT_TOKEN)
    check("the Accounts token can't list every family (403)", s == 403, str(s))
    s, _, _, _ = broker("GET", "/v1/accounts?family=bank&limit=1", token=H.ACCOUNT_TOKEN)
    check("... but can list bank accounts", s == 200, str(s))
    s, _, _, _ = broker("GET", "/v1/accounts?family=external&limit=1", token=H.ACCOUNT_TOKEN)
    check("... and not external ones (403)", s == 403, str(s))
    s, _, _, _ = broker("GET", "/v1/accounts?limit=1", token=H.EXTERNAL_ACCOUNT_TOKEN)
    check("the external-accounts token can't list every family (403)", s == 403, str(s))
    s, _, _, _ = broker("GET", "/audit?limit=1", token=H.MONEY_TOKEN, user="alice")
    check("the Money token can read the audit log", s == 200, str(s))
    s, _, _, _ = broker("POST", "/v1/payments", {"amount_minor": 5, "currency": "USD",
                                                 "debtor_account": R["Jane Doe"],
                                                 "creditor_account": R["Acme Supplies"],
                                                 "reference": "as-money"}, token=H.MONEY_TOKEN)
    check("the Money token can't create a payment (403)", s == 403, str(s))
    s, _, _, _ = broker("GET", "/audit?limit=1", token=H.ACCOUNT_TOKEN, user="alice")
    check("the Accounts token can't read the audit log (403)", s == 403, str(s))

    start("Web apps: sessions")
    for app in ("money", "instructions", "disbursements", "billpay", "accounts", "external", "settlement"):
        s, _, _, loc = req(P[app], "GET", "/", anon=True)
        check(f"{app}: a page without a session goes to sign in, and back",
              s == 303 and loc == f"/identity/sign-in?return={BASES[app]}", f"{s} {loc}")
    s, _, _, loc = req(P["instructions"], "GET", "/?status=pending", anon=True)
    check("... query string included", loc == "/identity/sign-in?return=/money/transfers%3Fstatus%3Dpending", loc)
    r = http_get_raw(P["instructions"], "/money/transfers", {"authorization": H.WEB_AUTH})
    check("a name and password (HTTP Basic) no longer sign anyone in", r[0] == 303 and "www-authenticate" not in r[1],
          str(r[0]))
    s, _, _, loc = req(P["instructions"], "GET", "/", headers={"cookie": "__Host-session=" + "A" * 43})
    check("a made-up session token: sign in", to_sign_in(s, loc), f"{s} {loc}")
    wrong = basic("alice", "not-the-password-at-all")
    s, _, _, loc = req(P["instructions"], "GET", "/", headers={"authorization": wrong})
    check("a wrong password gets no session", to_sign_in(s, loc), f"{s} {loc}")
    alice_pw = credentials(H.WEB_AUTH)[1]
    for label, name in (("someone who isn't a user", "admin"), ("bob, with alice's password", "bob")):
        s, _, _, loc = req(P["instructions"], "GET", "/", headers={"authorization": basic(name, alice_pw)})
        check(f"{label} gets no session", to_sign_in(s, loc), f"{s} {loc}")
    check("bob signs in with his own password",
          req(P["instructions"], "GET", "/api/transfers", headers={"authorization": H.BOB_AUTH})[0] == 200)
    for path in ("/connectivity", "/status", "/no-such-page"):
        s, _, _, loc = req(P["accounts"], "GET", path, anon=True)
        check(f"{path} needs a session too", to_sign_in(s, loc), f"{s} {loc}")
    check("/health stays open (probes, the Bank's home page)", req(P["accounts"], "GET", "/health", anon=True)[0] == 200)
    check("the Bank's stylesheet (for sign-in and error pages) stays open",
          req(P["bank"], "GET", "/static/style.css", anon=True)[0] == 200)
    before = psql("SELECT count(*) FROM payment_instructions")
    s, js, _, loc = req(P["instructions"], "POST", "/api/transfers", anon=True,
                        body={"amount": "1.00", "currency": "USD", "debtor_account": R["Jane Doe"],
                              "creditor_account": R["Acme Supplies"], "reference": "anon"})
    check("a payment sent without a session isn't carried out (401 sign_in, not a redirect)",
          s == 401 and not loc and (js or {}).get("error") == "sign_in", f"{s} {loc}")
    check("... nothing was created", psql("SELECT count(*) FROM payment_instructions") == before)
    s, js, _, loc = req(P["settlement"], "POST", "/api/files", body={"rail": "ach"}, anon=True)
    check("writing a file without a session isn't done either", s == 401, f"{s} {loc}")
    s, _, page, loc = req(P["noident"], "GET", "/")
    check("a component that can't reach Identity refuses (503), without sending anyone round to sign in",
          s == 503 and not loc and "Can't check your sign-in" in html.unescape(page), f"{s} {loc}")

    start("Web apps: cross-site forms")
    pay = {"amount": "1.00", "currency": "USD", "debtor_account": R["Jane Doe"],
           "creditor_account": R["Acme Supplies"], "reference": "csrf"}
    before = len(broker("GET", "/v1/transactions?status=pending&limit=200")[1])
    for label, h in [("Sec-Fetch-Site: cross-site", {"sec-fetch-site": "cross-site"}),
                     ("Sec-Fetch-Site: same-site (another app)", {"sec-fetch-site": "same-site"}),
                     ("Origin of another site", {"origin": "http://evil.example"}),
                     ("Origin of another app", {"origin": f"http://127.0.0.1:{P['accounts']}"}),
                     ("Origin: null", {"origin": "null"}),
                     ("only a Referer of another site", {"referer": "http://evil.example/attack.html"}),
                     ("nothing that says where it's from", {"sec-fetch-site": None})]:
        h = dict(h, authorization=H.WEB_AUTH)
        s, _, _, _ = req(P["instructions"], "POST", "/api/transfers", body=pay, headers=h)
        check(f"{label}: refused (403)", s == 403, str(s))
    s, _, _, _ = req(P["settlement"], "POST", "/api/files", body={"rail": "ach"},
                     headers={"sec-fetch-site": "cross-site", "authorization": H.WEB_AUTH})
    check("a cross-site 'write file' is refused (403)", s == 403)
    after = len(broker("GET", "/v1/transactions?status=pending&limit=200")[1])
    check("nothing was created by the refused forms", before == after, f"{before} -> {after}")
    s, js, _, _ = req(P["instructions"], "POST", "/api/transfers",
                      body=dict(pay, reference="same-origin", idempotency_key=secrets.token_hex(16)),
                      headers={"sec-fetch-site": "same-origin", "authorization": H.WEB_AUTH})
    check("the app's own page (Sec-Fetch-Site: same-origin) works", s == 200 and js.get("id"), f"{s} {js}")
    if s == 200:
        set_status(int(js["id"]), "cancelled")
    s, js, _, _ = req(P["instructions"], "POST", "/api/transfers",
                      body=dict(pay, reference="same-origin-2", idempotency_key=secrets.token_hex(16)),
                      headers={"origin": f"http://127.0.0.1:{P['instructions']}", "authorization": H.WEB_AUTH})
    check("the app's own page (matching Origin) works", s == 200 and js.get("id"), f"{s} {js}")
    if s == 200:
        set_status(int(js["id"]), "cancelled")
    s, _, _, _ = req(P["instructions"], "GET", "/api/transfers", headers={"sec-fetch-site": "cross-site",
                                                                       "authorization": H.WEB_AUTH})
    check("a read from a link on another site isn't refused (only writes are)", s == 200, str(s))

    start("Bank results in the Settlement app")
    s, a, _, _ = instr("payment", 333, "USD", R["Jane Doe"], R["Acme Supplies"], "bank-result")
    s, q = write_file("ach")
    check("ACH file written for the bank-result check", "written" in q, str(q))
    s, js, _, _ = req(P["instructions"], "GET", "/api/transfers?status=submitted")
    row = next((r for r in (js or {}).get("rows", []) if r["id"] == str(a["id"])), {})
    check("Funds Transfer shows a submitted payment as awaiting the bank, without Cancel",
          s == 200 and row.get("awaiting_bank") is True and row.get("can_cancel") is False, str(row)[:200])
    s, _, _, _ = req(P["instructions"], "POST", f"/api/transfers/{a['id']}/cancel", body={})
    check("Funds Transfer can't change it (400), and it isn't changed",
          s in (400, 409) and broker("GET", f"/v1/transactions/{a['id']}")[1]["status"] == "submitted", str(s))
    s, js, _, _ = req(P["settlement"], "POST", f"/api/results/{a['id']}", body={"status": "completed"})
    check("Settlement records it", s == 200 and broker("GET", f"/v1/transactions/{a['id']}")[1]["status"] == "completed",
          f"{s} {js}")

    # Settlement's JSON API, as the frontend uses it (admins only).
    s, js, _, loc = req(P["settlement"], "GET", "/api/overview", anon=True)
    check("Settlement's API without a session: 401 sign_in", s == 401 and not loc and (js or {}).get("error") == "sign_in",
          f"{s} {loc} {js}")
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview", headers={"authorization": H.BOB_AUTH})
    check("... as bob (a user): 403 admins_only", s == 403 and (js or {}).get("error") == "admins_only", f"{s} {js}")
    s, a2, _, _ = instr("payment", 444, "USD", R["Jane Doe"], R["Acme Supplies"], "bank-result-api")
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview")
    ach = next((r for r in (js or {}).get("rails", []) if r["rail"] == "ach"), {})
    check("the overview: each rail with its pending count, the outbox, not kept",
          s == 200 and ach.get("pending", 0) >= 1 and ach.get("label") == "ACH" and js["outbox"]
          and LAST_HEADERS.get("cache-control") == "no-store", f"{s} {ach}")
    s, js, _, _ = req(P["settlement"], "POST", "/api/files", form={"rail": "ach"})
    check("... writing a file with a form post: 415", s == 415 and js["error"] == "json_only", f"{s} {js}")
    s, js, _, _ = req(P["settlement"], "POST", "/api/files", body={"rail": "nowhere"})
    check("... a rail that isn't one: 400", s == 400 and js["error"] == "bad_request", f"{s} {js}")
    s, js, _, _ = req(P["settlement"], "POST", "/api/files", body={"rail": "ach"})
    api_batch = (js or {}).get("batch_id")
    check("... the ACH file written, in the page's words",
          s == 200 and js["is_error"] is False and api_batch and js["message"].startswith(f"Batch #{api_batch}: ")
          and "written with" in js["message"], f"{s} {js}")
    s, js, _, _ = req(P["settlement"], "POST", "/api/files", body={"rail": "ach"})
    check("... again: nothing to send", s == 200 and js["message"].startswith("Nothing to send on ACH")
          and js["batch_id"] is None, f"{s} {js}")
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview")
    aw = next((x for x in (js or {}).get("awaiting", []) if x["id"] == str(a2["id"])), {})
    bt = next((x for x in (js or {}).get("batches", []) if x["id"] == api_batch), {})
    check("... it awaits the bank, its file written; the batch has a name and hash",
          aw.get("file_written") is True and aw.get("from_correspondent") is False and aw.get("batch_id") == api_batch
          and bt.get("status") == "written" and bt.get("file_name") and len(bt.get("sha", "")) == 64, f"{aw} {bt}")
    s, js, _, _ = req(P["settlement"], "GET", f"/api/batches/{api_batch}")
    e = next((x for x in (js or {}).get("entries", []) if x["id"] == str(a2["id"])), {})
    check("the batch: its entry masked, awaiting, with Complete / Fail allowed",
          s == 200 and js["can_record"] is True and js["abroad"] is False and e.get("awaiting") is True
          and e.get("status") == "submitted" and e.get("amount") == "4.44" and "XXX" in e.get("from", ""), f"{s} {js}")
    s, js, _, _ = req(P["settlement"], "GET", "/api/batches/999999")
    check("... no such batch: 404 not_found", s == 404 and js["error"] == "not_found", f"{s} {js}")
    s, js, _, _ = req(P["settlement"], "POST", f"/api/results/{a2['id']}", body={"status": "cancelled"})
    check("a bank result can't be 'cancelled' (400)", s == 400, f"{s} {js}")
    s, js, _, _ = req(P["settlement"], "POST", f"/api/results/{a2['id']}", body={"status": "completed"},
                      headers={"sec-fetch-site": "cross-site", "authorization": H.WEB_AUTH})
    check("... a cross-site one is refused (403)", s == 403, f"{s} {js}")
    s, js, _, _ = req(P["settlement"], "POST", f"/api/results/{a2['id']}", body={"status": "completed"})
    check("... recorded Complete", s == 200 and js["message"] == f"Instruction #{a2['id']} recorded as completed.",
          f"{s} {js}")
    check("... it's completed", broker("GET", f"/v1/transactions/{a2['id']}")[1]["status"] == "completed")
    s, js, _, _ = req(P["settlement"], "POST", f"/api/results/{a2['id']}", body={"status": "failed"})
    check("... again: a 400 that says why", s == 400 and "already completed" in js["message"].lower(), f"{s} {js}")
