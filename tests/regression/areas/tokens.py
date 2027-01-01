"""Regression area "tokens": token_overlap_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


def token_overlap_tests():
    """Changing a shared token: whoever checks it accepts the old one too (`*_OLD`) until
    every caller has the new one. Everything is put back as it was afterwards."""
    start("Rotating tokens: the old one is accepted alongside the new")
    new_app, new_settle = secrets.token_urlsafe(32), secrets.token_urlsafe(32)
    corr = lambda t: {"authorization": f"Bearer {t}"}

    # The Broker: one token per app. Rotate the instruction apps' token; the others stay.
    relaunch("broker", INSTRUCTION_TOKEN=new_app, INSTRUCTION_TOKEN_OLD=H.INSTRUCTION_TOKEN)
    check("the Broker starts with a new INSTRUCTION_TOKEN and the old one as INSTRUCTION_TOKEN_OLD",
          wait_up(P["broker"]))
    check("... and says the old one is still accepted",
          "INSTRUCTION_TOKEN_OLD" in wait_log("broker", "INSTRUCTION_TOKEN_OLD"))
    for name, t in (("the old token (the instruction apps, not yet changed)", H.INSTRUCTION_TOKEN),
                    ("the new one", new_app)):
        s, _, _, _ = broker("GET", "/v1/transactions?limit=1", token=t)
        check(f"... {name} is accepted", s == 200, str(s))
    s, js, _, _ = req(P["instructions"], "GET", "/api/transfers")
    check("... so a web app still on the old token works throughout", s == 200, str(s))
    s, _, _, _ = broker("GET", "/v1/transactions?limit=1", token=secrets.token_urlsafe(32))
    check("... and any other token isn't (401)", s == 401, str(s))
    s, _, _, _ = broker("POST", "/v1/payments", token=H.ACCOUNT_TOKEN)
    check("... and another app's token can't create a payment (403)", s == 403, str(s))
    s, _, _, _ = broker("GET", "/settlement", token=H.INSTRUCTION_TOKEN)
    check("... and the old instruction token is still only theirs (no /settlement: 403)", s == 403, str(s))

    relaunch("broker", INSTRUCTION_TOKEN=new_app, INSTRUCTION_TOKEN_OLD=H.TOKEN)
    check("a Broker whose INSTRUCTION_TOKEN_OLD is the Settlement app's token doesn't start",
          stopped("broker") and "must be different" in log_of("broker"))
    relaunch("broker", INSTRUCTION_TOKEN=H.INSTRUCTION_TOKEN, INSTRUCTION_TOKEN_OLD=H.INSTRUCTION_TOKEN)
    check("... nor one whose INSTRUCTION_TOKEN_OLD is its INSTRUCTION_TOKEN",
          stopped("broker") and "INSTRUCTION_TOKEN_OLD is the same as INSTRUCTION_TOKEN" in log_of("broker"))

    relaunch("broker", INSTRUCTION_TOKEN_OLD=None, SETTLEMENT_TOKEN=new_settle, SETTLEMENT_TOKEN_OLD=H.TOKEN)
    check("the Broker starts with a new SETTLEMENT_TOKEN and SETTLEMENT_TOKEN_OLD", wait_up(P["broker"]))
    for name, t in (("old", H.TOKEN), ("new", new_settle)):
        s, _, _, _ = broker("GET", "/settlement", token=t, user=None)
        check(f"... the {name} Settlement token is accepted", s == 200, str(s))
    s, js, _, _ = req(P["settlement"], "GET", "/api/overview")
    check("... and the Settlement app, still on the old one, works", s == 200, str(s))

    # Once every caller has the new one, *_OLD goes: the old token is refused.
    relaunch("broker", INSTRUCTION_TOKEN=new_app, INSTRUCTION_TOKEN_OLD=None,
             SETTLEMENT_TOKEN=new_settle, SETTLEMENT_TOKEN_OLD=None)
    check("the Broker starts with only the new tokens", wait_up(P["broker"]))
    s, _, _, _ = broker("GET", "/v1/transactions?limit=1", token=H.INSTRUCTION_TOKEN)
    check("... and the old INSTRUCTION_TOKEN is refused (401)", s == 401, str(s))
    s, _, _, _ = broker("GET", "/settlement", token=H.TOKEN, user=None)
    check("... and so is the old SETTLEMENT_TOKEN", s == 401, str(s))
    s, _, _, _ = broker("GET", "/v1/transactions?limit=1", token=new_app)
    check("... the new one works", s == 200, str(s))
    relaunch("broker", INSTRUCTION_TOKEN=H.INSTRUCTION_TOKEN, SETTLEMENT_TOKEN=H.TOKEN)
    check("(the Broker back on the tokens the apps have)", wait_up(P["broker"]))

    # Identity: SESSION_CHECK_TOKEN, sent by the Bank and every component.
    old_check, new_check = H.IKEYS["SESSION_CHECK_TOKEN"], secrets.token_urlsafe(32)
    session = session_for("alice", USER_PW["alice"])
    validate = lambda t: ident("POST", "/internal/sessions/validate", body={"session": session},
                               headers={"authorization": f"Bearer {t}"})[0]
    relaunch("identity", SESSION_CHECK_TOKEN=new_check, SESSION_CHECK_TOKEN_OLD=old_check)
    check("Identity starts with a new SESSION_CHECK_TOKEN and the old one",
          wait_up(P["identity"]) and "SESSION_CHECK_TOKEN_OLD" in wait_log("identity", "SESSION_CHECK_TOKEN_OLD"))
    check("... it checks sessions for callers with either", [validate(old_check), validate(new_check)] == [200, 200])
    s, _, _, _ = req(P["instructions"], "GET", "/api/transfers")
    check("... so components on the old token still let people in", s == 200, str(s))
    relaunch("identity", SESSION_CHECK_TOKEN_OLD=None)
    check("... and without SESSION_CHECK_TOKEN_OLD, only the new one",
          wait_up(P["identity"]) and [validate(old_check), validate(new_check)] == [401, 200])

    # The correspondent (here, the mock): CORRESPONDENT_TOKEN.
    new_corr = secrets.token_urlsafe(32)
    relaunch("correspondent", CORRESPONDENT_TOKEN=new_corr, CORRESPONDENT_TOKEN_OLD=H.CORRESPONDENT_TOKEN)
    check("the mock correspondent starts with a new token and the old one", wait_up(P["correspondent"]))
    got = [req(P["correspondent"], "GET", "/rates", headers=corr(t))[0] for t in (H.CORRESPONDENT_TOKEN, new_corr)]
    check("... and takes calls with either", got == [200, 200], str(got))
    relaunch("correspondent", CORRESPONDENT_TOKEN_OLD=None)
    up = wait_up(P["correspondent"])
    got = [req(P["correspondent"], "GET", "/rates", headers=corr(t))[0] for t in (H.CORRESPONDENT_TOKEN, new_corr)]
    check("... and without CORRESPONDENT_TOKEN_OLD, only the new one",
          up and got == [401, 200], str(got))

    # As it was, for the areas after this one.
    relaunch("correspondent", CORRESPONDENT_TOKEN=H.CORRESPONDENT_TOKEN)
    relaunch("identity", SESSION_CHECK_TOKEN=old_check)
    up = [wait_up(P[n]) for n in ("correspondent", "identity")]
    s, _, _, _ = req(P["instructions"], "GET", "/api/transfers")
    check("(everything back on the tokens it started with)", all(up) and s == 200, f"{up} {s}")
