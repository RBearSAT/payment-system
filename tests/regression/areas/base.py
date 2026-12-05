"""Regression area "base": fund_big, ok_open, mask, accounts_tests, instruction_tests."""
# Shared state and helpers. What some function reassigns is read through H (H.SESSION),
# so every module sees the current value.
from ..harness import *  # noqa: F401,F403
from .. import harness as H  # noqa: F401


FAR = TODAY.year + 4


def fund_big(account_ref, minor):
    """More than a cash deposit may be (for the rails' edge amounts): straight into the
    ledger, balanced against GL:cash."""
    psql("WITH e AS (INSERT INTO ledger_entries (kind, actor, memo) VALUES ('cash_deposit', 'regression', "
         f"'edge amounts') RETURNING id) INSERT INTO ledger_lines (entry_id, account, currency, amount_minor) "
         f"SELECT id, '{account_ref}', 'USD', {minor} FROM e UNION ALL SELECT id, 'GL:cash', 'USD', -{minor} FROM e")


def ok_open(label, name, details, currency=None, expect_mask=None):
    s, js, text, _ = open_ext(name, details, currency)
    good = s == 201 and js and re.fullmatch(r"EXT-\d{8}", js.get("account_ref", ""))
    if good and expect_mask is not None:
        good = js["details"]["number_masked"] == expect_mask
    check(f"open {label}", good, f"{s} {text[:160]}")
    return js if s == 201 else None


def mask(n):
    n = n.replace(" ", "").upper()
    return "X" * len(n) if len(n) <= 4 else "X" * (len(n) - 4) + n[-4:]


def accounts_tests():
    A = {}
    start("Accounts: the Bank's own (ACC-)")
    for name, typ in (("Jane Doe", "checking"), ("Sam Saver", "savings"), ("Frozen Fiona", "checking")):
        s, js, text, _ = open_bank(name, {"kind": "deposit", "account_type": typ})
        good = (s == 201 and re.fullmatch(r"ACC-\d{8}", js["account_ref"]) and js["kind"] == "deposit"
                and js["currency"] == "USD" and js["status"] == "active"
                and js["details"]["routing_number"] == BANK_ROUTING and js["details"]["account_type"] == typ
                and re.fullmatch(r"X{6}\d{4}", js["details"]["number_masked"]))
        check(f"open a {typ} deposit: ACC-, USD, at the Bank's routing number, 10-digit number masked", good,
              f"{s} {text[:200]}")
        A[name] = js if s == 201 else None
    s, js, text, _ = open_bank("Carla Card", {"kind": "credit_card", "credit_limit_minor": 500000})
    exp_year = TODAY.year + 4
    good = (s == 201 and js["kind"] == "credit_card" and js["details"]["credit_limit_minor"] == 500000
            and js["details"]["card_exp_month"] == TODAY.month and js["details"]["card_exp_year"] == exp_year
            and re.fullmatch(r"X{12}\d{4}", js["details"]["number_masked"]))
    check("issue a credit card: its limit kept, expiring in 4 years, 16-digit number masked", good,
          f"{s} {text[:200]}")
    A["Carla Card"] = js if s == 201 else None
    if A["Sam Saver"]:
        fund_big(A["Sam Saver"]["account_ref"], 2_000_000_000_00)
    fps = psql("SELECT count(DISTINCT fingerprint) || ' ' || count(*) FROM bank_accounts").split()
    check("every issued number is different (its fingerprint is unique)", fps[0] == fps[1] == str(len(A)), str(fps))
    seqs = psql("SELECT count(*) FROM pg_class WHERE relkind = 'S' AND relname IN "
                "('bank_account_number_seq', 'bank_card_serial_seq')")
    check("... and no counter says what they are", seqs == "0", seqs)

    def bank_refused(label, details, name="X", contains=None):
        s, _, text, _ = open_bank(name, details)
        check(f"refuse {label} (400)", s == 400 and (not contains or contains.lower() in text.lower()),
              f"{s} {text[:160]}")
    bank_refused("a deposit of type 'business'", {"kind": "deposit", "account_type": "business"})
    bank_refused("a credit limit of 0", {"kind": "credit_card", "credit_limit_minor": 0}, contains="limit")
    bank_refused("a credit limit over $10m", {"kind": "credit_card", "credit_limit_minor": 1_000_000_001},
                 contains="limit")
    bank_refused("an external kind as a Bank account", {"kind": "us_bank", "routing_number": "021000021",
                                                         "account_number": "123456789", "account_type": "checking"})
    bank_refused("a Bank account without a holder", {"kind": "deposit", "account_type": "checking"}, name=" ")

    start("Accounts: external (EXT-), every kind")
    us = [("Acme Supplies", "011000015", "5550001", "checking"),
          ("Pat Payee", "021000021", "123456789", "checking"),
          ("Sid Savings", "026009593", "00012345678901234", "savings"),
          ("Frozen Fred", "111000025", "4444333322", "checking"),
          ("City Power Bank", "021000021", "7770001112", "checking"),
          ("Water Co Bank", "026009593", "8880002223", "checking")]
    for name, rt, num, typ in us:
        A[name] = ok_open(f"US {typ} ({len(num)}-digit)", name,
                          {"kind": "us_bank", "routing_number": rt, "account_number": num,
                           "account_type": typ}, expect_mask=mask(num))
        PLAIN.add(num)
    a = A["Pat Payee"]
    check("US: routing number shown in full, account type kept",
          a["details"]["routing_number"] == "021000021" and a["details"]["account_type"] == "checking")
    check("US: currency fixed to USD, kind us_bank", a["currency"] == "USD" and a["kind"] == "us_bank")
    for name, sc, num in [("Oliver Smith", "12-34-56", "31415926"), ("Thames Lettings", "200000", "55779911"),
                          ("Close Me UK", "40 47 84", "70123456")]:
        A[name] = ok_open(f"UK ({sc!r})", name, {"kind": "uk_bank", "sort_code": sc, "account_number": num},
                          expect_mask=mask(num))
        PLAIN.add(num)
    o = A["Oliver Smith"]
    check("UK: sort code stored without separators", o["details"]["sort_code"] == "123456")
    check("UK: a foreign bank account paid by Bacs, in GBP",
          o["kind"] == "foreign_bank" and o["details"]["scheme"] == "bacs" and o["currency"] == "GBP", str(o))
    ibans = [("Jürgen Müller", "DE89 3704 0044 0532 0130 00", "COBADEFFXXX", "DE"),
             ("Café Lumière", "FR1420041010050500013M02606", None, "FR"),
             ("Nederland BV", "nl91abna0417164300", "ABNANL2A", "NL"),
             ("España SL", "ES9121000418450200051332", None, "ES"),
             ("Italia SpA", "IT60X0542811101000000123456", None, "IT"),
             ("Belgique SA", "BE68539007547034", None, "BE")]
    for name, iban, bic, country in ibans:
        d = {"kind": "eu_bank", "iban": iban}
        if bic:
            d["bic"] = bic
        A[name] = ok_open(f"EU {country}" + (" with BIC" if bic else " without BIC"), name, d,
                          expect_mask=mask(iban))
        PLAIN.add(iban.replace(" ", "").upper())
        if A[name]:
            check(f"EU {country}: country detected", A[name]["details"]["country"] == country)
    check("EU: name with accents kept exactly", A["Jürgen Müller"] and A["Jürgen Müller"]["name"] == "Jürgen Müller")
    check("EU: BIC shown in full", A["Jürgen Müller"]["details"]["bic"] == "COBADEFFXXX")
    c = A["Café Lumière"]
    check("EU: a foreign bank account paid by SEPA, in EUR",
          c["kind"] == "foreign_bank" and c["details"]["scheme"] == "sepa" and c["currency"] == "EUR", str(c))
    A["Maple Ltd"] = ok_open("wire (Canada, CAD)", "Maple Ltd", {"kind": "other_bank", "country": "CA",
                                                                 "bic": "ROYCCAT2", "account_number": "0001234567"},
                             "CAD", expect_mask=mask("0001234567"))
    PLAIN.add("0001234567")
    m = A["Maple Ltd"]
    check("wire: scheme wire, country and BIC kept", m and m["details"]["scheme"] == "wire"
          and m["details"]["country"] == "CA" and m["details"]["bic"] == "ROYCCAT2", str(m))
    # Cards are bills: a card issued elsewhere is added under Bills, never as an EXT- account.
    for num in ("4242 4242 4242 4242", "378282246310005", BANK_BIN + "00000014", "4242424242424241"):
        refused(f"an external card ({num[:4]}…): it's a bill now", "X",
                {"kind": "card", "card_number": num, "exp_month": 12, "exp_year": FAR}, "USD",
                contains="add it under Bills", secret=num.replace(" ", ""))

    start("Accounts: external refusals")
    refused("bad routing checksum", "X", {"kind": "us_bank", "routing_number": "021000022",
                                          "account_number": "123456700", "account_type": "checking"})
    refused("routing number of 8 digits", "X", {"kind": "us_bank", "routing_number": "02100002",
                                                "account_number": "123456700", "account_type": "checking"})
    refused("US account of 3 digits", "X", {"kind": "us_bank", "routing_number": "021000021",
                                            "account_number": "123", "account_type": "checking"}, secret="123")
    refused("US account of 18 digits", "X", {"kind": "us_bank", "routing_number": "021000021",
                                             "account_number": "123456789012345678", "account_type": "checking"},
            secret="123456789012345678")
    refused("US account with letters", "X", {"kind": "us_bank", "routing_number": "021000021",
                                             "account_number": "12345ABC9", "account_type": "checking"},
            secret="12345ABC9")
    refused("US account type 'business'", "X", {"kind": "us_bank", "routing_number": "021000021",
                                                "account_number": "123456700", "account_type": "business"})
    refused("US account in EUR", "X", {"kind": "us_bank", "routing_number": "021000021",
                                       "account_number": "123456700", "account_type": "checking"}, "EUR")
    refused("sort code of 5 digits", "X", {"kind": "uk_bank", "sort_code": "12-34-5", "account_number": "12345678"})
    refused("UK account of 7 digits", "X", {"kind": "uk_bank", "sort_code": "123456", "account_number": "1234567"},
            secret="1234567")
    refused("UK account in EUR", "X", {"kind": "uk_bank", "sort_code": "123456", "account_number": "12345678"},
            "EUR", contains="GBP")
    refused("IBAN with a bad checksum", "X", {"kind": "eu_bank", "iban": "DE89370400440532013001"},
            secret="DE89370400440532013001")
    refused("IBAN of the wrong length", "X", {"kind": "eu_bank", "iban": "DE8937040044053201300"})
    refused("UK IBAN as an EU account", "X", {"kind": "eu_bank", "iban": "GB29NWBK60161331926819"})
    refused("US-style IBAN country", "X", {"kind": "eu_bank", "iban": "US12345678901234567890"})
    refused("BIC of 7 characters", "X", {"kind": "eu_bank", "iban": "DE02120300000000202051", "bic": "COBADEF"})
    refused("EU account in USD", "X", {"kind": "eu_bank", "iban": "DE02120300000000202051"}, "USD")
    refused("a wire account in GBP", "X", {"kind": "other_bank", "country": "CA", "bic": "ROYCCAT2",
                                           "account_number": "0001234568"}, "GBP", contains="wire")
    refused("a wire account in a SEPA country", "X", {"kind": "other_bank", "country": "DE", "bic": "COBADEFF",
                                                      "account_number": "0001234568"}, "CAD")
    s, js, _, _ = open_ext("Lower Case", {"kind": "other_bank", "country": "CA", "bic": "ROYCCAT2",
                                          "account_number": "0004012888"}, " cad ")
    check("lowercase currency is normalised to CAD", s == 201 and js["currency"] == "CAD", f"{s} {js}")
    PLAIN.add("0004012888")
    refused("currency of 4 letters", "X", {"kind": "other_bank", "country": "CA", "bic": "ROYCCAT2",
                                           "account_number": "0006011000"}, "CADX")
    refused("unknown kind", "X", {"kind": "crypto", "wallet": "abc"})
    refused("a Bank kind as an external account", "X", {"kind": "deposit", "account_type": "checking"})
    refused("empty holder name", "", {"kind": "uk_bank", "sort_code": "123456", "account_number": "12345678"})
    refused("blank holder name", "   ", {"kind": "uk_bank", "sort_code": "123456", "account_number": "12345678"})
    s, _, text, _ = broker("POST", "/v1/external-accounts",
                           raw=('{"name":"X","details":{"kind":"us_bank","routing_number":"021000021",'
                                '"account_number":4111111111111111,"account_type":"checking"}}').encode())
    check("refuse an account number sent as a JSON number, without echoing it (400)",
          s == 400 and "4111111111111111" not in text, text[:160])
    s, _, text, _ = broker("POST", "/v1/external-accounts", raw=b'{not json')
    check("refuse malformed JSON (400)", s == 400, text[:120])
    s, _, text, _ = broker("POST", "/v1/external-accounts",
                           raw='{"name":"Zo\\u00eb","details":{"kind":"uk_bank",'
                               '"sort_code":"309634","account_number":"12121212"}}'.encode())
    check("accept a JSON \\u escape in the name", s == 201 and json.loads(text)["name"] == "Zoë", text[:120])
    A["Zoe"] = json.loads(text) if s == 201 else None
    PLAIN.add("12121212")

    start("Accounts: the biller directory")
    s, js, _, _ = broker("GET", "/v1/billers", user="alice")
    check("the directory starts empty (the regression adds its own billers)", s == 200 and js == [], str(js)[:160])
    cp_bank = {"routing_number": "021000021", "account_number": "7770001112", "account_type": "checking"}
    s, cp, text, _ = add_biller("City Power", "utility", addr(" 1  Grid Way "), bank=cp_bank, user="alice")
    check("an admin adds a biller with bank details: paid by ACH, shared, its number masked, the address tidied",
          s == 201 and cp["paid_by"] == "ach" and cp["bank"]["number_masked"] == "XXXXXX1112"
          and cp["bank"]["routing_number"] == "021000021" and cp["address"]["line1"] == "1 Grid Way"
          and "added_by" not in cp and "7770001112" not in text, f"{s} {text[:200]}")
    B["City Power"] = cp if s == 201 else None
    s, js, text, _ = broker("GET", f"/v1/billers/{cp['id']}")
    check("... a user sees it, without its bank details or who added it",
          s == 200 and js["paid_by"] == "ach" and "bank" not in js and "added_by" not in js
          and "1112" not in text, text[:200])
    s, _, text, _ = add_biller("Gas Co", "utility", addr("2 Pipe St"), bank=cp_bank)
    check("a user can't give a biller bank details (403)", s == 403 and "only admins" in text
          and "7770001112" not in text, f"{s} {text[:120]}")
    s, wc, text, _ = add_biller("Water Co", "utility", addr("8 Reservoir Rd", "Lakeview", "or", "97630"))
    check("a user adds a biller with only its mailing address: paid by check",
          s == 201 and wc["paid_by"] == "check" and wc["address"]["state"] == "OR" and "bank" not in wc,
          f"{s} {text[:200]}")
    check("... and its row says it's private to them", psql(
        f"SELECT added_by FROM billers WHERE id = {wc['id'] if s == 201 else 0}") == "regress-bot")
    B["Water Co"] = wc if s == 201 else None
    s, js, _, _ = add_biller("Erstwhile Cards", "card_issuer", addr("PO Box 2200", "Wilmington", "DE", "19801"))
    B["Erstwhile Cards"] = js if s == 201 else None
    check("... and a card issuer", s == 201 and js["category"] == "card_issuer", str(s))

    def biller_refused(label, body, status=400, contains=None, user="regress-bot"):
        s, _, text, _ = broker("POST", "/v1/billers", body, user=user)
        check(f"refuse {label} ({status})", s == status and (not contains or contains.lower() in text.lower()),
              f"{s} {text[:160]}")
    good = {"name": "Gas Co", "category": "utility", "address": addr("2 Pipe St")}
    biller_refused("a biller with no address", {"name": "Gas Co", "category": "utility"})
    biller_refused("a state that isn't one", dict(good, address=addr("2 Pipe St", state="XX")), contains="state")
    biller_refused("a ZIP code of 4 digits", dict(good, address=addr("2 Pipe St", postal_code="6270")),
                   contains="ZIP")
    biller_refused("a street address that's blank", dict(good, address=addr("  ")), contains="street")
    biller_refused("a one-letter name", dict(good, name="G"), contains="at least 2")
    biller_refused("an unknown kind of biller", dict(good, category="casino"))
    biller_refused("bank details outside `bank`", dict(good, routing_number="021000021"))
    biller_refused("the same biller again (another case, same ZIP)",
                   dict(good, name="water co", address=addr("9 Other Rd", "Lakeview", "OR", "97630")),
                   status=409, contains=f"biller {wc['id']}")
    biller_refused("a biller at this Bank", dict(good, bank=dict(cp_bank, routing_number=BANK_ROUTING)),
                   contains="this Bank", user="alice")
    s, js, _, _ = add_biller("Water Co", "utility", addr("1 Main St", "Salem", "OR", "97301"))
    check("... but a same-named biller elsewhere is another biller", s == 201 and js["id"] != wc["id"], str(s))
    B["Water Co Salem"] = js if s == 201 else None

    s, js, _, _ = broker("GET", "/v1/billers?q=POWER")
    check("search: part of the name, any case", s == 200 and [b["name"] for b in js] == ["City Power"], str(js)[:160])
    s, js, _, _ = broker("GET", "/v1/billers?q=water")
    check("... each with its city, to tell same-named billers apart",
          s == 200 and sorted(b["address"]["city"] for b in js) == ["Lakeview", "Salem"], str(js)[:200])
    s, js, _, _ = broker("GET", "/v1/billers?q=er")
    names = [b["name"] for b in js] if s == 200 else []
    check("... names that start with it first, then the rest by name",
          names == ["Erstwhile Cards", "City Power", "Water Co", "Water Co"], str(names))
    s, _, text, _ = broker("GET", "/v1/billers?q=w")
    check("... at least two characters (400)", s == 400 and "at least 2" in text, f"{s} {text[:120]}")
    s, js, _, _ = broker("GET", "/v1/billers?q=%25%25")
    check("... a % is a %, not a wildcard", s == 200 and js == [], str(js)[:120])
    s, _, _, _ = broker("GET", "/v1/billers")
    check("a user can't list the whole directory, only search it (403)", s == 403, str(s))
    s, js, _, _ = broker("GET", "/v1/billers", user="alice")
    check("an admin lists it all, by name", s == 200 and [b["name"] for b in js][:1] == ["City Power"]
          and len(js) == 4, str([b["name"] for b in js]))

    start("Billers: private until electronic")
    s, js, _, _ = broker("GET", "/v1/billers?q=water", user="bob")
    check("someone else's check-only biller isn't found (only shared ones and your own are)",
          s == 200 and js == [], str(js)[:160])
    s, js, _, _ = broker("GET", "/v1/billers?q=power", user="bob")
    check("... a shared one is", s == 200 and [b["id"] for b in js] == [cp["id"]], str(js)[:160])
    s, _, _, _ = broker("GET", f"/v1/billers/{wc['id']}", user="bob")
    check("... nor fetched (404, as if it weren't there)", s == 404, str(s))
    s, _, text, _ = open_bill(wc["id"], "BOB-W-1", user="bob")
    check("... nor used for a bill (400, the same words as a missing one)",
          s == 400 and "isn't in the directory" in text, f"{s} {text[:120]}")
    s, bwc, text, _ = add_biller("Water Co", "utility", addr("8 Reservoir Rd", "Lakeview", "OR", "97630"), user="bob")
    check("bob adds the same biller: his own private copy, and nothing says someone else has one",
          s == 201 and bwc["id"] != wc["id"] and f"biller {wc['id']}" not in text, f"{s} {text[:160]}")
    B["Bob Water Co"] = bwc if s == 201 else None
    s, _, text, _ = add_biller("WATER CO", "utility", addr("1 Other St", "Lakeview", "OR", "97630"), user="bob")
    check("... but not twice (409, naming his own)", s == 409 and f"biller {bwc['id']}" in text, f"{s} {text[:120]}")
    s, js, _, _ = broker("GET", "/v1/billers?q=water", user="bob")
    check("... and his search finds only his", s == 200 and [b["id"] for b in js] == [bwc["id"]], str(js)[:160])
    s, js, _, _ = broker("GET", "/v1/billers?mine=true", user="bob")
    check("mine=true: the billers he added that are still private", s == 200
          and [b["id"] for b in js] == [bwc["id"]] and "added_by" not in js[0], str(js)[:160])
    s, js, _, _ = broker("GET", "/v1/billers?mine=true")
    check("... regress-bot's are theirs, not the shared one", s == 200
          and sorted(b["name"] for b in js) == ["Erstwhile Cards", "Water Co", "Water Co"], str(js)[:200])
    s, _, text, _ = broker("GET", "/v1/billers?mine=true&q=water")
    check("... one of q, mine and review at a time (400)", s == 400, f"{s} {text[:120]}")
    s, _, _, _ = broker("GET", "/v1/billers?review=true", user="bob")
    check("only admins review private billers (403)", s == 403, str(s))
    s, js, _, _ = broker("GET", "/v1/billers?review=true", user="alice")
    added = {b["id"]: b.get("added_by") for b in js} if s == 200 else {}
    check("an admin's review list: every private biller, with who added it",
          added.get(wc["id"]) == "regress-bot" and added.get(bwc["id"]) == "bob" and cp["id"] not in added,
          str(added))
    s, js, _, _ = broker("GET", f"/v1/billers/{bwc['id']}", user="alice")
    check("... and an admin fetches any of them", s == 200 and js.get("added_by") == "bob", str(js)[:160])

    start("Accounts: bills (BIL-)")
    s, js, text, _ = open_bill(cp["id"], "cp-1234-5678")
    good = (s == 201 and re.fullmatch(r"BIL-\d{8}", js["account_ref"]) and js["kind"] == "biller"
            and js["currency"] == "USD" and js["name"] == "City Power" and js["details"]["biller_id"] == cp["id"]
            and js["details"]["biller_name"] == "City Power" and js["details"]["paid_by"] == "ach"
            and js["details"]["number_masked"] == "XXXXXX5678")
    check("add a bill: BIL-, USD, with its biller (named after it), the customer number masked", good,
          f"{s} {text[:200]}")
    A["City Power"] = js if s == 201 else None
    PLAIN.add("CP12345678")
    s, js, text, _ = open_bill(wc["id"], "W998877", nickname="  The   water ")
    A["Water Co"] = js if s == 201 else None
    PLAIN.add("W998877")
    check("a bill with a biller paid by check, and a nickname", s == 201 and js["name"] == "The water"
          and js["details"]["paid_by"] == "check", f"{s} {text[:160]}")

    def bill_refused(label, biller_id, number, status=400, contains=None, nickname=None):
        s, _, text, _ = open_bill(biller_id, number, nickname)
        check(f"refuse {label} ({status})", s == status and (not contains or contains.lower() in text.lower())
              and number not in text, f"{s} {text[:160]}")
    bill_refused("a bill with a biller that isn't in the directory", 999999, "G4", contains="isn't in the directory")
    bill_refused("a customer number of 23 characters", cp["id"], "A" * 23)
    bill_refused("a customer number with no letters or digits", cp["id"], "-#-")
    bill_refused("the same bill twice (dashes, lowercase)", cp["id"], "Cp-12345678",
                 status=409, contains=A["City Power"]["account_ref"])
    s, _, text, _ = broker("POST", "/v1/billing-accounts", {"name": "Old style", "linked_account": "EXT-00000001",
                                                            "customer_number": "OS1"})
    check("refuse a bill the old way, with a bank account instead of a biller (400)", s == 400, f"{s} {text[:120]}")
    s, js, _, _ = open_bill(cp["id"], "CP87654321", nickname="City Power, Jane's other bill")
    check("the same biller with another customer number is allowed", s == 201, str(s))
    PLAIN.add("CP87654321")
    A["City Power 2"] = js if s == 201 else None
    s, js, _, _ = open_bill(cp["id"], "cp-1234-5678", user="bob")
    check("... and so is someone else's bill with the same number (one per owner)", s == 201, str(s))
    refs = [a["account_ref"] for a in A.values() if a]
    check("references are unique across the families", len(set(refs)) == len(refs))
    check("... and their numbers too: ACC-00001001, EXT-00001005, never the same number twice",
          len({r[4:] for r in refs}) == len(refs))

    start("Accounts: duplicates")
    s, _, text, _ = open_ext("Someone else", {"kind": "us_bank", "routing_number": "021000021",
                                              "account_number": "123456789", "account_type": "savings"})
    check("same US routing + number refused (409, names the open account)",
          s == 409 and A["Pat Payee"]["account_ref"] in text and "123456789" not in text, text[:160])
    s, js, _, _ = open_ext("Same number other bank", {"kind": "us_bank", "routing_number": "011000015",
                                                      "account_number": "123456789", "account_type": "checking"})
    check("same US number at a different bank is allowed", s == 201)
    s, _, text, _ = open_ext("Dup IBAN", {"kind": "eu_bank", "iban": "de89370400440532013000"})
    check("same IBAN in lowercase without spaces refused (409)", s == 409, text[:120])
    s, _, text, _ = open_ext("Dup UK", {"kind": "uk_bank", "sort_code": "123456", "account_number": "31415926"})
    check("same UK sort code + number refused (409)", s == 409, text[:120])
    s, _, text, _ = open_ext("Dup wire", {"kind": "other_bank", "country": "CA", "bic": "ROYCCAT2",
                                          "account_number": "0001234567"}, "CAD")
    check("same wire BIC + number refused (409)", s == 409, text[:120])

    start("Accounts: lifecycle")
    cm = A["Close Me UK"]
    s, js, _, _ = acct_status(cm, "frozen")
    check("active -> frozen", s == 200 and js["status"] == "frozen")
    s, _, _, _ = acct_status(cm, "frozen")
    check("frozen -> frozen refused (409)", s == 409)
    s, js, _, _ = acct_status(cm, "active")
    check("frozen -> active", s == 200 and js["status"] == "active")
    s, _, _, _ = acct_status(cm, "active")
    check("active -> active refused (409)", s == 409)
    s, js, _, _ = acct_status(cm, "closed")
    check("active -> closed", s == 200 and js["status"] == "closed")
    for st in ("active", "frozen", "closed"):
        s, _, _, _ = acct_status(cm, st)
        check(f"closed -> {st} refused (409)", s == 409)
    s, _, _, _ = acct_status(cm, "deleted")
    check("unknown status refused (400)", s == 400)
    s, _, _, _ = broker("PATCH", "/v1/external-accounts/999999", {"status": "frozen"}, user="alice")
    check("unknown account id (404)", s == 404)
    s, js, _, _ = open_ext("Reopened UK", {"kind": "uk_bank", "sort_code": "404784", "account_number": "70123456"})
    check("a closed account's number can be opened again, with a new reference",
          s == 201 and js["account_ref"] != cm["account_ref"])
    A["Reopened UK"] = js
    acct_status(A["Frozen Fred"], "frozen")
    s, js, _, _ = acct_status(A["Frozen Fiona"], "frozen")
    check("a Bank account freezes too", s == 200 and js["status"] == "frozen", str(s))
    s, js, _, _ = acct_status(A["City Power 2"], "frozen")
    check("... and a biller", s == 200 and js["status"] == "frozen", str(s))
    fz = A["Frozen Fred"]["id"]
    s, js, _, _ = broker("GET", acct_path(A["Pat Payee"]))
    check("fetch one account", s == 200 and js["account_ref"] == A["Pat Payee"]["account_ref"])
    s, js, _, _ = broker("GET", acct_path(A["Jane Doe"]))
    check("fetch one Bank account", s == 200 and js["account_ref"] == A["Jane Doe"]["account_ref"])
    s, js, _, _ = broker("GET", "/v1/external-accounts?status=frozen")
    check("list filtered by status", s == 200 and [a["id"] for a in js] == [fz], str(js)[:200])
    s, js, _, _ = broker("GET", "/v1/external-accounts?status=closed")
    check("closed list", s == 200 and [a["id"] for a in js] == [cm["id"]])
    s, _, _, _ = broker("GET", "/v1/external-accounts?status=weird")
    check("list with a bad filter (400)", s == 400)
    s, js, _, _ = broker("GET", "/v1/bank-accounts")
    check("a family's list holds only that family", s == 200 and len(js) == 4
          and all(a["account_ref"].startswith("ACC-") for a in js), str(s))
    s, js, _, _ = broker("GET", "/v1/billing-accounts")
    check("... billers too", s == 200 and len(js) == 3 and all(a["account_ref"].startswith("BIL-") for a in js))
    s, js, _, _ = broker("GET", "/v1/accounts?family=bank,billing&status=frozen")
    check("every family at once, filtered by family and status",
          s == 200 and sorted(a["account_ref"] for a in js)
          == sorted([A["Frozen Fiona"]["account_ref"], A["City Power 2"]["account_ref"]]), str(js)[:200])
    s, _, _, _ = broker("GET", "/v1/accounts?family=loans")
    check("an unknown family (400)", s == 400, str(s))
    s, js, text, _ = broker("GET", "/v1/accounts?limit=200")
    check("the full list has every account", s == 200 and len(js) == len([a for a in A.values() if a]) + 2,
          f"{len(js) if js else s} vs {len(A)}")
    check("list responses carry no full numbers", not any(p in text for p in PLAIN))
    return A


def instruction_tests(A):
    R = {k: v["account_ref"] for k, v in A.items() if v}
    start("Instructions: rails")
    I = {}
    cases = [
        ("book", "payment", 5000, "USD", "Jane Doe", "Sam Saver"),
        ("book", "bill_payment", 25000, "USD", "Jane Doe", "Carla Card"),
        ("ach", "payment", 12550, "USD", "Jane Doe", "Acme Supplies"),
        ("ach", "transfer", 9_999_999_999, "USD", "Acme Supplies", "Sam Saver"),
        ("ach", "disbursement", 31415, "USD", "Jane Doe", "Sid Savings"),
        ("ach", "transfer", 27182, "USD", "Sid Savings", "Jane Doe"),
        ("ach", "bill_payment", 4200, "USD", "Jane Doe", "City Power"),
        ("check", "bill_payment", 6050, "USD", "Jane Doe", "Water Co"),
        ("bacs", "payment", 250000, "GBP", "Jane Doe", "Thames Lettings"),
        ("bacs", "disbursement", 2_000_000_000, "GBP", "Sam Saver", "Oliver Smith"),
        ("sepa", "transfer", 123456, "EUR", "Jane Doe", "Jürgen Müller"),
        ("sepa", "payment", 99_999_999_999, "EUR", "Sam Saver", "España SL"),
        ("sepa", "payment", 777, "EUR", "Jane Doe", "Café Lumière"),
    ]
    for rail, kind, amt, cur, d, c in cases:
        # Payments abroad are quoted first; the quote fixes the rate.
        make = fx_instr if rail in ("bacs", "sepa") else instr
        s, js, text, _ = make(kind, amt, cur, R[d], R[c], f"{rail} {kind} {d}")
        # Book transfers are done at once; everything else waits for a file.
        want = "completed" if rail == "book" else "pending"
        good = s == 201 and js["rail"] == rail and js["status"] == want and js["batch_id"] is None
        good = good and (("fx" in js) == (rail in ("bacs", "sepa")))
        check(f"{rail.upper()}: {kind} {amt} {cur} {d} -> {c} ({want})", good, f"{s} {text[:160]}")
        if s == 201:
            I.setdefault(rail, []).append(js)
    if I.get("book"):
        bk = I["book"][0]
        s, _, _, _ = set_status(bk["id"], "cancelled")
        check("a book transfer can't be cancelled: it's already done (409)", s == 409, str(s))
        s, _, _, _ = broker("POST", "/settlement/batches", {"rail": "book"}, auth=True)
        check("... and never goes in a file (claiming 'book' is refused, 400)", s == 400, str(s))
        n = psql(f"SELECT count(*) FROM audit_log WHERE action = 'instruction.create' "
                 f"AND target = 'instruction {bk['id']}'")
        check("... but is logged like any other", n == "1", n)

    start("Instructions: refusals")

    def bad(label, kind, amt, cur, d, c, contains=None, ref="x"):
        s, _, text, _ = instr(kind, amt, cur, d, c, ref)
        check(f"refuse {label} (400)", s == 400 and (not contains or contains.lower() in text.lower()), text[:160])

    bad("two outside accounts (EXT -> EXT)", "payment", 100, "USD", R["Pat Payee"], R["Acme Supplies"],
        "one side must be one of its own")
    # Cards are bills: only ever paid, and the Bank's own only from Bill payments, by book.
    bad("a card paying anything (the Bank's card -> a deposit)", "transfer", 100, "USD", R["Carla Card"],
        R["Jane Doe"], "only ever paid")
    bad("the Bank's card paying a bill", "bill_payment", 100, "USD", R["Carla Card"], R["City Power"],
        "only ever paid")
    bad("a transfer to the Bank's card (it's a bill payment)", "transfer", 100, "USD", R["Jane Doe"],
        R["Carla Card"], "pay it with a bill payment")
    bad("the Bank's card paid from another bank, by ACH", "bill_payment", 100, "USD", R["Pat Payee"],
        R["Carla Card"], "one of your deposit accounts")
    bad("from a foreign account (UK -> ACC)", "payment", 100, "GBP", R["Oliver Smith"], R["Jane Doe"],
        "only receive")
    bad("from a foreign account (EU -> ACC)", "transfer", 100, "EUR", R["Café Lumière"], R["Jane Doe"],
        "only receive")
    bad("a wire without a quote", "payment", 100, "CAD", R["Jane Doe"], R["Maple Ltd"], "needs a quote")
    bad("Bacs without a quote", "payment", 100, "GBP", R["Jane Doe"], R["Thames Lettings"], "needs a quote")
    bad("from a biller", "payment", 100, "USD", R["City Power"], R["Jane Doe"], "billers only receive")
    bad("a payment to a biller (it's a bill payment)", "payment", 100, "USD", R["Jane Doe"], R["City Power"],
        "bill payment")
    bad("a bill payment to someone who isn't a biller", "bill_payment", 100, "USD", R["Jane Doe"],
        R["Acme Supplies"], "must go to a bill")
    bad("a bill paid from an outside account", "bill_payment", 100, "USD", R["Pat Payee"], R["City Power"],
        "Bank's own")
    bad("a book transfer in EUR", "transfer", 100, "EUR", R["Jane Doe"], R["Sam Saver"], "USD")
    bad("ACH in EUR", "payment", 100, "EUR", R["Jane Doe"], R["Acme Supplies"], "USD")
    bad("Bacs in USD (the UK account holds GBP)", "payment", 100, "USD", R["Jane Doe"], R["Oliver Smith"], "GBP")
    bad("SEPA in GBP", "payment", 100, "GBP", R["Jane Doe"], R["Café Lumière"], "EUR")
    bad("ACH over its limit", "payment", 10_000_000_000, "USD", R["Jane Doe"], R["Acme Supplies"], "ACH")
    bad("Bacs over its limit", "payment", 2_000_000_001, "GBP", R["Jane Doe"], R["Thames Lettings"], "Bacs")
    bad("SEPA over its limit", "payment", 100_000_000_000, "EUR", R["Jane Doe"], R["Belgique SA"], "SEPA")
    bad("zero amount", "payment", 0, "USD", R["Jane Doe"], R["Acme Supplies"], "greater than zero")
    bad("negative amount", "payment", -5, "USD", R["Jane Doe"], R["Acme Supplies"])
    bad("same account both sides", "payment", 100, "USD", R["Jane Doe"], R["Jane Doe"], "different")
    bad("unknown external account", "payment", 100, "USD", R["Jane Doe"], "EXT-99999999", "isn't one of yours")
    bad("unknown Bank account", "payment", 100, "USD", "ACC-99999999", R["Acme Supplies"], "isn't one of yours")
    bad("a reference that isn't one", "payment", 100, "USD", R["Jane Doe"], "XYZ-00001001")
    bad("frozen debtor (external)", "transfer", 100, "USD", R["Frozen Fred"], R["Jane Doe"], "frozen")
    bad("frozen creditor (external)", "payment", 100, "USD", R["Jane Doe"], R["Frozen Fred"], "frozen")
    bad("frozen debtor (the Bank's own)", "payment", 100, "USD", R["Frozen Fiona"], R["Acme Supplies"], "frozen")
    bad("frozen biller", "bill_payment", 100, "USD", R["Jane Doe"], R["City Power 2"], "frozen")
    bad("closed creditor", "payment", 100, "GBP", R["Jane Doe"], R["Close Me UK"], "closed")
    wc = B["Water Co"]
    s, _, _, _ = broker("PATCH", f"/v1/billers/{wc['id']}", {"status": "retired"}, user="alice")
    bad("a bill whose biller is retired", "bill_payment", 100, "USD", R["Jane Doe"], R["Water Co"],
        f"biller {wc['id']}) is retired")
    broker("PATCH", f"/v1/billers/{wc['id']}", {"status": "active"}, user="alice")
    s, js, text, _ = instr("bill_payment", 100, "USD", R["Jane Doe"], R["Water Co"], "water, back again")
    check("... and can be paid again once it's back, still by check", s == 201 and js["rail"] == "check",
          f"{s} {text[:160]}")
    if s == 201:
        set_status(js["id"], "cancelled")
    bad("a check in euros", "bill_payment", 100, "EUR", R["Jane Doe"], R["Water Co"], "USD")
    bad("a check over $999,999.99", "bill_payment", 100_000_000, "USD", R["Jane Doe"], R["Water Co"],
        "at most 999,999.99")
    bad("reference over 140 characters", "payment", 100, "USD", R["Jane Doe"], R["Acme Supplies"], ref="r" * 141)
    bad("currency with a digit", "payment", 100, "US1", R["Jane Doe"], R["Acme Supplies"])
    s, _, text, _ = broker("POST", "/v1/refunds", {"amount_minor": 1, "currency": "USD",
                                                   "debtor_account": R["Jane Doe"],
                                                   "creditor_account": R["Acme Supplies"]})
    check("no path for an unknown kind (404)", s == 404, f"{s} {text[:120]}")
    s, _, text, _ = broker("POST", "/v1/payments", {"kind": "transfer", "amount_minor": 1, "currency": "USD",
                                                    "debtor_account": R["Jane Doe"],
                                                    "creditor_account": R["Acme Supplies"]})
    check("a body naming a kind is refused (400)", s == 400, f"{s} {text[:120]}")

    start("Instructions: lifecycle before settlement")
    iid = I["ach"][0]["id"]
    s, _, text, _ = set_status(iid, "completed")
    check("pending -> completed refused (409)", s == 409 and "pending" in text, text[:160])
    s, _, text, _ = set_status(iid, "failed")
    check("pending -> failed refused (409)", s == 409, text[:120])
    s, _, text, _ = set_status(iid, "submitted")
    check("pending -> submitted refused for callers (400)", s == 400, text[:120])
    s, _, text, _ = set_status(iid, "pending")
    check("pending -> pending refused (400)", s == 400, text[:120])
    s, js, _, _ = instr("payment", 333, "USD", R["Jane Doe"], R["Acme Supplies"], "to cancel")
    s2, js2, _, _ = set_status(js["id"], "cancelled")
    check("pending -> cancelled", s2 == 200 and js2["status"] == "cancelled")
    s3, _, _, _ = set_status(js["id"], "completed")
    check("cancelled -> completed refused (409)", s3 == 409)
    s3, _, _, _ = set_status(js["id"], "cancelled")
    check("cancelled -> cancelled refused (409)", s3 == 409)
    s, _, _, _ = set_status(999999, "cancelled")
    check("unknown instruction (404)", s == 404)
    s, js, _, _ = broker("GET", "/v1/transactions?kind=payment&status=cancelled")
    check("list filtered by kind and status", s == 200 and len(js) == 1 and js[0]["reference"] == "to cancel")
    s, js, _, _ = broker("GET", "/v1/payments?status=cancelled")
    check("a type's own list, filtered by status", s == 200 and len(js) == 1 and js[0]["reference"] == "to cancel")
    s, js, _, _ = broker("GET", "/v1/transfers?limit=200")
    check("a type's list holds only that type", s == 200 and js and all(i["kind"] == "transfer" for i in js),
          str(s))
    s, js, _, _ = broker("GET", "/v1/bill-payments?limit=200")
    check("... bill payments too", s == 200 and len(js) == 4 and all(i["kind"] == "bill_payment" for i in js),
          str(js)[:200])
    s, js, _, _ = broker("GET", "/v1/transactions?status=completed")
    check("book transfers are listed as completed", s == 200 and {i["rail"] for i in js} == {"book"}
          and len(js) == 2, str(js)[:200])
    s, _, _, _ = broker("GET", "/v1/payments?kind=transfer")
    check("a kind parameter on a type's path is refused (400)", s == 400, str(s))
    s, js, _, _ = broker("GET", "/v1/transactions?limit=2")
    check("list limit", s == 200 and len(js) == 2)
    s, _, _, _ = broker("GET", "/v1/transactions?limit=0")
    check("list limit 0 refused (400)", s == 400)
    s, _, _, _ = broker("GET", "/v1/payments?limit=0")
    check("... on a type's path too (400)", s == 400)

    start("Transactions: each type's path sees only that type")
    s, pay, _, _ = instr("payment", 444, "USD", R["Jane Doe"], R["Acme Supplies"], "typed-paths")
    pid = pay["id"]
    check("fetch at its own path", broker("GET", f"/v1/payments/{pid}")[0] == 200)
    s, _, _, _ = broker("GET", f"/v1/transfers/{pid}")
    check("a payment isn't found under /v1/transfers (404)", s == 404, str(s))
    s, _, _, _ = broker("GET", f"/v1/disbursements/{pid}")
    check("... nor under /v1/disbursements (404)", s == 404, str(s))
    s, _, _, _ = broker("GET", f"/v1/bill-payments/{pid}")
    check("... nor under /v1/bill-payments (404)", s == 404, str(s))
    s, _, _, _ = broker("POST", f"/v1/transfers/{pid}/cancel")
    check("and can't be cancelled there (404)", s == 404, str(s))
    check("... so it's still pending", broker("GET", f"/v1/transactions/{pid}")[1]["status"] == "pending")
    not_sent_yet(pid)
    s, js, _, _ = broker("POST", f"/v1/payments/{pid}/cancel")
    check("cancelled at its own path", s == 200 and js["status"] == "cancelled", str(s))
    s, _, _, _ = broker("POST", f"/v1/transactions/{pid}/result", {"status": "cancelled"}, auth=True, user="alice")
    check("the bank-result endpoint doesn't cancel (400)", s == 400, str(s))
    return R, I
