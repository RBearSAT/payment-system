"""Regression area "identity": identity_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def identity_tests():
    keys, env = H.IKEYS, H.IDENT_ENV
    # Earlier sections sign alice in and change users too: count only what happens here.
    mark = ipsql("SELECT coalesce(max(id), 0) FROM audit_log")
    start("Identity: sign-in")
    check("the sessions table is UNLOGGED (no WAL; emptied after a crash)",
          ipsql("SELECT relpersistence FROM pg_class WHERE relname = 'sessions'") == "u")
    alice_pw = base64.b64decode(H.WEB_AUTH.split()[1]).decode().split(":", 1)[1]
    s, _, _, loc = req(P["bank"], "GET", "/identity/account", anon=True)
    check("a page without a session sends the browser to sign in, and back after",
          s in (302, 303, 307) and loc == "/identity/sign-in?return=/identity/account", f"{s} {loc}")
    s, _, page = ident("GET", "/identity/sign-in?return=/money/payments")
    check("the sign-in page remembers where to go back to",
          s == 200 and 'name="return" value="/money/payments"' in page, str(s))
    s, h, page = ident("POST", "/identity/sign-in", form={"name": "alice", "password": "wrong-" + alice_pw,
                                                          "return": "/money/payments"})
    check("a wrong password: no session", s == 401 and "set-cookie" not in h and "don't match" in page, str(s))
    s, h, page = ident("POST", "/identity/sign-in", form={"name": "nobody-at-all", "password": alice_pw})
    check("an unknown name gets the same answer", s == 401 and "set-cookie" not in h and "don't match" in page)
    s, h, _ = ident("POST", "/identity/sign-in", form={"name": "alice", "password": alice_pw,
                                                       "return": "/money/payments?status=pending"},
                    headers={"user-agent": "regression-browser", "sec-fetch-site": "same-origin"})
    cookie = h.get("set-cookie", "")
    alice = session_of(h)
    check("an admin signs in with their password", s == 303 and alice is not None, f"{s} {cookie}")
    check("... and goes back where they were", h.get("location") == "/money/payments?status=pending",
          h.get("location"))
    check("the cookie is __Host-, Secure, HttpOnly, SameSite=Strict, Path=/, no Domain or Max-Age",
          all(p in cookie for p in ("Path=/", "Secure", "HttpOnly", "SameSite=Strict"))
          and "Domain" not in cookie and "Max-Age" not in cookie, cookie)
    check("the session table holds the token's SHA-256, not the token",
          ipsql(f"SELECT count(*) FROM sessions WHERE token_hash = sha256(convert_to('{alice}', 'UTF8'))") == "1"
          and ipsql(f"SELECT count(*) FROM sessions WHERE encode(token_hash, 'escape') LIKE '%{alice[:20]}%'") == "0")
    check("the sign-in is in Identity's audit log",
          ipsql(f"SELECT count(*) FROM audit_log WHERE id > {mark} AND actor = 'alice' AND action = 'session.start'") == "1")
    for bad in ("https://evil.example/", "//evil.example/", "/\\evil.example", "/payments-elsewhere"):
        s, h, _ = ident("POST", "/identity/sign-in", form={"name": "ida", "password": "identity-admin-pass-0123",
                                                           "return": bad})
        check(f"return={bad!r} is ignored: to the Bank's home page",
              s == 303 and h.get("location") == "/", f"{s} {h.get('location')}")
    s, h, _ = ident("GET", "/identity/sign-in?return=/money/x", cookie=alice)
    check("already signed in: the sign-in page carries straight on", s in (302, 303) and h.get("location") == "/money/x",
          f"{s} {h.get('location')}")
    s, _, text = ident("GET", "/identity/api/account", cookie=alice)
    js = json.loads(text) if s == 200 else {}
    check("the account page knows who you are", s == 200 and js["user"] == "alice"
          and any(x["current"] and "regression-browser" in x["browser"] for x in js["sessions"]), f"{s} {text[:200]}")
    s, _, _ = ident("POST", "/identity/sign-in", form={"name": "alice", "password": alice_pw},
                    headers={"sec-fetch-site": "cross-site"})
    check("a sign-in form sent from another site is refused (403)", s == 403, str(s))
    # Through the Bank, as a browser's would come: sign-in and sign-out need no session, so
    # only these headers stop a forged one.
    for label, where in (("only a Referer of another site", {"referer": "https://evil.example/attack.html"}),
                         ("nothing that says where it's from", {"sec-fetch-site": None})):
        s, h, _ = ident("POST", "/identity/sign-in", form={"name": "alice", "password": alice_pw},
                        headers=where, port=P["bank"])
        check(f"a sign-in with {label} is refused (403), even with the right password",
              s == 403 and "set-cookie" not in h, str(s))
        s, h, _ = ident("POST", "/identity/sign-out", form={}, cookie=alice, headers=where, port=P["bank"])
        check(f"a sign-out with {label} is refused (403), the cookie kept",
              s == 403 and "set-cookie" not in h, str(s))
    s, _, _ = ident("GET", "/identity/api/account", cookie=alice)
    check("... and the session still works", s == 200, str(s))
    s, h, _ = ident("POST", "/identity/sign-in", form={"name": "alice", "password": alice_pw},
                    headers={"referer": f"http://127.0.0.1:{P['bank']}/identity/sign-in"}, port=P["bank"])
    check("a sign-in with only our own Referer (an older browser) works",
          s == 303 and session_of(h) is not None, str(s))
    s, _, _ = ident("POST", "/identity/api/account/sign-out-everywhere", cookie=alice, body={},
                    headers={"sec-fetch-site": "same-site"})
    check("... and so is any write from another app on the same site (403)", s == 403, str(s))

    start("Identity: checking a session")
    tok = keys["SESSION_CHECK_TOKEN"]
    auth = {"authorization": f"Bearer {tok}"}
    s, _, _ = ident("POST", "/internal/sessions/validate", body={"session": alice})
    check("a check without SESSION_CHECK_TOKEN is refused (401)", s == 401, str(s))
    s, _, _ = ident("POST", "/internal/sessions/validate", body={"session": alice},
                    headers={"authorization": "Bearer " + "x" * 43})
    check("... and with the wrong one (401)", s == 401, str(s))
    s, _, text = ident("POST", "/internal/sessions/validate", body={"session": alice}, headers=auth)
    js = json.loads(text) if s == 200 else {}
    check("a good session: who, role, when it ends, and an identity token",
          s == 200 and js.get("user") == "alice" and js.get("role") == "admin" and js.get("expires_at")
          and js.get("token", "").startswith("v4.public."), f"{s} {text[:200]}")
    for label, session in (("an unknown token", "A" * 43), ("garbage", "not-a-token"), ("nothing", "")):
        s, _, _ = ident("POST", "/internal/sessions/validate", body={"session": session}, headers=auth)
        check(f"{label} isn't a session (401)", s == 401, str(s))

    start("Identity: 20 minutes since the last activity")
    sid = ipsql(f"SELECT id FROM sessions WHERE token_hash = sha256(convert_to('{alice}', 'UTF8'))")
    ipsql(f"UPDATE sessions SET last_seen_at = now() - interval '5 minutes', "
          f"expires_at = now() + interval '15 minutes' WHERE id = {sid}")
    ident("POST", "/internal/sessions/validate", body={"session": alice}, headers=auth)
    left = float(ipsql(f"SELECT extract(epoch FROM expires_at - now()) FROM sessions WHERE id = {sid}"))
    check("using a session moves its end to 20 minutes from now", 1180 < left <= 1200, str(left))
    ipsql(f"UPDATE sessions SET last_seen_at = now() - interval '10 seconds', "
          f"expires_at = now() + interval '5 minutes' WHERE id = {sid}")
    ident("POST", "/internal/sessions/validate", body={"session": alice}, headers=auth)
    left = float(ipsql(f"SELECT extract(epoch FROM expires_at - now()) FROM sessions WHERE id = {sid}"))
    check("... but writes at most once a minute", left < 301, str(left))
    ipsql(f"UPDATE sessions SET last_seen_at = now() - interval '21 minutes', "
          f"expires_at = now() - interval '1 minute' WHERE id = {sid}")
    s, _, _ = ident("POST", "/internal/sessions/validate", body={"session": alice}, headers=auth)
    check("20 minutes idle: the session is over (401)", s == 401, str(s))
    s, _, _, loc = req(P["bank"], "GET", "/identity/users", headers={"cookie": f"__Host-session={alice}"})
    check("... and its pages send the browser to sign in again",
          s in (302, 303) and loc.startswith("/identity/sign-in?return=/identity/users"), f"{s} {loc}")
    s, h, text = ident("POST", "/identity/api/account/password", cookie=alice,
                       body={"current_password": alice_pw, "new_password": "x" * 20, "confirm_password": "x" * 20})
    check("a change sent after it ended isn't carried out (401 sign_in)",
          s == 401 and '"sign_in"' in text, f"{s} {text[:120]}")
    s, _, page = ident("GET", "/identity/sign-in?return=/identity/account&expired=1")
    check("... with a notice saying so", "wasn't done" in page)

    start("Identity: 12 hours after signing in, however busy")
    busy = session_for("alice", alice_pw)
    sid = ipsql(f"SELECT id FROM sessions WHERE token_hash = sha256(convert_to('{busy}', 'UTF8'))")
    # A session from before the last password change doesn't count: move that back too,
    # for this section only.
    changed = ipsql("SELECT password_changed_at FROM users WHERE name = 'alice'")
    ipsql("UPDATE users SET password_changed_at = now() - interval '13 hours' WHERE name = 'alice'")
    ipsql(f"UPDATE sessions SET created_at = now() - interval '11 hours 55 minutes', "
          f"last_seen_at = now() - interval '2 minutes' WHERE id = {sid}")
    s, _, _ = ident("POST", "/internal/sessions/validate", body={"session": busy}, headers=auth)
    left = float(ipsql(f"SELECT extract(epoch FROM expires_at - now()) FROM sessions WHERE id = {sid}"))
    check("near 12 hours, using it moves its end only to 12 hours after it began",
          s == 200 and 0 < left <= 300, f"{s} {left}")
    ipsql(f"UPDATE sessions SET created_at = now() - interval '12 hours 1 minute', "
          f"last_seen_at = now(), expires_at = now() + interval '20 minutes' WHERE id = {sid}")
    s, _, _ = ident("POST", "/internal/sessions/validate", body={"session": busy}, headers=auth)
    check("past 12 hours it's over, even used a moment ago (401)", s == 401, str(s))
    ipsql(f"UPDATE users SET password_changed_at = '{changed}' WHERE name = 'alice'")

    start("Identity: signing out, roles, disabled users")

    def sign_in(name, password):
        s, h, _ = ident("POST", "/identity/sign-in", form={"name": name, "password": password})
        return session_of(h)

    def good(session):
        return ident("POST", "/internal/sessions/validate", body={"session": session}, headers=auth)[0] == 200

    alice = sign_in("alice", alice_pw)
    s, h, _ = ident("POST", "/identity/sign-out", cookie=alice)
    check("sign out: back to sign-in, cookie cleared",
          s == 303 and "signed_out=1" in h.get("location", "") and "Max-Age=0" in h.get("set-cookie", ""),
          f"{s} {h}")
    check("... and the session is over", not good(alice))
    bob = sign_in("bob", H.BOB_PW)
    check("bob (role user) signs in", bob is not None and good(bob))
    s, _, _ = ident("GET", "/identity/api/users", cookie=bob)
    check("... but isn't let in to the users page (403)", s == 403, str(s))
    alice = sign_in("alice", alice_pw)
    s, _, text = ident("GET", "/identity/api/users", cookie=alice)
    names = {u["name"] for u in json.loads(text)["users"]} if s == 200 else set()
    check("an admin sees every user", s == 200 and {"bob", "ida"} <= names, str(s))
    bob_id = ipsql("SELECT id FROM users WHERE name = 'bob'")
    s, _, text = ident("POST", f"/identity/api/users/{bob_id}", cookie=alice, body={"to": "disable"})
    check("an admin disables bob", s == 200 and "bob changed." in text, f"{s} {text[:120]}")
    check("... and his session ends at once", not good(bob))
    check("... and he can't sign in", sign_in("bob", H.BOB_PW) is None)
    s, _, _ = ident("POST", f"/identity/api/users/{bob_id}", cookie=alice, body={"to": "enable"})
    bob = sign_in("bob", H.BOB_PW)
    check("re-enabled, he signs in again", s == 200 and bob is not None and good(bob))
    alice_id = ipsql("SELECT id FROM users WHERE name = 'alice'")
    s, _, text = ident("POST", f"/identity/api/users/{alice_id}", cookie=alice, body={"to": "disable"})
    check("an admin can't disable themselves", s == 400 and "can't disable yourself" in text, f"{s} {text[:120]}")
    check("Identity logs each change",
          ipsql(f"SELECT count(*) FROM audit_log WHERE id > {mark} AND actor = 'alice' AND action = 'user.change'") == "2")

    start("Identity: changing your password ends your other sessions")
    second = sign_in("bob", H.BOB_PW)
    new_pw = secrets.token_urlsafe(18)
    s, h, _ = ident("POST", "/identity/api/account/password", cookie=bob,
                    body={"current_password": "wrong-" + H.BOB_PW, "new_password": new_pw, "confirm_password": new_pw})
    check("the wrong current password changes nothing", s == 400 and good(bob) and good(second), str(s))
    s, h, text = ident("POST", "/identity/api/account/password", cookie=bob,
                       body={"current_password": H.BOB_PW, "new_password": new_pw, "confirm_password": new_pw})
    fresh = session_of(h)
    check("bob changes his password and this browser gets a fresh session",
          s == 200 and fresh and fresh != bob and good(fresh), f"{s} {text[:120]}")
    check("... his other session is over", not good(second))
    check("... and so is the one he used to change it", not good(bob))
    check("... the old password no longer works", sign_in("bob", H.BOB_PW) is None)
    check("... the new one does", sign_in("bob", new_pw) is not None)
    # Later areas still act as bob.
    USER_PW["bob"] = new_pw
    H._ID_TOKENS.pop("bob", None)
    def others(session):
        s, _, text = ident("GET", "/identity/api/account", cookie=session)
        return s, [x["id"] for x in json.loads(text)["sessions"] if not x["current"]] if s == 200 else []

    s, other = others(fresh)
    check("the account page lists his other sessions", s == 200 and len(other) == 1, str(other))
    s, _, _ = ident("POST", f"/identity/api/account/sessions/{other[0]}/end", cookie=fresh, body={}) \
        if other else (0, 0, 0)
    check("... and ends one", s == 200 and others(fresh)[1] == [], str(s))
    s, _, _ = ident("POST", f"/identity/api/account/sessions/{sid}/end", cookie=fresh, body={})
    check("ending someone else's session does nothing", ipsql(f"SELECT revoked_at IS NULL FROM sessions WHERE id = {sid}")
          in ("t", ""), str(s))
    s, h, _ = ident("POST", "/identity/api/account/sign-out-everywhere", cookie=fresh, body={})
    check("sign out everywhere", s == 200 and not good(fresh) and "Max-Age=0" in h.get("set-cookie", ""), str(s))

    start("Identity: the sweep")
    live = sign_in("ida", "identity-admin-pass-0123")
    before = int(ipsql("SELECT count(*) FROM sessions"))
    stale = int(ipsql("SELECT count(*) FROM sessions s JOIN users u ON u.id = s.user_id WHERE "
                      "s.expires_at <= now() OR s.revoked_at IS NOT NULL OR NOT u.active "
                      "OR s.created_at < u.password_changed_at"))
    env2 = dict(env, PORT=str(P["identity2"]))
    launch("identity2", "identity", env2)  # a second replica: it sweeps at start-up
    check("a second Identity starts", wait_up(P["identity2"]))
    after = int(ipsql("SELECT count(*) FROM sessions"))
    check("it sweeps expired and stale sessions away at start-up",
          stale > 0 and after == before - stale, f"{before} - {stale} -> {after}")
    check("... and keeps the good ones", good(live))
    log = re.sub(r"\x1b\[[0-9;]*m", "", open(os.path.join(H.WORK, "identity2.log"), encoding="utf-8", errors="replace").read())
    check("... and logs how many", f"removed={stale}" in log, log[-300:])
    s, _, _ = ident("POST", "/internal/sessions/validate", body={"session": live}, headers=auth, port=P["identity2"])
    check("either replica checks the same sessions", s == 200, str(s))

    start("Identity: guessing the password with a session")
    ida_pw, ida_new = "identity-admin-pass-0123", secrets.token_urlsafe(18)
    for _ in range(6):
        s, _, text = ident("POST", "/identity/api/account/password", cookie=live,
                           body={"current_password": "nope-" + ida_pw, "new_password": "short",
                                 "confirm_password": "short"})
    check("a new password that breaks the rules costs no try: still the rule (400), six times over",
          s == 400 and "Too many" not in text, f"{s} {text[:160]}")
    for _ in range(5):
        s, _, text = ident("POST", "/identity/api/account/password", cookie=live,
                           body={"current_password": "nope-" + ida_pw, "new_password": ida_new,
                                 "confirm_password": ida_new})
    check("a wrong current password says so (400)", s == 400 and "isn't right" in text, f"{s} {text[:160]}")
    s, _, text = ident("POST", "/identity/api/account/password", cookie=live,
                       body={"current_password": ida_pw, "new_password": ida_new, "confirm_password": ida_new})
    check("five wrong: the sixth waits, even with the right one (400, too many)",
          s == 400 and "Too many wrong passwords" in text and good(live), f"{s} {text[:160]}")
    check("... the password unchanged",
          ipsql("SELECT count(*) FROM audit_log WHERE action = 'user.password' AND actor = 'ida'") == "0")
    s, _, page = ident("POST", "/identity/sign-in", form={"name": "ida", "password": ida_pw})
    check("... and the guesses count at sign-in too (429)", s == 429 and "Too many sign-in attempts" in page, str(s))
    log = re.sub(r"\x1b\[[0-9;]*m", "", open(os.path.join(H.WORK, "identity.log"), encoding="utf-8", errors="replace").read())
    check("... each wrong one logged", log.count("password change refused: wrong current password") >= 5, log[-300:])

    start("Identity: sign-in limits")
    for _ in range(5):
        ident("POST", "/identity/sign-in", form={"name": "ida", "password": "not-it-at-all-0123"})
    s, _, page = ident("POST", "/identity/sign-in", form={"name": "ida", "password": "identity-admin-pass-0123"})
    check("five wrong passwords: the sixth try waits, even if right (429)",
          s == 429 and "Too many sign-in attempts" in page, str(s))
