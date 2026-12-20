#!/usr/bin/env python3
"""Give a test account (`identity test-account <name>`) some accounts with money in them,
through the Bank's own API, as an admin. It asks for the admin's name, password and
authenticator code (nothing is passed on the command line or stored), signs in, opens:

  - a checking account, 2,500.00 cash in
  - a savings account, 10,000.00 cash in
  - a credit card with a 5,000.00 limit, and a 125.40 purchase on it

all owned by the test account, then signs out. Everything is in the audit log as the
admin's doing. It stops if the test account already has accounts.

Run it on the server (the Bank's certificate is checked against the system's CAs):

  python3 scripts/seed-test-account.py <test-account-name>
  python3 scripts/seed-test-account.py <name> --bank https://bank.home.arpa --connect 127.0.0.1

--connect: the address to connect to, when the Bank's name doesn't resolve there; the
certificate is still checked against the Bank's name.
"""
import argparse
import getpass
import http.client
import json
import re
import socket
import ssl
import sys
import urllib.parse

LOOPBACK = ("127.0.0.1", "localhost", "::1")

OPENINGS = [
    ({"kind": "deposit", "name": "Test Checking", "account_type": "checking",
      "opening_source": "cash", "opening_amount": "2500.00"}, None),
    ({"kind": "deposit", "name": "Test Savings", "account_type": "savings",
      "opening_source": "cash", "opening_amount": "10000.00"}, None),
    ({"kind": "credit_card", "name": "Test Card", "credit_limit": "5000.00"},
     {"amount": "125.40", "text": "Test purchase"}),
]


class Bank:
    def __init__(self, url, connect, cafile=None):
        u = urllib.parse.urlsplit(url)
        # Plain http only to this computer itself (the regression's Bank): a password never
        # crosses a network unencrypted.
        self.tls = u.scheme == "https"
        if not u.hostname or not (self.tls or (u.scheme == "http" and u.hostname in LOOPBACK)):
            sys.exit("--bank must be an https:// address (http:// only for 127.0.0.1 or localhost)")
        self.host, self.port = u.hostname, u.port or (443 if self.tls else 80)
        self.origin = f"{u.scheme}://{u.netloc}"
        self.connect_to = connect or self.host
        if not self.tls and self.connect_to not in LOOPBACK:
            sys.exit("--connect must be this computer itself for http://")
        # Verifies the certificate and the name: against the system's CAs, or --cafile's.
        self.ctx = ssl.create_default_context(cafile=cafile)
        self.cookies = {}

    def request(self, method, path, form=None, body=None):
        sock = socket.create_connection((self.connect_to, self.port), timeout=30)
        if self.tls:
            c = http.client.HTTPSConnection(self.host, self.port, timeout=30, context=self.ctx)
            c.sock = self.ctx.wrap_socket(sock, server_hostname=self.host)
        else:
            c = http.client.HTTPConnection(self.host, self.port, timeout=30)
            c.sock = sock
        # A write must say it comes from the Bank's own pages.
        h = {"Sec-Fetch-Site": "same-origin", "Origin": self.origin, "Accept": "application/json"}
        if self.cookies:
            h["Cookie"] = "; ".join(f"{k}={v}" for k, v in self.cookies.items())
        data = None
        if form is not None:
            data = urllib.parse.urlencode(form).encode()
            h["Content-Type"] = "application/x-www-form-urlencoded"
        elif body is not None:
            data = json.dumps(body).encode()
            h["Content-Type"] = "application/json"
        c.request(method, path, body=data, headers=h)
        r = c.getresponse()
        text = r.read().decode("utf-8", "replace")
        for line in r.headers.get_all("Set-Cookie") or []:
            m = re.match(r"(__Host-[a-z]+)=([^;]*);(.*)", line)
            if m:
                if "Max-Age=0" in m.group(3) or not m.group(2):
                    self.cookies.pop(m.group(1), None)
                else:
                    self.cookies[m.group(1)] = m.group(2)
        c.close()
        try:
            js = json.loads(text)
        except ValueError:
            js = None
        return r.status, r.getheader("Location") or "", js

    def sign_in(self, name, password, code):
        s, loc, _ = self.request("POST", "/identity/sign-in", form={"name": name, "password": password})
        if s == 429:
            sys.exit("Too many sign-in attempts: wait a minute and try again.")
        if s != 303 or "__Host-signin" not in self.cookies:
            sys.exit(f"sign-in didn't go to the code page ({s})")
        s, loc, _ = self.request("POST", "/identity/sign-in/code", form={"code": code})
        if s != 303 or "__Host-session" not in self.cookies:
            sys.exit("Signing in was refused: the name, password or code isn't right.")

    def sign_out(self):
        self.request("POST", "/identity/sign-out", form={})


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("owner", help="the test account's name")
    p.add_argument("--bank", default="https://bank.home.arpa")
    p.add_argument("--connect", help="address to connect to (the certificate is still checked)")
    p.add_argument("--cafile", help="trust this CA instead of the system's (the regression's test CA)")
    a = p.parse_args()
    if not re.fullmatch(r"[A-Za-z0-9._@-]{1,64}", a.owner):
        sys.exit("a name is 1-64 letters, digits, '.', '_', '-' or '@'")

    bank = Bank(a.bank, a.connect, a.cafile)
    admin = input("Admin name: ").strip()
    password = getpass.getpass(f"Password for {admin}: ")
    code = input("Code from your authenticator app: ").strip()
    bank.sign_in(admin, password, code)
    del password
    try:
        s, _, js = bank.request("GET", "/accounts/api/accounts")
        if s != 200:
            sys.exit(f"can't list accounts ({s}): is {admin} an admin?")
        theirs = [r for r in js.get("rows", []) if r.get("owner") == a.owner]
        if theirs:
            sys.exit(f"{a.owner} already has {len(theirs)} account(s): nothing done.")
        for opening, then in OPENINGS:
            s, _, js = bank.request("POST", "/accounts/api/accounts", body={**opening, "owner": a.owner})
            if s != 200:
                sys.exit(f"opening {opening['name']} was refused ({s}): {(js or {}).get('message', '')}")
            print(js["message"])
            if then:
                s, _, js = bank.request("POST", f"/accounts/api/accounts/{js['id']}/charge", body=then)
                if s != 200:
                    sys.exit(f"the purchase on {opening['name']} was refused ({s}): {(js or {}).get('message', '')}")
                print(js["message"])
    finally:
        bank.sign_out()
    print(f"Done: {a.owner} has its accounts. You're signed out.")


if __name__ == "__main__":
    main()
