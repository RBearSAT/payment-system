"""Regression area "tls": tls_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def mlkem_group(args):
    """(ok, detail): whether a TLS client offering only X25519MLKEM768 connects with it.
    The client is the Postgres image's OpenSSL (3.5: ML-KEM), on the host's network, so the
    check doesn't depend on the host's own OpenSSL being new enough."""
    out = subprocess.run(["docker", "run", "--rm", "--network", "host", "--entrypoint", "openssl", PG_IMAGE,
                          "s_client", *args, "-groups", "X25519MLKEM768"],
                         input="", capture_output=True, text=True, encoding="utf-8", timeout=60)
    text = out.stdout + out.stderr
    line = next((l.strip() for l in text.splitlines() if "group:" in l), text.strip()[-160:])
    return "Negotiated TLS1.3 group: X25519MLKEM768" in text, line


def tls_tests():
    start("TLS")
    # The mock correspondent bank too: HTTPS only, under its own certificate.
    try:
        c = http.client.HTTPConnection("127.0.0.1", P["correspondent"], timeout=10)
        c.request("GET", "/health")
        plain = c.getresponse().status
    except (OSError, http.client.HTTPException) as e:
        plain = type(e).__name__
    check("plain HTTP to the correspondent gets no answer", plain != 200, str(plain))
    for name in ("broker", "settlement"):
        with open(os.path.join(H.WORK, f"{name}.log"), encoding="utf-8", errors="replace") as f:
            log = f.read()
        check(f"the {name} reaches the correspondent over HTTPS (no plain-HTTP warning)",
              "correspondent bank at https://" in log and "CORRESPONDENT_URL http" not in log)
    # The Broker only speaks HTTPS.
    try:
        c = http.client.HTTPConnection("127.0.0.1", P["broker"], timeout=10)
        c.request("GET", "/health")
        plain = c.getresponse().status
    except (OSError, http.client.HTTPException) as e:
        plain = type(e).__name__
    check("plain HTTP to the Broker gets no answer", plain != 200, str(plain))
    # Its certificate is only trusted through our CA.
    try:
        c = http.client.HTTPSConnection("127.0.0.1", P["broker"], timeout=10,
                                        context=ssl.create_default_context())
        c.request("GET", "/health")
        public = c.getresponse().status
    except ssl.SSLCertVerificationError:
        public = "verify failed"
    check("the Broker's certificate isn't trusted without our CA", public == "verify failed", str(public))
    ours = ssl.create_default_context(cafile=os.path.join(H.CERTS, "ca.crt"))
    try:
        with socket.create_connection(("127.0.0.1", P["broker"]), timeout=10) as raw:
            with ours.wrap_socket(raw, server_hostname="evil.example"):
                wrong_name = "connected"
    except ssl.SSLCertVerificationError:
        wrong_name = "verify failed"
    check("nor under a name it doesn't carry", wrong_name == "verify failed", wrong_name)
    # An app that trusts another CA can't reach the Broker: its connectivity check says so,
    # and its log says why.
    s, js, _, _ = req(P["othercak"], "GET", "/status")
    with open(os.path.join(H.WORK, "othercak.log"), encoding="utf-8") as f:
        log = f.read().lower()
    check("an app that trusts another CA can't reach the Broker",
          s == 200 and not js["broker"]["reachable"] and "certificate" in log, str(s))
    s, js, _, _ = req(P["instructions"], "GET", "/status")
    check("the apps reach it over HTTPS", s == 200 and js["broker"]["reachable"]
          and js["broker"]["url"].startswith("https://"), str(js and js["broker"]))
    # Postgres: the Broker's connections are TLS, and plain ones are refused.
    rows = psql("SELECT s.ssl FROM pg_stat_ssl s JOIN pg_stat_activity a USING (pid) "
                "WHERE a.client_addr IS NOT NULL AND a.datname = 'payments'").split()
    check("every Broker connection to Postgres uses TLS", rows and all(r == "t" for r in rows), str(rows))
    out = subprocess.run(["docker", "exec", "-e", "PGPASSWORD=regress", DB_CONTAINER, "psql",
                          "host=127.0.0.1 user=payments dbname=payments sslmode=disable", "-tAc", "SELECT 1"],
                         capture_output=True, text=True, encoding="utf-8")
    check("Postgres refuses a connection without TLS", out.returncode != 0 and "no encryption" in out.stderr,
          out.stderr.strip()[:160])
    out = subprocess.run(["docker", "exec", "-e", "PGPASSWORD=regress", DB_CONTAINER, "psql",
                          "host=127.0.0.1 user=payments dbname=payments sslmode=require", "-tAc",
                          "SELECT version FROM pg_stat_ssl WHERE pid = pg_backend_pid()"],
                         capture_output=True, text=True, encoding="utf-8")
    check("and takes one with TLS 1.2 or newer", out.returncode == 0 and out.stdout.strip() in ("TLSv1.2", "TLSv1.3"),
          out.stdout.strip() or out.stderr.strip()[:160])
    # Post-quantum key exchange: a client offering only the hybrid X25519MLKEM768 still gets
    # in, to Postgres (ssl_groups, PostgreSQL 18) and to the Broker (rustls on aws-lc-rs).
    check("Postgres negotiates the post-quantum key exchange X25519MLKEM768",
          *mlkem_group(["-starttls", "postgres", "-connect", f"127.0.0.1:{DB_PORT}"]))
    check("and so does the Broker", *mlkem_group(["-connect", f"127.0.0.1:{P['broker']}"]))
    # The web apps' own HTTPS (Kubernetes: Traefik and the Money hub connect to them).
    try:
        c = http.client.HTTPConnection("127.0.0.1", P["tlsapp"], timeout=10)
        c.request("GET", "/health")
        plain = c.getresponse().status
    except (OSError, http.client.HTTPException) as e:
        plain = type(e).__name__
    check("an app with TLS_CERT gets no answer over plain HTTP", plain != 200, str(plain))
    s, js, _, _ = req(P["tlsapp"], "GET", "/api/app")
    check("... and serves its API over HTTPS, trusted through our CA", s == 200 and js and js.get("name"), str(s))
    names = {}
    for name in ("instruction-app", "instruction-app.payment-system.svc", "account-app"):
        try:
            with socket.create_connection(("127.0.0.1", P["tlsapp"]), timeout=10) as raw:
                with ours.wrap_socket(raw, server_hostname=name):
                    names[name] = "ok"
        except ssl.SSLCertVerificationError:
            names[name] = "verify failed"
    check("each app's certificate carries its own name, not another app's",
          names == {"instruction-app": "ok", "instruction-app.payment-system.svc": "ok",
                    "account-app": "verify failed"},
          str(names))
    s, js, _, _ = req(P["tlshub"], "GET", "/api/overview")
    ups = [c["up"] for c in (js or {}).get("cards", [])]
    check("the Money hub checks the apps' /health over HTTPS", s == 200 and len(ups) == 6 and all(ups), str(ups))
    hub_env = dict(os.environ, BROKER_URL=f"https://127.0.0.1:{P['broker']}", PORT="13198", MONEY_TOKEN=H.MONEY_TOKEN,
                   BROKER_CA=os.path.join(H.CERTS, "ca.crt"),
                   INSTRUCTIONS_INTERNAL_URL=f"https://127.0.0.1:{P['tlsapp']}",
                   DISBURSEMENTS_INTERNAL_URL=f"http://127.0.0.1:{P['disbursements']}",
                   ACCOUNTS_INTERNAL_URL=f"http://127.0.0.1:{P['accounts']}",
                   SETTLEMENT_INTERNAL_URL=f"http://127.0.0.1:{P['settlement']}")
    out = subprocess.run([os.path.join(BIN, "money-app" + EXE)], env=hub_env, capture_output=True, text=True,
                         timeout=30)
    check("a hub with some https and some http app URLs refuses to start",
          out.returncode != 0 and "INTERNAL_URL" in (out.stdout + out.stderr), (out.stdout + out.stderr)[-200:])

    # A client that never finishes its request headers ("slowloris") is cut off after the
    # header timeout (10 s), on plain HTTP and on HTTPS. Both run at once.
    def slow_client(port, tls, out):
        started = time.monotonic()
        try:
            raw = socket.create_connection(("127.0.0.1", port), timeout=25)
            s = ours.wrap_socket(raw, server_hostname="127.0.0.1") if tls else raw
            s.sendall(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Slow: ")
            reply = s.recv(64)
            out[port] = ("closed" if reply == b"" or reply.startswith(b"HTTP/1.1 408") else repr(reply[:20]),
                         time.monotonic() - started)
        except socket.timeout:
            out[port] = ("still open after 25 s", time.monotonic() - started)
        except OSError as e:
            out[port] = (f"closed ({type(e).__name__})", time.monotonic() - started)
    slow = {}
    threads = [threading.Thread(target=slow_client, args=(P["accounts"], False, slow)),
               threading.Thread(target=slow_client, args=(P["broker"], True, slow))]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    for port, label in ((P["accounts"], "a web app"), (P["broker"], "the Broker (HTTPS)")):
        what, secs = slow[port]
        check(f"{label} drops a client that never finishes its headers (~10 s)",
              what.startswith("closed") and 8 <= secs <= 20, f"{what} after {secs:.1f} s")
    c = http.client.HTTPConnection("127.0.0.1", P["accounts"], timeout=10)
    c.request("GET", "/health")
    hsts = c.getresponse().getheader("strict-transport-security") or ""
    check("the web apps tell browsers to use only HTTPS (HSTS), subdomains too",
          hsts.startswith("max-age=") and "includeSubDomains" in hsts, repr(hsts))

    # A web app told to use HTTPS without a CA won't start.
    e = dict(os.environ, BROKER_URL=f"https://127.0.0.1:{P['broker']}", PORT="13199",
             INSTRUCTION_TOKEN=H.INSTRUCTION_TOKEN)
    e.pop("BROKER_CA", None)
    out = subprocess.run([os.path.join(BIN, "instruction-app" + EXE)], env=e, capture_output=True, text=True,
                         timeout=30)
    check("an app with an https Broker URL but no BROKER_CA refuses to start",
          out.returncode != 0 and "BROKER_CA" in (out.stdout + out.stderr), (out.stdout + out.stderr)[-200:])
