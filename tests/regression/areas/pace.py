"""Regression area "pace": pace_tests."""
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def pace_tests(R):
    """Starting payments is limited on the production setting: 5 a minute for one sign-in."""
    start("Payments: how often one sign-in may start one")
    bot = H.basic("regress-bot", H.USER_PW["regress-bot"])
    body = {"amount": "1.00", "currency": "USD", "debtor_account": R["Jane Doe"],
            "creditor_account": R["Acme Supplies"], "reference": "paced"}

    def post(auth, n):
        return req(P["paced"], "POST", "/api/transfers", headers={"authorization": auth},
                   body=dict(body, idempotency_key=secrets.token_hex(16), reference=f"paced {n}"))

    made = []
    for n in range(1, 6):
        s, js, _, _ = post(bot, n)
        made.append(s == 200 and (js or {}).get("step") == "created")
    check("five payments from one sign-in are accepted", all(made), str(made))
    s, js, text, _ = post(bot, 6)
    check("the sixth in that minute is refused (429), and says to wait",
          s == 429 and (js or {}).get("error") == "too_many_requests"
          and "minute" in (js or {}).get("message", "")
          and H.LAST_HEADERS.get("retry-after") == "60", f"{s} {text[:200]}")
    s, js, _, _ = post(H.WEB_AUTH, 7)
    check("another sign-in is not held up by those",
          s == 200 and (js or {}).get("step") == "created", f"{s} {js}")
    for i in broker("GET", "/v1/transactions?status=pending&limit=200")[1]:
        if str(i.get("reference", "")).startswith("paced"):
            set_status(i["id"], "cancelled")
