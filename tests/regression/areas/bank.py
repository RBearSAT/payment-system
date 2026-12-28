"""Regression area "bank": is_shell, bank_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def is_shell(page):
    return SHELL_MARK in (page or "")


def bank_tests():
    start("Bank: the front door")
    b = P["bank"]
    s, _, _, loc = req(b, "GET", "/", anon=True)
    check("the home page without a session: sign in, then back to it", s == 303 and loc == "/identity/sign-in?return=/",
          f"{s} {loc}")
    s, _, page, _ = req(b, "GET", "/")
    check("signed in: the frontend's page shell (its cards come from /api/home)", s == 200 and is_shell(page), str(s))
    for path in ("/money", "/money/transfers", "/money/disbursements", "/money/bill-payments",
                 "/money/bill-payments/bills", "/money/bill-payments/billers", "/accounts/external",
                 "/money/settlement", "/money/settlement/batches/7", "/accounts", "/accounts/accounts/3",
                 "/accounts/products",
                 "/identity/account", "/identity/users", "/money/activity", "/money/transfers/connectivity"):
        s, _, page, _ = req(b, "GET", path)
        check(f"{path} is the frontend's page", s == 200 and is_shell(page), str(s))
    for path, owner in (("/money/api/app", "Money"), ("/money/transfers/api/app", "Funds Transfer"),
                        ("/money/disbursements/api/app", "Disbursements"),
                        ("/money/bill-payments/api/app", "Bill Payment"),
                        ("/accounts/external/api/app", "External accounts"),
                        ("/money/settlement/api/app", "Settlement"), ("/accounts/api/app", "Account Management"),
                        ("/identity/api/app", "Identity")):
        s, js, _, _ = req(b, "GET", path)
        check(f"{path} reaches {owner} (the longest prefix wins)", s == 200 and (js or {}).get("name") == owner,
              f"{s} {js}")
    s, _, page, _ = req(b, "GET", "/money/no-such-page")
    check("a path no one draws: the Bank's 404 page, not the shell", s == 404 and not is_shell(page), str(s))
    s, _, page, _ = req(b, "GET", "/assets/index-x.css", anon=True)
    check("/assets/… comes from the frontend, without a session", s == 200 and "an asset" in page, str(s))
    s, _, _, loc = req(b, "GET", "/money/transfers/", anon=True)
    check("a trailing slash is the same page", s == 308 and loc == "/money/transfers", f"{s} {loc}")
    for old in ("/money/payments", "/money/instructions/", "/money/payments/connectivity",
                "/money/instructions/instructions"):
        s, _, _, loc = req(b, "GET", old, anon=True)
        check(f"{old}, from an app that was replaced or renamed: to Funds Transfer (308)",
              s == 308 and loc == "/money/transfers", f"{s} {loc}")
    s, _, _, _ = req(b, "POST", "/money/payments/payments", form={"amount": "1.00"})
    check("... but a form sent to the old path isn't carried anywhere (404)", s in (404, 405), str(s))
    s, _, _, _ = req(b, "GET", "/money/paymentsx")
    check("... only that path: /money/paymentsx is still Money's (404)", s == 404, str(s))

    # Deep links come back after signing in.
    s, _, _, loc = req(b, "GET", "/money/transfers?status=pending", anon=True)
    check("a deep link without a session goes to sign in",
          loc == "/identity/sign-in?return=/money/transfers%3Fstatus%3Dpending", loc)
    alice_pw = credentials(H.WEB_AUTH)[1]
    _, s, h, _ = sign_in_steps("alice", alice_pw, ret="/money/transfers?status=pending", port=b)
    loc = h.get("location", "")
    check("... and signing in through the Bank (password, then code) goes back to it",
          s == 303 and loc == "/money/transfers?status=pending", f"{s} {loc}")

    # What the Bank won't pass on.
    for path, want in (("/internal/sessions/validate", 404), ("/no-such-function", 404), ("/moneybags", 404),
                       ("/money/../identity/users", 400), ("/money/%2e%2e/identity/users", 400),
                       ("/money//payments", 400)):
        s, _, _, _ = req(b, "GET", path)
        check(f"{path}: {want}", s == want, str(s))
    s, _, _, _ = req(b, "POST", "/internal/sessions/validate", body={"session": H.SESSION},
                     headers={"authorization": f"Bearer {H.IKEYS['SESSION_CHECK_TOKEN']}"})
    check("Identity's session check isn't reachable through the Bank", s == 404, str(s))
    for host in ("payments.localhost", "transfers.localhost"):
        s, _, _, loc = req(b, "GET", "/", anon=True, headers={"host": host})
        check(f"the old app host {host} is sent to Funds Transfer on the Bank",
              s == 308 and loc == "https://bank.localhost/money/transfers", f"{s} {loc}")
    s, _, _, loc = req(b, "GET", "/", anon=True, headers={"host": "users.localhost:443"})
    check("... the old Users app's to Identity", s == 308 and loc == "https://bank.localhost/identity", f"{s} {loc}")
    s, _, page, _ = req(b, "POST", "/money/transfers/transfers", raw=b"x" * (1024 * 1024 + 1),
                        headers={"content-type": "application/x-www-form-urlencoded", "sec-fetch-site": "same-origin"})
    check("a body over 1 MiB isn't passed on (413)", s == 413, str(s))
    s, _, _, _ = req(b, "POST", "/money/transfers/api/transfers", headers={"sec-fetch-site": "cross-site"},
                     body={"amount": "1.00"})
    check("a cross-site write through the Bank is still refused by the component (403)", s == 403, str(s))

    # As Traefik asks: HTTP/2, which has no Host header. An older browser says where a write
    # is from only with Origin (no Sec-Fetch-Site), which the component compares with Host.
    def h2_sign_in(origin):
        r = subprocess.run(
            ["curl", "-sS", "--max-time", "15", "--http2-prior-knowledge", "-o", os.devnull,
             "-w", "%{http_version} %{http_code}", "-H", f"Origin: {origin}",
             "--data", "name=nobody-h2&password=not-a-password", f"http://127.0.0.1:{b}/identity/sign-in"],
            capture_output=True, text=True)
        return r.stdout.strip() or r.stderr.strip()

    got = h2_sign_in(f"http://127.0.0.1:{b}")
    check("over HTTP/2, a sign-in from our own Origin goes on to the code page (303)", got == "2 303", got)
    got = h2_sign_in("https://evil.example")
    check("... and from another site's is refused (403)", got == "2 403", got)
    sessions = ipsql("SELECT count(*) FROM sessions WHERE client_ip = '6.6.6.6'")
    sign_in_steps("bob", H.USER_PW["bob"], headers={"x-forwarded-for": "6.6.6.6"}, port=b)
    check("Identity records the address the Bank saw, not one the browser made up",
          ipsql("SELECT count(*) FROM sessions WHERE client_ip = '6.6.6.6'") == sessions
          and ipsql("SELECT client_ip FROM sessions ORDER BY id DESC LIMIT 1") == "127.0.0.1")
