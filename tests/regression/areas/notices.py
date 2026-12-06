"""Regression area "notices": what the Bank tells a person about their own accounts and
payments. Each is written with the change it tells of; everyone, admins too, sees only
their own; opening the page marks them read. (Dormancy's notices are checked in the
"dormancy" area, statements' in "interest", and the 12-month pruning in "dormancy".)"""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def mine(user="regress-bot", limit=None):
    path = "/v1/notices" + (f"?limit={limit}" if limit else "")
    s, js, text, _ = broker("GET", path, user=user)
    return s, (js or {}), text


def newest_since(base, user="regress-bot", kind=None):
    """`user`'s notices made after notice `base`, newest first (of `kind`, if given)."""
    _, js, _ = mine(user)
    return [n for n in js.get("notices", []) if n["id"] > base and (kind is None or n["kind"] == kind)]


def notices_tests(R):
    start("Customer notices: told of what happens to their own accounts and payments")
    base = int(psql("SELECT coalesce(max(id), 0) FROM notices"))

    s, nora, text, _ = open_bank("Nora Notice", {"kind": "deposit", "account_type": "checking"})
    check("(a deposit for the notices)", s == 201, f"{s} {text[:200]}")
    s, pia, text, _ = open_bank("Pia Payee", {"kind": "deposit", "account_type": "checking"})
    if not (nora or {}).get("id") or not (pia or {}).get("id"):
        return
    broker("POST", f"/v1/bank-accounts/{nora['id']}/deposits", {"amount_minor": 10_000, "memo": "start"}, user="alice")

    # An admin freezes and unfreezes it: its owner is told each time.
    status = f"/v1/bank-accounts/{nora['id']}"
    s1, _, _, _ = broker("PATCH", status, {"status": "frozen"}, user="alice")
    s2, _, _, _ = broker("PATCH", status, {"status": "active"}, user="alice")
    got = newest_since(base, kind="status")
    check("an admin freezes and unfreezes a deposit: its owner gets a notice for each",
          s1 == 200 and s2 == 200 and len(got) == 2
          and "unfrozen" in got[0]["message"] and "was frozen" in got[1]["message"]
          and all(n["account_ref"] == nora["account_ref"] and not n["read"] for n in got),
          str(got)[:400])

    # A payment that can't be sent: its owner (who submitted it) is told why.
    s, t, text, _ = instr("transfer", 90_000_000_000, "USD", nora["account_ref"], pia["account_ref"], "too much")
    got = newest_since(base, kind="payment_failed")
    check("a payment that fails as it's sent: a notice saying which, how much and why",
          s == 201 and t.get("status") == "failed" and len(got) == 1
          and got[0]["instruction_id"] == t["id"] and f"Payment #{t['id']} of " in got[0]["message"]
          and f"USD from {nora['account_ref']} failed:" in got[0]["message"],
          f"{s} {str(t)[:120]} {str(got)[:300]}")

    # Given to someone else: both told, neither told who the other is.
    bob_base = int(psql("SELECT coalesce(max(id), 0) FROM notices WHERE owner = 'bob'"))
    s, _, text, _ = broker("PUT", f"/v1/bank-accounts/{pia['id']}/owner", {"owner": "bob"}, user="alice")
    old = newest_since(base, kind="owner")
    new = newest_since(bob_base, user="bob", kind="owner")
    check("an account given to someone else: its old owner and its new one are both told",
          s == 200 and len(old) == 1 and "no longer yours" in old[0]["message"]
          and len(new) == 1 and "now yours" in new[0]["message"]
          and "bob" not in old[0]["message"] and "regress-bot" not in new[0]["message"],
          f"{s} {text[:120]} {old} {new}")

    # Each sees only their own; admins too.
    _, bobs, _ = mine("bob")
    ids = {n["id"] for n in bobs.get("notices", [])}
    theirs = {n["id"] for n in newest_since(base)}
    check("bob sees his own notices, and none of regress-bot's", ids and not (ids & theirs), str(ids)[:200])
    _, alices, _ = mine("alice")
    check("... nor does an admin see anyone else's",
          not ({n["id"] for n in alices.get("notices", [])} & (theirs | ids)), str(alices)[:200])

    # The count, and reading.
    s, js, text = mine()
    s2, count, _, _ = broker("GET", "/v1/notices/unread")
    check("the unread count: the same from the list and on its own",
          s == 200 and s2 == 200 and js["unread"] == count["unread"] and count["unread"] >= len(theirs),
          f"{js.get('unread')} {count}")
    newest = js["notices"][0]["id"]
    s, js, text, _ = broker("POST", "/v1/notices/read", {"up_to": newest})
    check("opening them marks them read, up to the newest shown: none unread after",
          s == 200 and js["unread"] == 0 and all(n["read"] for n in mine()[1]["notices"]), f"{s} {text[:200]}")
    _, count, _, _ = broker("GET", "/v1/notices/unread", user="bob")
    check("... and someone else's stay unread", count.get("unread", 0) >= 1, str(count))
    s, _, _, _ = broker("POST", "/v1/notices/read", {"up_to": 0})
    s2, _, _, _ = broker("GET", "/v1/notices?limit=0")
    s3, _, _, _ = broker("GET", "/v1/notices?limit=101")
    check("a bad read or limit: 400", (s, s2, s3) == (400, 400, 400), f"{s} {s2} {s3}")
    s, _, _, _ = broker("GET", "/v1/notices", auth=True, user=None)
    s2, _, _, _ = broker("GET", "/v1/notices", user=None)
    check("no one signed in (the Settlement app, or no identity token): 403",
          s == 403 and s2 in (400, 403), f"{s} {s2}")

    # The text names accounts, never their numbers.
    numbers = psql(f"SELECT count(*) FROM notices WHERE id > {base} AND message ~ '[0-9]{{9,}}'")
    check("no notice holds a long number (an account number)", numbers == "0", numbers)

    # Through the Bank: Account Management's API, as the page and the header use it.
    b = P["bank"]
    s, js, _, _ = req(b, "GET", "/accounts/api/notices")
    check("Account Management lists the signed-in person's notices",
          s == 200 and js.get("limit") == 100 and isinstance(js.get("notices"), list)
          and all({"id", "kind", "title", "message", "at", "read"} <= set(n) for n in js["notices"]),
          f"{s} {str(js)[:200]}")
    s, js, _, _ = req(b, "GET", "/accounts/api/notices/unread")
    check("... and the header's unread count", s == 200 and isinstance(js.get("unread"), int), f"{s} {js}")
    s, js, _, _ = req(b, "GET", "/accounts/notices")
    check("... and the Notices page itself", s == 200, str(s))
