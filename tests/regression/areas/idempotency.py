"""Regression area "idempotency": idempotency_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def idempotency_tests(R):
    start("Instructions: idempotency keys")
    body = {"amount_minor": 4_321, "currency": "USD", "debtor_account": R["Jane Doe"],
            "creditor_account": R["Acme Supplies"], "reference": "idempotent"}
    s, _, text, _ = broker("POST", "/v1/payments", body, headers={"idempotency-key": None})
    check("no Idempotency-Key: refused (400), saying why", s == 400 and "Idempotency-Key" in text, f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", "/v1/payments", body, headers={"idempotency-key": "too-short"})
    check("... nor one too short to be random (400)", s == 400 and "16 to 64" in text, f"{s} {text[:160]}")
    key = secrets.token_hex(16)
    s1, first, text, _ = broker("POST", "/v1/payments", body, headers={"idempotency-key": key})
    check("a new key: created (201)", s1 == 201 and "idempotent-replayed" not in LAST_HEADERS, f"{s1} {text[:160]}")
    s2, again, text, _ = broker("POST", "/v1/payments", body, headers={"idempotency-key": key})
    check("the same request again: the same instruction (200, Idempotent-Replayed), nothing new",
          s2 == 200 and LAST_HEADERS.get("idempotent-replayed") == "true"
          and again and first and again["id"] == first["id"], f"{s2} {text[:160]}")
    n = psql("SELECT count(*) FROM payment_instructions WHERE reference = 'idempotent'")
    check("... one instruction in the database", n == "1", n)
    s, _, text, _ = broker("POST", "/v1/payments", dict(body, amount_minor=4_322), headers={"idempotency-key": key})
    check("the same key for a different request: refused (409), naming the first",
          s == 409 and first and f"#{first['id']}" in text, f"{s} {text[:160]}")
    made_for = datetime.date.fromisoformat(first["payment_date"])
    s, again, text, _ = broker("POST", "/v1/payments", dict(body, payment_date=str(made_for)),
                               headers={"idempotency-key": key})
    check("the same key, naming the date it was made for: the same instruction (200)",
          s == 200 and again and again["id"] == first["id"], f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", "/v1/payments", dict(body, payment_date=str(add_weekdays(made_for, 1))),
                           headers={"idempotency-key": key})
    check("... for another payment date: refused (409), not answered with the first",
          s == 409 and f"#{first['id']}" in text, f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", "/v1/transfers", body, headers={"idempotency-key": key})
    check("... or at another type's path (409)", s == 409, f"{s} {text[:160]}")
    s, _, text, _ = broker("POST", "/v1/payments", dict(body, debtor_account="ACC-99999999"),
                           headers={"idempotency-key": "refused-first-time-0001"})
    s2, ok, text2, _ = broker("POST", "/v1/payments", dict(body, reference="idempotent, fixed"),
                              headers={"idempotency-key": "refused-first-time-0001"})
    check("a refused request keeps nothing: its key works for the corrected one",
          s == 400 and s2 == 201, f"{s} {s2} {text2[:160]}")

    # The same key five times at once: one instruction, and every answer names it.
    key2, out = secrets.token_hex(16), []
    racing = dict(body, reference="idempotent race")

    def go():
        s, js, _, _ = broker("POST", "/v1/payments", racing, headers={"idempotency-key": key2})
        out.append((s, (js or {}).get("id")))
    ts = [threading.Thread(target=go) for _ in range(5)]
    [t.start() for t in ts]
    [t.join() for t in ts]
    n = psql("SELECT count(*) FROM payment_instructions WHERE reference = 'idempotent race'")
    check("five at once with one key: one instruction, one 201, and the same id in every answer",
          n == "1" and sorted(s for s, _ in out) == [200, 200, 200, 200, 201] and len({i for _, i in out}) == 1,
          f"{n} {out}")

    # Abroad: the same key and quote again gets the payment back, not "the quote was used".
    s, q, text, _ = quote(R["Jane Doe"], R["Belgique SA"], receive=1_234)
    fx_body = {"amount_minor": 1_234, "currency": "EUR", "debtor_account": R["Jane Doe"],
               "creditor_account": R["Belgique SA"], "reference": "idempotent abroad",
               "fx_quote_id": (q or {}).get("id")}
    key3 = secrets.token_hex(16)
    s1, p1, _, _ = broker("POST", "/v1/payments", fx_body, headers={"idempotency-key": key3})
    s2, p2, text, _ = broker("POST", "/v1/payments", fx_body, headers={"idempotency-key": key3})
    check("a payment abroad sent twice with its key: the same payment, its quote used once",
          s1 == 201 and s2 == 200 and p1["id"] == p2["id"], f"{s1} {s2} {text[:160]}")
    s, _, text, _ = broker("POST", "/v1/payments", fx_body)
    check("... while a new key with that used quote is refused as before",
          s == 409 and "quote" in text, f"{s} {text[:160]}")

    # The web form: the page's key (a UUID it makes) turns a second submit (a double
    # click, a retry) into the same instruction.
    k = str(uuid.uuid4())
    form = {"amount": "12.34", "currency": "USD", "debtor_account": R["Jane Doe"],
            "creditor_account": R["Acme Supplies"], "reference": "web idempotent", "idempotency_key": k}
    s1, j1, _, _ = req(P["instructions"], "POST", "/api/transfers", body=form)
    s2, j2, _, _ = req(P["instructions"], "POST", "/api/transfers", body=form)
    n = psql("SELECT count(*) FROM payment_instructions WHERE reference = 'web idempotent'")
    check("the same form sent twice: one instruction, and both lead to it",
          s1 == s2 == 200 and j1.get("id") and j1["id"] == j2.get("id") and n == "1", f"{s1} {s2} {j1} {j2} {n}")
    bare = {"amount": "1.00", "currency": "USD", "debtor_account": R["Jane Doe"],
            "creditor_account": R["Acme Supplies"], "reference": "replay without a key"}
    s1, j1, _, _ = req(P["instructions"], "POST", "/api/transfers", body=bare)
    s2, j2, _, _ = req(P["instructions"], "POST", "/api/transfers", body=bare)
    n = psql("SELECT count(*) FROM payment_instructions WHERE reference = 'replay without a key'")
    check("the same form twice, with no idempotency key: both refused, and nothing is made",
          s1 == s2 == 400 and "idempotency_key" in (j1 or {}).get("message", "")
          and "idempotency_key" in (j2 or {}).get("message", "") and n == "0", f"{s1} {s2} {j1} {j2} {n}")
    s, j, _, _ = req(P["instructions"], "POST", "/api/transfers",
                     body=dict(bare, idempotency_key="too-short", reference="short key"))
    check("... and a key too short to be random is refused too (400)",
          s == 400 and "16 to 64" in (j or {}).get("message", ""), f"{s} {j}")
    for ref in ("idempotent", "idempotent, fixed", "idempotent race", "idempotent abroad", "web idempotent"):
        for i in broker("GET", "/v1/transactions?status=pending&limit=200")[1]:
            if i["reference"] == ref:
                set_status(i["id"], "cancelled")
