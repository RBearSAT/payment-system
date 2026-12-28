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
    # Wrong guesses here come from an address of their own, so they don't use up the
    # tests' (127.0.0.1) allowance of wrong sign-ins.
    X = {"x-forwarded-for": "192.0.2.50"}
    notice = re.compile(r'<p class="notice error" role="status">([^<]*)</p>')
    s, h, page = ident("POST", "/identity/sign-in", form={"name": "alice", "password": "wrong-" + alice_pw,
                                                          "return": "/money/payments"}, headers=X)
    check("a wrong password isn't told: on to the code page like any other (303), no session",
          s == 303 and h.get("location") == "/identity/sign-in/code" and session_of(h) is None
          and signin_of(h) is not None, f"{s} {h.get('location')}")
    s, h, page = ident("POST", "/identity/sign-in/code", form={"code": code_for("alice")}, signin=signin_of(h))
    said = {"wrong password, right code": (s, notice.findall(page))}
    check("... and with alice's right code, it's refused only then (401), no session",
          s == 401 and session_of(h) is None and "don't match" in page, str(s))
    _, s, h, page = sign_in_steps("alice", alice_pw, code="000000", headers=X)
    said["right password, wrong code"] = (s, notice.findall(page))
    _, s, h, page = sign_in_steps("nobody-at-all", alice_pw, headers=X)
    said["an unknown name"] = (s, notice.findall(page))
    _, s, h, page = sign_in_steps("alice", "wrong-" + alice_pw, code="000000", headers=X)
    said["both wrong"] = (s, notice.findall(page))
    check("a right password with a wrong code, an unknown name, both wrong: all the same answer (401)",
          len({str(v) for v in said.values()}) == 1 and said["both wrong"][0] == 401
          and said["both wrong"][1] == ["That name, password and code don't match an active user. Sign in again."],
          str(said))
    s1, s, h, _ = sign_in_steps("alice", alice_pw, ret="/money/payments?status=pending",
                                headers={"user-agent": "regression-browser", "sec-fetch-site": "same-origin"})
    cookie = cookie_line(h, "__Host-session")
    alice = session_of(h)
    check("an admin signs in with their password, then their app's code", s1 == 303 and s == 303 and alice is not None,
          f"{s1} {s} {cookie}")
    check("... and the waiting sign-in's cookie is cleared", "Max-Age=0" in cookie_line(h, "__Host-signin"),
          h.get("set-cookie"))
    check("... and goes back where they were", h.get("location") == "/money/payments?status=pending",
          h.get("location"))
    check("the cookie is __Host-, Secure, HttpOnly, SameSite=Strict, Path=/, no Domain or Max-Age",
          all(p in cookie for p in ("Path=/", "Secure", "HttpOnly", "SameSite=Strict"))
          and "Domain" not in cookie and "Max-Age" not in cookie, cookie)
    check("the session table holds the token's SHA-256, not the token",
          ipsql(f"SELECT count(*) FROM sessions WHERE token_hash = sha256(convert_to('{alice}', 'UTF8'))") == "1"
          and ipsql(f"SELECT count(*) FROM sessions WHERE encode(token_hash, 'escape') LIKE '%{alice[:20]}%'") == "0")
    check("the sign-in is in Identity's audit log, saying how",
          ipsql(f"SELECT string_agg(detail, '|') FROM audit_log WHERE id > {mark} AND actor = 'alice' "
                "AND action = 'session.start'").endswith("with an authenticator code"))
    for bad in ("https://evil.example/", "//evil.example/", "/\\evil.example", "/payments-elsewhere"):
        _, s, h, _ = sign_in_steps("ida", "identity-admin-pass-0123", ret=bad)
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
    _, s, h, _ = sign_in_steps("alice", alice_pw, headers={"referer": f"http://127.0.0.1:{P['bank']}/identity/sign-in"},
                               port=P["bank"])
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
        return session_for(name, password)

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
    # Someone else's live session (the tests' own, alice's), one that's over, one there never was.
    live = ipsql(f"SELECT id FROM sessions WHERE token_hash = sha256(convert_to('{H.SESSION}', 'UTF8')) "
                 "AND revoked_at IS NULL")
    answers = [ident("POST", f"/identity/api/account/sessions/{i}/end", cookie=fresh, body={})
               for i in (live, other[0] if other else 0, 2**62)]
    check("ending someone else's session, one that's over or one there never was: 404, all alike",
          live and [a[0] for a in answers] == [404] * 3 and len({a[2] for a in answers}) == 1,
          str([(a[0], a[2][:120]) for a in answers]))
    check("... and hers goes on", good(H.SESSION)
          and ipsql(f"SELECT revoked_at IS NULL FROM sessions WHERE id = {live}") == "t")
    s, h, _ = ident("POST", "/identity/api/account/sign-out-everywhere", cookie=fresh, body={})
    check("sign out everywhere", s == 200 and not good(fresh) and "Max-Age=0" in h.get("set-cookie", ""), str(s))

    start("Identity: the code step")
    check("waiting sign-ins are UNLOGGED too",
          ipsql("SELECT relpersistence FROM pg_class WHERE relname = 'pending_sign_ins'") == "u")
    s, h, _ = ident("POST", "/identity/sign-in", form={"name": "alice", "password": alice_pw})
    token, line = signin_of(h), cookie_line(h, "__Host-signin")
    check("step 1 sets only a __Host-signin cookie: Secure, HttpOnly, SameSite=Strict, Path=/, 5 minutes",
          s == 303 and token and session_of(h) is None and "Domain" not in line
          and all(p in line for p in ("Path=/", "Secure", "HttpOnly", "SameSite=Strict", "Max-Age=300")), line)
    check("the database keeps its SHA-256 and whether the password was right, nothing more",
          ipsql("SELECT password_ok FROM pending_sign_ins "
                f"WHERE token_hash = sha256(convert_to('{token}', 'UTF8'))") == "t"
          and ipsql("SELECT count(*) FROM information_schema.columns WHERE table_name = 'pending_sign_ins' "
                    "AND column_name LIKE '%password%' AND column_name <> 'password_ok'") == "0")
    s, h, page = ident("GET", "/identity/sign-in/code", signin=token)
    check("the code page asks for a code, and isn't kept by the browser",
          s == 200 and 'name="code"' in page and 'autocomplete="one-time-code"' in page
          and h.get("cache-control") == "no-store", f"{s} {h.get('cache-control')}")
    s, h, _ = ident("GET", "/identity/sign-in/code")
    check("without a waiting sign-in, it's back to the sign-in page",
          s == 303 and h.get("location") == "/identity/sign-in?timed_out=1", f"{s} {h.get('location')}")
    s, _, page = ident("GET", "/identity/sign-in?timed_out=1")
    check("... saying so", "timed out" in page)
    s, h, _ = ident("POST", "/identity/sign-in/code", form={"code": code_for("alice")}, signin=token)
    check("the right code signs in", s == 303 and session_of(h) is not None, str(s))
    s, h, _ = ident("POST", "/identity/sign-in/code", form={"code": code_for("alice")}, signin=token)
    check("a waiting sign-in works once: sent again, it's timed out",
          s == 303 and "timed_out=1" in h.get("location", "") and session_of(h) is None, f"{s} {h.get('location')}")
    s, h, _ = ident("POST", "/identity/sign-in", form={"name": "alice", "password": alice_pw}, headers=X)
    token = signin_of(h)
    ipsql("UPDATE pending_sign_ins SET expires_at = now() - interval '1 second' "
          f"WHERE token_hash = sha256(convert_to('{token}', 'UTF8'))")
    s, h, _ = ident("POST", "/identity/sign-in/code", form={"code": code_for("alice")}, signin=token)
    check("after 5 minutes it's timed out, even with the right code",
          s == 303 and "timed_out=1" in h.get("location", "") and session_of(h) is None, f"{s} {h.get('location')}")
    sec = H.USER_TOTP["alice"]
    check("the app's secret is sealed in the database (73 bytes), the secret nowhere in it",
          ipsql(f"SELECT length(totp_secret) = 73 AND position(decode('{sec.hex()}', 'hex') in totp_secret) = 0 "
                "FROM users WHERE name = 'alice'") == "t")

    rc = H.USER_RECOVERY["alice"]
    check("setting up showed 10 recovery codes, kept only as SHA-256",
          len(rc) == 10 and ipsql("SELECT count(*) FROM recovery_codes r JOIN users u ON u.id = r.user_id "
                                  "WHERE u.name = 'alice' AND r.used_at IS NULL") == "10"
          and ipsql("SELECT count(*) FROM recovery_codes WHERE code_hash = "
                    f"sha256(convert_to('paysys-code-v1:{rc[0].replace('-', '')}', 'UTF8'))") == "1", str(len(rc)))
    _, s, h, _ = sign_in_steps("alice", alice_pw, code=rc[0].lower().replace("-", " "), headers=X)
    check("a recovery code signs in in place of the app's code (any case, spaces)",
          s == 303 and session_of(h) is not None, str(s))
    check("... the audit log says so", ipsql("SELECT detail FROM audit_log WHERE action = 'session.start' AND "
                                             "actor = 'alice' ORDER BY id DESC LIMIT 1").endswith("(9 left)"))
    _, s, h, _ = sign_in_steps("alice", alice_pw, code=rc[0], headers=X)
    check("... once", s == 401 and session_of(h) is None, str(s))
    alice = session_for("alice", alice_pw)
    s, _, text = ident("POST", "/identity/api/account/recovery-codes", cookie=alice, body={"code": "000000"},
                       headers=X)
    check("new recovery codes take the app's code now (400 without it)", s == 400 and "isn't the code" in text,
          f"{s} {text[:160]}")
    s, h, text = ident("POST", "/identity/api/account/recovery-codes", cookie=alice,
                       body={"code": code_for("alice")}, headers=X)
    js = json.loads(text) if s == 200 else {}
    check("... with it: 10 new ones, not kept by the browser",
          s == 200 and len(js.get("codes", [])) == 10 and h.get("cache-control") == "no-store", f"{s} {text[:160]}")
    _, s, _, _ = sign_in_steps("alice", alice_pw, code=rc[1], headers=X)
    check("... and the old ones no longer work", s == 401, str(s))
    H.USER_RECOVERY["alice"] = js.get("codes", [])
    s, _, text = ident("GET", "/identity/api/account", cookie=alice)
    js = json.loads(text) if s == 200 else {}
    check("the account page says when the app was set up and how many recovery codes are left",
          js.get("authenticator_since", "") != "" and js.get("recovery_codes_left") == 10, text[:200])

    start("Identity: setup codes")
    mt_pw = secrets.token_urlsafe(18)
    check("a new user's setup code is in the admin's answer, and sets up their app",
          add_user("mfa-tester", mt_pw) and "mfa-tester" in H.USER_TOTP)
    mt_id = ipsql("SELECT id FROM users WHERE name = 'mfa-tester'")
    mt = session_for("mfa-tester", mt_pw)
    old_recovery = H.USER_RECOVERY["mfa-tester"][0]
    s, _, text = ident("POST", f"/identity/api/users/{mt_id}/setup-code", cookie=alice, body={})
    code = setup_code_in(text)
    check("an admin resets someone's app: a new setup code, to give them in person",
          s == 200 and code is not None and "in person" in text, f"{s} {text[:200]}")
    check("... their sessions end", not good(mt))
    check("... it's in the audit log",
          ipsql("SELECT count(*) FROM audit_log WHERE actor = 'alice' AND action = 'user.mfa' "
                "AND target = 'user mfa-tester'") == "1")
    _, s, _, _ = sign_in_steps("mfa-tester", mt_pw, headers=X)
    check("... their old app's codes no longer work", s == 401, str(s))
    _, s, _, _ = sign_in_steps("mfa-tester", mt_pw, code=old_recovery, headers=X)
    check("... nor their recovery codes", s == 401, str(s))
    _, s, h, _ = sign_in_steps("mfa-tester", mt_pw, code=code)
    token = signin_of(h)
    check("the password and setup code lead to setting up an app",
          s == 303 and h.get("location") == "/identity/setup" and token, f"{s} {h.get('location')}")
    s, h, page = ident("GET", "/identity/setup", signin=token)
    check("the setup page: a QR code (inline SVG, no styles) and the key to type, SHA-256; not kept",
          s == 200 and '<svg' in page and 'class="qr"' in page and "style=" not in page.split("<svg", 1)[-1]
          and 'class="secret"' in page and "SHA-256" in page and h.get("cache-control") == "no-store", str(s))
    for _ in range(4):
        s, h, page = ident("POST", "/identity/setup", form={"code": "000000"}, signin=token)
    check("a wrong first code: try again, with a hint about apps that only make SHA-1 codes (400)",
          s == 400 and "SHA-1" in page, str(s))
    s, h, page = ident("POST", "/identity/setup", form={"code": "000000"}, signin=token)
    check("the fifth wrong one ends it: sign in again (401)", s == 401 and "Too many wrong codes" in page, str(s))
    check("... and the setup code still works", enroll("mfa-tester", mt_pw, code) is not None)
    _, s, _, _ = sign_in_steps("mfa-tester", mt_pw, code=code, headers=X)
    check("... but only once", s == 401, str(s))
    out = identity_cmd(["setup-code", "mfa-tester"], dict(DATABASE_URL=H.IDENT_URL))
    code2 = out.stdout.strip()
    check("`identity setup-code` resets someone's app and prints a new setup code",
          out.returncode == 0 and re.fullmatch(r"[A-Z2-9]{4}(-[A-Z2-9]{4}){3}", code2) is not None
          and "reset" in out.stderr, (out.stdout + out.stderr)[-200:])
    ipsql("UPDATE users SET setup_code_expires = now() - interval '1 second' WHERE name = 'mfa-tester'")
    _, s, _, _ = sign_in_steps("mfa-tester", mt_pw, code=code2, headers=X)
    check("an expired setup code doesn't work", s == 401, str(s))
    s, _, text = ident("GET", "/identity/api/users", cookie=alice)
    rows = {u["name"]: u["authenticator"] for u in json.loads(text)["users"]} if s == 200 else {}
    check("the users page says where each app stands",
          rows.get("mfa-tester") == "setup code expired" and rows.get("alice", "").startswith("set up "), str(rows))
    s, _, text = ident("POST", f"/identity/api/users/{alice_id}/setup-code", cookie=alice, body={})
    check("an admin can't reset their own app (400)", s == 400 and "another admin" in text, f"{s} {text[:160]}")
    s, _, _ = ident("POST", f"/identity/api/users/{mt_id}/setup-code", cookie=session_for("bob", USER_PW["bob"]),
                    body={})
    check("... and a user can't reset anyone's (403)", s == 403, str(s))
    for _ in range(3):
        sign_in_steps("mfa-tester", mt_pw, code="000000", headers=X)
    s, _, page = ident("POST", "/identity/sign-in", form={"name": "mfa-tester", "password": mt_pw}, headers=X)
    check("wrong codes count as wrong sign-ins: five, and the next waits, even with the right password (429)",
          s == 429 and "Too many sign-in attempts" in page, str(s))

    start("Identity: a sign-in begun with a password that's changed since")
    ps_pw, ps_new, ps_own = (secrets.token_urlsafe(18) for _ in range(3))
    check("(someone to try it with)", add_user("stale-tester", ps_pw))
    ps_id = ipsql("SELECT id FROM users WHERE name = 'stale-tester'")

    def step_1(password):
        return signin_of(ident("POST", "/identity/sign-in", form={"name": "stale-tester", "password": password},
                               headers=X)[1])

    def step_2(token, code):
        s, h, page = ident("POST", "/identity/sign-in/code", form={"code": code}, signin=token, headers=X)
        return s, session_of(h), page

    def reset(password):
        return ident("POST", f"/identity/api/users/{ps_id}/password", cookie=alice,
                     body={"password": password, "confirm_password": password})[0]

    waiting, waiting2 = step_1(ps_pw), step_1(ps_pw)
    check("an admin resets their password while they're at the code page",
          waiting and waiting2 and reset(ps_new) == 200)
    s, got, page = step_2(waiting, code_for("stale-tester"))
    check("... the right code doesn't sign in: the old password isn't theirs any more (401)",
          s == 401 and got is None and "don't match" in page, str(s))
    recovery = H.USER_RECOVERY["stale-tester"][0]
    s, got, _ = step_2(waiting2, recovery)
    check("... nor does a recovery code (401)", s == 401 and got is None, str(s))
    s, got, _ = step_2(step_1(ps_new), recovery)
    check("... which isn't used up: with the new password it signs in", s == 303 and got is not None, str(s))
    waiting = step_1(ps_new)
    s, _, text = ident("POST", "/identity/api/account/password", cookie=got, headers=X,
                       body={"current_password": ps_new, "new_password": ps_own, "confirm_password": ps_own})
    check("they change it themselves", s == 200, f"{s} {text[:160]}")
    s, got, _ = step_2(waiting, code_for("stale-tester"))
    check("... which ends a waiting sign-in too (401)", s == 401 and got is None, str(s))
    waiting = step_1(ps_own)
    ipsql(f"UPDATE users SET active = false WHERE id = {ps_id}")
    s, got, _ = step_2(waiting, code_for("stale-tester"))
    check("disabled while waiting: refused (401), no session made", s == 401 and got is None, str(s))
    ipsql(f"UPDATE users SET active = true WHERE id = {ps_id}")
    _, _, text = ident("POST", f"/identity/api/users/{ps_id}/setup-code", cookie=alice, body={})
    setup = setup_code_in(text)
    s, h, _ = ident("POST", "/identity/sign-in/code", form={"code": setup or ""}, signin=step_1(ps_own), headers=X)
    waiting = signin_of(h)
    s, _, page = ident("GET", "/identity/setup", signin=waiting)
    m = re.search(r'<p class="secret">([A-Z2-7 ]+)</p>', page)
    check("setting up a new app, at the QR code", s == 200 and m is not None, str(s))
    b32 = m.group(1).replace(" ", "") if m else ""
    check("... their password is reset", reset(ps_new) == 200)
    s, h, page = ident("POST", "/identity/setup", signin=waiting, headers=X,
                       form={"code": totp(base64.b32decode(b32 + "=" * (-len(b32) % 8)))})
    check("... so that app isn't set up, and no one is signed in (401)",
          s == 401 and session_of(h) is None and "your password has changed" in page
          and ipsql(f"SELECT totp_secret IS NULL FROM users WHERE id = {ps_id}") == "t", str(s))
    check("... and the setup code still works with the new password",
          enroll("stale-tester", ps_new, setup) is not None)

    start("Identity: test accounts (no code)")
    out = identity_cmd(["test-account", "tess"], dict(DATABASE_URL=H.IDENT_URL))
    tess_pw = out.stdout.strip()
    check("`identity test-account` adds one and prints (alone) its random 32-character password",
          out.returncode == 0 and re.fullmatch(r"[A-Za-z0-9_-]{32}", tess_pw) is not None
          and "test account" in out.stderr, (out.stdout[:0] + out.stderr)[-200:])
    check("... a user, never an admin, marked as a test account",
          ipsql("SELECT role || ' ' || test_account FROM users WHERE name = 'tess'") == "user true")
    out = identity_cmd(["test-account", "bob"], dict(DATABASE_URL=H.IDENT_URL))
    check("... and won't make an existing user one",
          out.returncode != 0 and "already" in out.stderr
          and ipsql("SELECT test_account FROM users WHERE name = 'bob'") == "f", out.stderr[-200:])
    s, h, _ = ident("POST", "/identity/sign-in", form={"name": "tess", "password": tess_pw,
                                                       "return": "/money/payments"})
    tess = session_of(h)
    check("its password alone signs it in: straight back where it was, no code page",
          s == 303 and h.get("location") == "/money/payments" and tess is not None and good(tess)
          and signin_of(h) is None, f"{s} {h.get('location')}")
    check("... in the audit log as a test account's sign-in",
          ipsql("SELECT detail FROM audit_log WHERE actor = 'tess' AND action = 'session.start' "
                "ORDER BY id DESC LIMIT 1").endswith("(a test account, no code)"))
    log = open(os.path.join(H.WORK, "identity.log"), encoding="utf-8", errors="replace").read()
    check("... and logged as a warning", "test account signed in without a code" in log)
    _, s, h, page = sign_in_steps("tess", "wrong-" + tess_pw, code="000000", headers=X)
    check("a wrong password goes to the code page like anyone's, then the same refusal (401)",
          s == 401 and session_of(h) is None and "don't match" in page, str(s))
    s, _, text = ident("GET", "/identity/api/users", cookie=alice)
    rows = {u["name"]: u for u in json.loads(text)["users"]} if s == 200 else {}
    check("the Users page says it has no code: a test account",
          rows.get("tess", {}).get("authenticator") == "none: a test account", str(rows.get("tess")))
    tess_id = rows.get("tess", {}).get("id")
    s, _, text = ident("POST", f"/identity/api/users/{tess_id}", cookie=alice, body={"to": "admin"})
    check("it can't be made an admin (400)", s == 400 and "can't be an admin" in text, f"{s} {text[:160]}")
    s, _, text = ident("POST", f"/identity/api/users/{tess_id}/setup-code", cookie=alice, body={})
    check("... nor given a setup code (400)", s == 400 and "test account" in text, f"{s} {text[:160]}")
    try:
        ipsql("UPDATE users SET role = 'admin' WHERE name = 'tess'")
        refused = False
    except RuntimeError as e:
        refused = "users_test_account_not_admin" in str(e)
    check("... not even in the database", refused and ipsql("SELECT role FROM users WHERE name = 'tess'") == "user")
    seed = [sys.executable, os.path.join(H.REPO, "scripts", "seed-test-account.py"), "tess",
            "--bank", f"http://127.0.0.1:{P['bank']}"]
    out = subprocess.run(seed, input=f"alice\n{alice_pw}\n{code_for('alice')}\n", capture_output=True,
                         text=True, encoding="utf-8", timeout=120)
    s, js, _, _ = req(P["bank"], "GET", "/accounts/api/accounts")
    mine = {r["name"]: r for r in (js or {}).get("rows", []) if r.get("owner") == "tess"}
    check("scripts/seed-test-account.py signs in as an admin (password and code) and opens its accounts",
          out.returncode == 0 and set(mine) == {"Test Checking", "Test Savings", "Test Card"}
          and "You're signed out" in out.stdout, (out.stdout + out.stderr)[-400:])
    check("... with their money: 2,500.00, 10,000.00, and 125.40 owed on the card",
          [psql(f"SELECT ledger_posted('{mine[n]['account_ref']}')") for n in
           ("Test Checking", "Test Savings", "Test Card")] == ["250000", "1000000", "-12540"]
          if len(mine) == 3 else False, str({n: r.get("account_ref") for n, r in mine.items()}))
    out = subprocess.run(seed, input=f"alice\n{alice_pw}\n{code_for('alice')}\n", capture_output=True,
                         text=True, encoding="utf-8", timeout=120)
    check("... and run again, does nothing", out.returncode != 0 and "already has 3" in out.stderr,
          (out.stdout + out.stderr)[-300:])
    out = subprocess.run(seed, input=f"alice\n{alice_pw}\n000000\n", capture_output=True,
                         text=True, encoding="utf-8", timeout=120)
    check("... and with a wrong code, it's refused", out.returncode != 0 and "refused" in out.stderr,
          (out.stdout + out.stderr)[-300:])
    out = subprocess.run(seed[:-1] + ["http://bank.example"], input="", capture_output=True, text=True,
                         encoding="utf-8", timeout=60)
    check("... nor will it send a password over plain http to anywhere but this computer",
          out.returncode != 0 and "https://" in out.stderr, (out.stdout + out.stderr)[-300:])
    s, _, text = ident("POST", f"/identity/api/users/{tess_id}", cookie=alice, body={"to": "disable"})
    check("disabled, its session ends and it can't sign in",
          s == 200 and not good(tess) and session_for("tess", tess_pw) is None, f"{s} {text[:160]}")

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

    start("Identity: an app's code works once")
    relaunch("identity", IDENTITY_TOTP_ALLOW_REUSE=None)
    check("Identity restarts as in production, a code usable once", wait_up(P["identity"]))
    ipsql("UPDATE users SET totp_last_step = NULL WHERE name = 'alice'")
    c = code_for("alice")
    _, s1, _, _ = sign_in_steps("alice", alice_pw, code=c, headers=X)
    _, s2, h, _ = sign_in_steps("alice", alice_pw, code=c, headers=X)
    check("a code signs in once; sent again, it's refused (401)", s1 == 303 and s2 == 401 and session_of(h) is None,
          f"{s1} {s2}")
    log = open(os.path.join(H.WORK, "identity.log"), encoding="utf-8", errors="replace").read()
    check("... and logged as a replay", "code already used" in log)
    relaunch("identity", IDENTITY_TOTP_ALLOW_REUSE="1")
    check("Identity restarts as the tests need it", wait_up(P["identity"]))
    H._ID_TOKENS.clear()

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
