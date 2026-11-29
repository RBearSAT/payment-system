# Payment System

A Bank with one front door, https://bank.localhost. The **Bank** routes each path to the
component that owns it; **Identity** signs people in; the components call the **Payment
Broker**, the only thing that talks to the Postgres database:

```
                    ┌──────────────────────────────────────────────┐
                    │ Bank (bank.localhost): routing, home page    │
  browser ─────────▶│  /identity      → Identity                   │
                    │  /accounts      → Account Management         │
                    │  /money         → Money (the overview)       │
                    │  /money/transfers, /money/bill-payments,     │
                    │  /money/disbursements,                       │
                    │  /money/accounts, /money/settlement          │
                    │                 → their components           │
                    └───────┬───────────────────────┬──────────────┘
                            │ session checks        │
                     ┌──────▼─────┐           ┌─────▼──────────┐     ┌──────────┐
                     │ Identity   │           │ Payment Broker │────▶│ Postgres │
                     └────────────┘           └────────────────┘     └──────────┘
                                                Settlement ──▶ outbox: NACHA / Bacs / SEPA / check files
```

| Service | Folder | Role |
|---|---|---|
| `bank` | `services/bank/` | **The Bank**: the one public address. Routes each path to its function (`k8s/bank/functions.toml`) and serves the home page. |
| `identity` | `services/identity/` | Sign-in, sessions and users. |
| `broker` | `services/broker/` | JSON API. The only service that talks to the database. Manages payment instructions (payments, transfers, disbursements, bill payments) and the three account families. |
| `instruction-app` | `services/instruction-app/` | Everything that makes payment instructions, as three apps in one service (`webapp::run_apps`), each with its own page and Bank home card: **Funds Transfer** (`/money/transfers`): payments and transfers between deposit accounts, the Broker saying which each one is; **Disbursements** (`/money/disbursements`): refunds, payroll, loan payouts; **Bill Payment** (`/money/bill-payments`): the Bank's deposits paying bills and its own credit cards, the bills a person pays (BIL-, cards issued elsewhere among them), and the directory of billers (`bills.rs`, `bill_api.rs`). It replaced `payment-app`, `transfer-app`, `disbursement-app` and `bill-payment-app`. |
| `account-app` | `services/account-app/` | **Account Management**: the Bank's own accounts (ACC-): opens deposits, issues credit cards, freezes and closes them. |
| `external-account-app` | `services/external-account-app/` | **External accounts** (`/money/accounts`): accounts at other banks (EXT-), in the US and abroad. |
| `settlement-app` | `services/settlement-app/` | Writes the transaction files sent to the banks. The only holder of the private key. |
| `money-app` | `services/money-app/` | **Money**: the overview of its components, with live status and headline numbers, and the Activity page. |
| `common` | `crates/common/` | Shared code: server setup, the Broker client and its API types, account rules, and the web app shell. |
| `sealing` | `crates/sealing/` | Encrypts ("seals") account numbers to a public key and opens them with the private key. |
| `frontend` | `frontend/` | **The React frontend** (Vite, TypeScript), served by nginx. It draws every user-facing page (see [The React frontend](#the-react-frontend)). |

All of it is Rust (axum, sqlx) in one Cargo workspace, except the React frontend
(`frontend/`).

### The React frontend

Every page is drawn by a React
app (`frontend/`: Vite, TypeScript, React Router, TanStack Query), served by its own
nginx. The Bank stays the one router:

```
browser ──▶ Traefik ──┬─ /assets/…  ───────────▶ frontend (nginx): the built JS and CSS
                      └─ everything else ─▶ Bank ─┬─ a page the frontend draws → its shell
                                                  │    (index.html from nginx), after the
                                                  │    session check
                                                  └─ everything else → its component
```

- The function list's `[web]` section (`k8s/bank/functions.toml`) names nginx and the
  pages the frontend draws, as exact paths. A GET for one is answered with the shell once
  the session is checked, so signing in works as everywhere else; a form sent to the same
  path still goes to its component. Giving a page back to its component is taking it off
  `pages`.
- `/assets/…` is hashed by Vite, so browsers keep it for good. In Kubernetes Traefik
  sends it straight to nginx; in Compose (no Traefik) the Bank passes it on.
- nginx sends the same security headers as the Rust services, CSP included, and serves
  nothing but the built files. It connects to nothing.
- Sign-in stays a server-rendered page at Identity, for good.
- **The JSON API** (`crates/common/src/webapi.rs`). Every component answers JSON under
  `{base}/api/…`, on the same session as its pages. Signed out it's `401` (the frontend
  sends the browser to sign in), never a redirect. Every error is
  `{"error", "title", "message"}`, with the error pages' own words. Nothing is cached
  (`no-store`). A write must be `Content-Type: application/json` and must come from the
  Bank's own pages. A write that works answers `{"message", "id"}`. Every app has
  `GET {base}/api/app` (its header: name, theme, links, who's signed in), and the Bank
  has `GET /api/shell` (who's signed in and their functions) and `GET /api/home`.
  Identity has the same under `/identity/api` (your account: sessions, password).
- **One set of rules.** A page and its API call the same steps (e.g.
  `instruction_pages`' load, create, confirm and cancel), so a refusal reads the same in
  both. Account, card and customer numbers are never sent back: lists carry masked
  numbers only.
- **Types.** The API's Rust types derive `ts_rs::TS`, and `cargo test` writes them as
  TypeScript to `frontend/src/api/generated/` (`.cargo/config.toml`). Commit them: CI
  fails if they're out of date.

The frontend draws every user-facing page (`frontend/src/App.tsx` lists them; the
Bank's tests check each one in `[web] pages` is there):

| Function | Pages |
|---|---|
| Bank | the home page (`/`), `/web-check` (shows it's wired up) |
| Account Management | the accounts list (`/accounts`), statements (`/accounts/accounts/{id}`) |
| Money | the overview (`/money`), Activity (`/money/activity`), External accounts (`/money/accounts`) |
| Funds Transfer, Disbursements, Bill Payment | the instructions page (`/money/transfers`, `/money/disbursements`, `/money/bill-payments`), with the quote for a payee abroad |
| Bill Payment | My bills (`/money/bill-payments/bills`), the biller directory (`/money/bill-payments/billers`) |
| Settlement (admins) | the overview (`/money/settlement`), a batch (`/money/settlement/batches/{id}`) |
| Identity | Your account (`/identity/account`), Users (`/identity/users`, admins) |
| Every component | its Connectivity page |

Only sign-in (for good) and the error pages are still drawn on the server: a few lines of
escaped HTML in `crates/common/src/html.rs`, with the same stylesheet
(`frontend/src/style.css`, which the Bank compiles in and serves at `/static/style.css`).
The components have no pages of their own any more, so every page path must be in
`[web] pages`.

```bash
cd frontend
npm ci
npm test              # unit tests (Vitest)
npm run build         # type-check, then dist/
```

**Start at the Bank** (https://bank.localhost). Its home page has a card for each function
you may use (Identity, Account Management, Funds Transfer, Bill Payment, Money), each with
an up/down indicator, and some with headline numbers. **Money** (`/money`) has a card for
Funds Transfer, Disbursements, Bill Payment, Accounts, External accounts and Settlement,
with instruction counts and
completed volume per currency, account counts by status, or files written, plus the
Broker and database status. The "Bank" header link
leads back to the home page. If the Broker is down the pages still load, just without
numbers.

**Current stage:** the Bank is a US bank. The Broker stores three families of accounts,
with their numbers encrypted (see [Accounts](#accounts)): the Bank's own (`ACC-`: deposits
and the credit cards it issues), external ones (`EXT-`: US, UK, EU and other foreign bank
accounts) and bills (`BIL-`, one's account with a biller from the
shared [biller directory](#billers)). **Cards are bills:** a card is only ever paid, never
paid from. The Bank's own cards are paid from Bill Payment, by book; a card issued elsewhere
is added as a bill, its issuer the biller. **Account Management** opens the Bank's own;
**External accounts** (`/money/accounts`) adds outside accounts; **Bill Payment**
(`/money/bill-payments`) adds bills and billers. Every
account belongs to a person, and you see only your own; admins see everyone's, and alone
freeze, unfreeze, close or give one to someone else (see [Owners](#owners)).
**Funds Transfer** (payments and transfers), **Disbursements** and **Bill Payment** create
instructions between accounts picked from a list; all three are the same shared page
(`crates/common/src/instruction_pages.rs`) set up for their collection. Funds Transfer
offers deposit accounts only (ACC- deposits, and EXT- accounts at other banks); Bill
Payment pays from the Bank's own deposits only, never from another bank. On Funds Transfer
you don't say which kind: between two of your own accounts it's a transfer, to anyone
else a payment (the old `/money/payments` and `/money/instructions` paths lead there). Between two of
the Bank's own accounts money moves at once (a book transfer); everything else goes out in
a file: **Settlement** writes each rail's transaction file (NACHA, Bacs, SEPA, wire, checks)
to its outbox, and then records the bank's answer for each instruction (Complete / Fail);
it works for the whole Bank, so it's for admins only. **Identity** (`/identity/users`,
admins only) manages who may sign in.

**Sign in** once, at Identity, with your own name and password (see
[Identity: sign-in and sessions](#identity-sign-in-and-sessions)); every component then
knows who you are. Every change is recorded with who made it: Money's **Activity** page
lists them. See also [Who may do what](#who-may-do-what).

Every component has a **Connectivity** page (`/connectivity` under its path, linked in the
header): the full path (component → Broker → database), checked live, hop by hop, with
pod names, versions and timings (also as JSON at `/status`).

## Payment instructions

Every instruction moves money from a **debtor** account (money comes from) to a
**creditor** account (money goes to). `kind` says what it is:

| Kind | Example |
|---|---|
| `payment` | A customer paying a merchant |
| `transfer` | Moving money between two accounts of one person |
| `disbursement` | Paying money out: refunds, payroll, loan payouts |
| `bill_payment` | One of the Bank's own accounts paying a biller (`BIL-`) |

- **Payments or transfers:** `POST /v1/instructions` takes either and decides which: a
  **transfer** when both accounts belong to one person (for a payee at this Bank, the
  deposit it's paid into counts), a **payment** otherwise. `/v1/payments` and
  `/v1/transfers` still take the kind from the path.
- **Amounts** are whole numbers of the currency's minor unit (`amount_minor: 12550` with
  `currency: "USD"` is $125.50), so there's no floating-point rounding.
- **Status:**

  ```
  pending ──(Settlement writes its file)──▶ submitted ──(bank's answer)──▶ completed / failed
     └──▶ cancelled   (only before its file is written)

  book transfer (ACC- to ACC-): completed at once, in the request that creates it
  ```

  Only the Settlement app makes an instruction `submitted`, and only it may record the
  bank's answer (`completed` / `failed`, with `SETTLEMENT_TOKEN`), once the file is in the
  outbox. Final instructions can't change (409 Conflict).
- **Rail:** decided by the two accounts when the instruction is created. Every
  instruction has one of the Bank's own accounts (`ACC-`) on at least one side: the Bank
  never moves money between two outside accounts.

  | Debtor → creditor | Rail | |
  |---|---|---|
  | ACC → ACC | **Book** | completed at once; no file |
  | ACC → EXT at this Bank | **Book** | into the deposit with the payee's number, at once (see below) |
  | ACC ↔ EXT US bank | **ACH** | either way: a push to the outside account, or a pull from it |
  | ACC → ACC credit card | **Book** | the Bank's own card, paid from a deposit at once; bill payments only |
  | ACC → BIL, biller with bank details | **ACH** | into the biller's own US bank account, with the customer number; bill payments only |
  | ACC → BIL, biller with an address only | **Check** | a check mailed to the biller, the customer number as its memo; bill payments only |
  | ACC → EXT UK | **Bacs** | in GBP, at a quoted rate, through the correspondent bank |
  | ACC → EXT EU | **SEPA** | in EUR, at a quoted rate, through the correspondent bank |
  | ACC → EXT other foreign | **Wire** | in the payee's currency, at a quoted rate, through the correspondent bank |
  | EXT foreign → anything | — | refused: foreign accounts only receive |
  | EXT ↔ EXT, or a biller paying | — | refused |
  | a card (ACC or EXT) paying | — | refused: cards are only ever paid |
  | anything → EXT card | — | refused: a card issued elsewhere is a bill now (see [Billers](#billers)) |

  The **card** rail is closed: it carried payments to and from external cards before
  cards became bills, and those keep their history, but nothing new goes on it and it has
  no file any more.

  **Paying someone at this Bank** works like paying anyone: add them in External accounts
  as a US bank account with this Bank's routing number and their account number. Paying
  that payee books the money straight into the open deposit account with that number (the
  Broker matches it by fingerprint: it never unseals the payee's number). With no open
  deposit by that number, it's refused, and the refusal names nothing. The payee stays
  the creditor on record, so the payer never learns the deposit's `ACC-` reference; the
  deposit's owner sees the payment, with `paid_into` naming their account. A payee at this
  Bank is never the paying side: that would let anyone who knew a deposit's number take
  money from it.

  Book, ACH and checks are in USD. Each rail has a maximum amount (ACH $99,999,999.99,
  checks $999,999.99, Bacs £20m, SEPA €999,999,999.99, and a wire may cost at most
  `WIRE_LIMIT_USD`, $10m by default).
  Payments abroad need a quote first: see *Payments abroad* below.
- **No delete.** Financial records are cancelled, never removed.
- **Never made twice.** Creating an instruction needs an `Idempotency-Key` header: a
  new random key (a UUID fits; 16-64 letters, digits, `-` or `_`) for each instruction
  you mean to make, and the same key again for a retry. The same key and request again
  answers `200` with the instruction already made (`Idempotent-Replayed: true`); the same
  key with a different request is refused (409). Keys are per person and kept with the
  instruction (a unique index, so two at once can't both get in). The web forms carry a
  key of their own, so a double click or a resubmitted form makes one instruction.
- **Accounts are checked.** Both accounts must exist and be `active` (a bill's biller
  must not be retired); each account must hold the instruction's currency (abroad
  the ACC- side pays in its own dollars, converted at the quote's rate). A card's expiry
  doesn't matter: what's owed on an expired card can still be paid. A bill payment must go
  to a bill or one of the Bank's credit cards, and only a bill payment may. This is
  checked when the instruction is created (400 otherwise) and again when its file is
  written: an instruction whose account was frozen or closed in between is left out and
  stays pending. The check runs in the same transaction as the change, with the accounts
  locked. Foreign keys back this up. Rules: `services/broker/src/account_checks.rs`.
- Rules live in `crates/common/src/instructions.rs` (shared with the web apps); the
  database has matching CHECK constraints as a backstop.
- The table is created by `services/broker/migrations/`, applied by `broker migrate`
  before the Broker starts (see *Database roles*).

```bash
# The Broker speaks HTTPS with a certificate from our own CA (see TLS below), and every
# call needs a token: APP_TOKEN as a web app, SETTLEMENT_TOKEN as the Settlement app.
# A change also needs the person's identity token, which only Identity signs (a component
# gets one with each session check; it lasts a minute): $WHO below.
B=https://localhost:8080; CA="--cacert certs/ca.crt"; APP="authorization: Bearer $APP_TOKEN"
WHO="x-identity-token: $IDENTITY_TOKEN"
# Each kind has its own path: /v1/payments, /v1/transfers, /v1/disbursements, /v1/bill-payments.
# Create (the path is the kind: a body that names one is refused)
curl $CA -X POST $B/v1/payments -H "$APP" -H "$WHO" -H 'content-type: application/json' \
  -H "idempotency-key: $(uuidgen)" -d '{
  "amount_minor": 12550, "currency": "USD",
  "debtor_account": "ACC-00001001", "creditor_account": "EXT-00001002", "reference": "Invoice 42"
}'
# List one kind (newest first; filters optional), or every kind at /v1/transactions
curl $CA -H "$APP" "$B/v1/payments?status=pending&limit=20"
curl $CA -H "$APP" "$B/v1/transactions?kind=transfer"
# Cancel a pending one at its own kind's path (a payment's ID under /v1/transfers is 404)
curl $CA -X POST $B/v1/payments/1/cancel -H "$APP" -H "$WHO"
# Once Settlement has written its file: record the bank's answer (Settlement token only)
curl $CA -X POST $B/v1/transactions/1/result -H "authorization: Bearer $SETTLEMENT_TOKEN" \
  -H 'content-type: application/json' -d '{"status": "completed"}'
```

Errors are always JSON: `{"error": "..."}` with 400 (invalid input), 401 (no token, or an
unknown one), 403 (a known token whose holder may not do that, e.g. a web app recording a
bank result), 404, 409 (not allowed in its current state) or 503 (database or
correspondent bank unavailable).

### Payments abroad

Bacs, SEPA and wires all go through the **correspondent bank**, which pays them from the
Bank's own accounts there (its *nostro* accounts, one per currency). The ACC- account
pays in US dollars; the payee gets their own currency.

1. **Quote** (`POST /v1/fx/quotes`, for the person signed in): give what you send
   (`send_amount_minor`, USD) *or* what should arrive (`receive_amount_minor`). The Broker
   takes the correspondent's mid-market rate, less `FX_MARGIN_BPS` (100 = 1%), and works
   out the other amount, rounded half-to-even to the currency's minor unit (¥ have none).
   The quote holds for **two minutes**.
2. **Pay** with its `fx_quote_id`, for exactly its target amount and currency, between
   the same accounts. It's refused if it has expired or been used (409), or was given to
   someone else (403); get a new one. The instruction keeps both amounts, the rate, the
   mid rate, the markup and the quote: the rate is never worked out again.

**The fee.** Each payment abroad also costs a **flat fee**, in dollars, on top of what's
sent: **wire $25.00, Bacs $5.00, SEPA $5.00** (`common::fx::abroad_fee_minor`). The quote
fixes it (`fee_minor`), and the instruction keeps it (`fx.fee_minor`). The deposit must
have what's sent plus the fee, and holds both while the payment is pending. When the
payment completes, the deposit pays both and the fee goes to `GL:fee-income`. A cancelled
or failed payment costs nothing. Payments from before the fee show `fee_minor: 0`.

On the **Funds Transfer and Disbursements pages**, every payee abroad is marked in the
To list with its fee ("abroad: 25.00 USD fee"). Choosing one shows the quote first: what
you send, the fee, the total that leaves the account, what arrives, the rate (and the
mid-market rate it came from), the rail and when it runs out. Give the amount in either currency: the paying account's (what leaves
it) or the payee's (what arrives). Nothing is paid until **Confirm and pay**. A quote that
ran out or was already used is replaced by a fresh one for the same amount received, shown
to confirm again, never taken silently. The lists show what each payment abroad cost and
at what rate, and why a failed one failed.

**What the currency cost.** The customer pays the quote, but the Bank buys the
currency when the correspondent pays, at the rate it deals then. Each completed payment
abroad comes back with that rate and its dollar cost (`settled`), and is booked at it
(see Balances below): the gap between the quote and the cost is the Bank's exchange gain
or loss. **A payment abroad left pending** for `FX_PENDING_HOURS` (24; 0 = never) is
cancelled by the Broker, its hold released, with the reason ("expired: … get a new
quote") and an audit entry of its own (`broker`), so the rate never drifts far: the
customer quotes again. The Broker checks every `FX_EXPIRY_SECONDS` (60).

Rates are fixed-point (`NUMERIC(18,8)`, `rust_decimal`), never floats. Currencies:
GBP (Bacs), EUR (SEPA), and CAD, MXN, CHF, JPY, AUD by wire (`FX_CURRENCIES`).

```bash
curl $CA -X POST $B/v1/fx/quotes -H "$APP" -H "$WHO" -H 'content-type: application/json' \
  -d '{"debtor_account": "ACC-00001001", "creditor_account": "EXT-00001003", "send_amount_minor": 10000}'
# {"id": "Q-3f…", "rail": "bacs", "source_amount_minor": 10000, "source_currency": "USD",
#  "target_amount_minor": 7821, "target_currency": "GBP", "rate": "0.7821", "mid_rate": "0.79", …}
curl $CA -X POST $B/v1/payments -H "$APP" -H "$WHO" -H 'content-type: application/json' \
  -H "idempotency-key: $(uuidgen)" -d '{"amount_minor": 7821, "currency": "GBP", "debtor_account": "ACC-00001001",
       "creditor_account": "EXT-00001003", "fx_quote_id": "Q-3f…"}'
```

For testing, the correspondent is **`correspondent-mock`** (`services/correspondent-mock`):
internal only, labelled MOCK. Its rates drift up to ±0.2% a
minute (`MOCK_FX_FIXED=true` holds them still); it checks each file's totals and refuses
malformed ones; results come `MOCK_RESULT_SECONDS` (30) after upload; an amount ending in
.13 fails ("account closed"), and so does a payee named "REJECT ME"; its page shows the
nostro balances. The Broker finds it at `CORRESPONDENT_URL` with `CORRESPONDENT_TOKEN`
(without the token, or with a blank one, payments abroad are off).

It runs in Kubernetes and Compose as one more service, `correspondent-mock`, over HTTPS
with its own certificate (`correspondent-mock.crt`), and with no Ingress and no published
port. Only the Broker (rates) and the Settlement app (files and results) can reach it: in
Kubernetes the network policy admits just those two and lets the mock connect to nothing;
in Compose it sits alone with them on the internal `correspondent` network.

What it has taken is kept in `MOCK_STATE_DIR` (`/state`, its own volume:
`correspondent-mock-state` in Kubernetes, `mockstate` in Compose) as one `state.json`,
rewritten whole after each change: each file's name, SHA-256 and payments (instruction,
amount, currency and beneficiary name; no account numbers), their results, and the nostro
accounts. So a restart picks up where it left off: a file sent before it is still found
by name and still answered, and the Settlement app's "already there?" check sees what
the mock really has. The rates start afresh. To start the mock clean, delete the volume
(or `state.json`). Without `MOCK_STATE_DIR` it keeps everything in memory, and a restart
forgets every file, so a payment whose file was sent before it stays *submitted*.

## Accounts

Every account has an **account reference** the Broker assigns. Every app, URL, log line
and instruction uses it; the account's own number is never used to refer to it. The
prefix says which **family** it belongs to, and one sequence numbers all three, so a
number is never used twice (`ACC-00001001`, then `EXT-00001002`). References can have gaps
(a refused open still uses one up).

| Family | Prefix | What | Opened in |
|---|---|---|---|
| Bank | `ACC-` | This Bank's own accounts: deposits, and the credit cards it issues. Always USD | Account Management (`/accounts`) |
| External | `EXT-` | Accounts at other banks (cards issued elsewhere were too, until they became bills) | External accounts (`/money/accounts`) |
| Billing | `BIL-` | Bills: one person's account with a biller from the directory (City Power), paid by ACH or check as the biller is | Bill Payment → My bills |

| Kind | Family | Encrypted, shown masked | Plain, shown in full | Checks | Currency |
|---|---|---|---|---|---|
| `deposit` | ACC | account number (10 random digits, issued by the Broker) | the Bank's routing number, checking/savings | | USD |
| `credit_card` | ACC | card number (the Bank's BIN, 7 random digits and a check digit; issued) | limit, expiry (4 years on) | limit up to $10m | USD |
| `us_bank` | EXT | account number (4–17 digits) | routing number, checking/savings | ABA checksum; at the Bank's own routing number, someone at this Bank (paid by book) | USD |
| `foreign_bank` | EXT | UK account number (8 digits), IBAN, or other account number | scheme (`bacs`, `sepa` or `wire`), sort code or BIC, country | format; IBAN length per SEPA country, mod-97 | GBP (Bacs), EUR (SEPA), or CAD / MXN / CHF / JPY / AUD (wire) |
| `card` | EXT | card number | brand, expiry | **no longer opened** (400): add the card as a bill; the old ones are closed | any |
| `biller` | BIL | the customer's number with the biller (1–22 letters and digits, long enough for a card number; other characters are dropped) | the biller (from the directory), a nickname | the biller must be active | USD |

### Billers

The **biller directory** holds the companies people pay bills to, shared by everyone:
each one's name, kind (utility, card issuer, phone and internet, insurance, loan,
government, other) and US mailing address. A bill is one person's account with one of
them: the biller, their account number with it (sealed) and a nickname. **A card issued
elsewhere is a bill too:** its issuer is the biller (kind `card_issuer`) and the card
number is the account number with it. The Bank's own credit cards are listed in Bill
payments next to the bills, and paid from a deposit by book, at once.

**Only electronic billers are shared** (phase 9). A biller with only its address is
**private** to whoever added it: nobody else finds it, fetches it or adds a bill with it,
and it never stops anyone else adding the same one. Admins see every biller.

- **Paid by check** while a biller has only its address: Settlement writes a check file,
  someone prints and mails the checks, and records each one's result.
- **Cleared for electronic payment** once an admin adds its bank details (routing number,
  account number, checking or savings; the number is sealed under `biller:<id>`, masked
  and fingerprinted like any other, and only admins ever see it masked). It's paid by
  ACH from then on, **shared with everyone**, and belongs to no one (`added_by` is
  cleared; the audit log keeps who added it). Its pending check payments, not yet in a
  file, move to ACH at once.
- **Review**: admins list the private billers (`GET /v1/billers?review=true`, Bill
  Payment → Billers → Waiting for review), likely copies of a shared biller (same name
  and ZIP code) first, and either clear one or **merge** it into the shared biller it
  copies (`POST /v1/billers/{id}/merge`): its bills move there, and are paid by ACH, and
  it's retired. A merged bill keeps its old duplicate-check fingerprint (it can't be taken
  again without opening the customer number), so the retired biller remembers which
  biller it went into, and a bill added to that biller later is checked against what it
  would have been with each biller merged into it: the same number isn't added twice.
  (Two bills someone already had before the merge, one with each biller, stay: they
  can't be compared without opening them.)
- **Search** with `GET /v1/billers?q=` (two characters at least, any case): up to 20
  active billers whose name contains it, those starting with it first, each with its
  address and how it's paid: the shared ones and the asker's own private ones.
  `?mine=true` lists the asker's private ones.
- **Not listed?** Anyone may add a biller with its name, kind and full address: it's
  theirs, paid by check (one shared biller per name and ZIP code, and one private one
  per person). Only admins correct one, clear it, merge it or **retire** it: a retired
  biller can't be found by users, chosen for a new bill or paid.
- `SEED_BILLERS=true` fills an empty directory with made-up billers: some electronic
  (shared), some by check (private to `seed`, so only admins see them), two card
  issuers. Since phase 9 neither Compose nor the cluster sets it: admins add the
  directory's billers by hand. The regression adds its own.

Bills from before the directory (which named an EXT- bank account instead) are closed by
its migration, keeping their history: a biller needs an address they never had.

### Owners

Every account has an **owner**, the Identity user it belongs to, and every instruction
records who **submitted** it (`submitted_by`), both taken from the signed-in person's
identity token, never from what a page sends.

| | user | admin |
|---|---|---|
| See accounts | their own (anyone else's is 404) | all, with their owners: Accounts, External accounts and My bills group them by owner, each under a heading with how many (and, for the Bank's own, what they hold and owe) |
| Open an account | for themselves | for anyone (`"owner"` in the body) |
| Pay from and to | their own accounts only | any |
| See instructions | ones they submitted, or that touch their accounts | all |
| Cancel an instruction | ones they submitted | any |
| Freeze, unfreeze, close, give to someone else | no (403) | yes |
| Activity (audit log) | their own changes | everyone's |

To a user, someone else's account reads exactly like one that doesn't exist ("isn't one
of yours"), so references in use can't be found by trying them. An outside account or a
bill can be open once **per person**: two people may each add the same landlord, and
neither learns the other has. The Settlement app works for the whole Bank and sees
everything. The rules are in `services/broker/src/auth.rs` (who sees what) and
`account_checks.rs` (which accounts an instruction may use).

**Accounts from before owners** belong to one person, named once when the migration
runs: set `EXISTING_DATA_OWNER` (an Identity user name) for `broker migrate`
(`k8s/secrets.env` or `.env`). On a database that already has accounts or instructions,
the migration refuses to run without it. Instructions take their submitter from the audit
log, or that same person when the log has no record (older ones predate it).

The Bank's identity is `BANK_ROUTING_NUMBER` (default `091000019`) and `BANK_CARD_BIN`
(default `92026110`): its deposits are numbered under the one, its cards under the other,
and its ACH files are sent from that routing number. Issued numbers are random, not
counted up, so one says nothing about another or how many there are; a unique keyed
fingerprint keeps them from ever being issued twice (the Broker draws again on a clash). The Broker, External accounts and
Settlement read them.

- **Numbers are sealed.** When an account is opened (or a number issued), the Broker
  validates the number, encrypts it to the Settlement app's public key (HPKE: X25519,
  HKDF-SHA256, ChaCha20-Poly1305; see `crates/sealing`), and stores only that, a masked
  copy and a keyed fingerprint. **The Broker can't decrypt it:** only the Settlement app has
  the private key, and it decrypts only in memory, to write transaction files. A sealed
  number is bound to its account reference, so it can't be copied onto another account.
- **Masked everywhere:** all but the last 4 characters are X (`XXXXX6789`,
  `XXXX XXXX XXXX 4242`). API responses, pages and logs never carry a full number. A
  rejected form is shown again without the number.
- **No duplicates:** the same bank account or bill can't be open twice (409, naming
  the open one), found through an HMAC fingerprint, since the encrypted values can't be
  compared.
- **No external cards:** `{"kind": "card"}` is refused with a pointer to Bills, and the
  number sent with it is dropped unread. The migration `20261205000000_cards_are_bills.sql`
  closed the open ones (a CHECK keeps them closed) and cancelled any instruction still
  waiting on the card rail, logging each in the audit log as `migration`. CVVs were never
  taken or stored.
- **Status:** `active` ⇄ `frozen`, and either can become `closed`, which is final. Other
  moves are refused with 409. No delete: accounts are closed, never removed. A
  **deposit** closes only at 0.00 and with nothing in flight: while it holds money (or
  is overdrawn), or while an instruction from or into it is pending or awaiting the
  bank, closing is refused with 409 saying what's left. Move the money out with an
  ordinary transfer or payment first, and let instructions finish or cancel them. The
  check holds the deposit's ledger lock to the commit, and a new instruction looks
  again under that lock, so none slips in as it closes.
- **Accounts from before the families** (one `accounts` table, all `ACC-`) became EXT-
  accounts with the same number (`ACC-00001001` → `EXT-00001001`) in the migration
  `20261128000000_account_families.sql`, and their instructions were rewritten to match.
  Their numbers stay sealed under the old reference until the Settlement app, the only
  holder of the private key, re-seals them under the new one. It does that by itself at
  start-up (`GET` / `POST /settlement/reseal`; all at once or none, retried every minute
  until it works). Old pending instructions between two outside accounts are left out of
  every file from then on, since the Bank no longer moves money between them: cancel them.
- Rules live in `crates/common/src/accounts.rs` and `account_rules.rs`; the tables are
  created by the migrations in `services/broker/migrations/`.

```bash
# The Bank's own: a deposit, or a credit card (the Broker issues the number)
curl $CA -X POST $B/v1/bank-accounts -H "$APP" -H 'content-type: application/json' \
  -d '{"name": "Jane Doe", "details": {"kind": "deposit", "account_type": "checking"}}'
#   {"kind": "credit_card", "credit_limit_minor": 500000}
# External
curl $CA -X POST $B/v1/external-accounts -H "$APP" -H 'content-type: application/json' -d '{"name": "Acme",
  "details": {"kind": "us_bank", "routing_number": "021000021", "account_number": "123456789", "account_type": "checking"}}'
# Other kinds' details:
#   {"kind": "uk_bank", "sort_code": "12-34-56", "account_number": "31415926"}
#   {"kind": "eu_bank", "iban": "DE89 3704 0044 0532 0130 00", "bic": "COBADEFFXXX"}
#   {"kind": "other_bank", "country": "CA", "bic": "ROYCCAT2", "account_number": "0001234567"}  (+ "currency": "CAD")
#   (no "card": a card issued elsewhere is a bill, with its issuer as the biller)
# A biller in the directory (anyone; paid by check), then a bill with it
curl $CA -X POST $B/v1/billers -H "$APP" -H 'content-type: application/json' \
  -d '{"name": "City Power", "category": "utility", "address": {"line1": "1 Grid Way", "city": "Springfield", "state": "IL", "postal_code": "62701"}}'
curl $CA -H "$APP" "$B/v1/billers?q=power"
curl $CA -X POST $B/v1/billing-accounts -H "$APP" -H 'content-type: application/json' \
  -d '{"biller_id": 1, "customer_number": "CP-1234-5678", "nickname": "Electric"}'
# An admin makes it electronic: its bills are paid by ACH from now on
curl $CA -X PATCH $B/v1/billers/1 -H "$APP" -H 'content-type: application/json' \
  -d '{"bank": {"routing_number": "021000021", "account_number": "7770001112", "account_type": "checking"}}'
curl $CA -H "$APP" "$B/v1/external-accounts?status=active"
curl $CA -H "$APP" "$B/v1/accounts?family=bank,billing"     # every family at once
curl $CA -X PATCH $B/v1/bank-accounts/1 -H "$APP" -H 'content-type: application/json' -d '{"status": "frozen"}'
```

### Balances (the ledger)

The Broker keeps a double-entry ledger of the Bank's own accounts (ACC-): every entry's
lines sum to zero (the database refuses one that doesn't, at commit), between customer
accounts and the Bank's own books (`GL:cash`, `GL:opening`, `GL:card-purchases`, and a
`GL:clearing:<rail>` per rail). Entries are only ever added: the `broker` role can't
change or delete one. Each ACC- account comes back with `balance_minor` and `held_minor`.

| What | Posted |
|---|---|
| a book transfer or payment (ACC → ACC, or to someone at this Bank) | at once: one side down, the other up |
| a payment out (ACH, check, Bacs, SEPA, wire) | when it completes: the deposit down, the rail's clearing account up |
| an ACH pull into a deposit | when it completes |
| cancelled or failed | nothing |
| an admin's cash deposit / card charge | at once |

- **No overdrafts.** A deposit may spend what's *available*: its balance less its holds
  (the payments out of it still pending or submitted; a payment abroad holds what it
  costs in dollars). An instruction that needs more is refused (400 "insufficient
  funds"). The check and the instruction share a transaction, with the account locked,
  so two at once can't both spend the same money.
- **Cards.** A card's balance is negative while something is owed on it. An admin posts
  its purchases, up to its credit limit; a bill payment can't pay more than is owed.
- **Opening balances are demo money.** When the ledger arrived, each deposit that wasn't
  closed was given 10,000.00 USD, invented so the demo had something to spend (logged as
  `ledger.opening`, against `GL:opening`). Statements show it as "Demo opening balance
  (not real money)", and the Bank's home page says so. A new deposit opens at 0.00: it's
  funded by incoming payments or an admin's cash deposit.
- **Payments abroad** are booked at the correspondent's rate when they complete: the
  deposit pays the quoted dollars, `GL:fx-conversion` buys the currency (dollars in, the
  currency out), the currency leaves `GL:nostro:<currency>`, and the quote less the cost
  goes to `GL:fx-gain-loss` (positive: a gain). The deposit pays the flat fee too, to
  `GL:fee-income`.
- **Nostro reconciliation.** The Settlement app checks the correspondent's statement
  (`/nostro`) against the ledger's nostro movements (`GET /settlement/nostro?since=`),
  payment by payment, since the statement began. Its page shows each currency's balance
  there, what both sides moved, and every difference (paid there but not booked, booked
  but not paid there, or different amounts), with the exchange gain or loss so far; the
  poller logs a warning when the differences change. A difference is only flagged:
  payments abroad keep going. (One the correspondent paid whose result isn't recorded
  yet is shown as waiting, not as a difference.)

```sh
curl $CA -X POST $B/v1/bank-accounts/1/deposits -H "$APP" -H "$WHO" -H 'content-type: application/json'   -d '{"amount_minor": 50000, "memo": "branch deposit"}'          # admins
curl $CA -X POST $B/v1/bank-accounts/2/charges -H "$APP" -H "$WHO" -H 'content-type: application/json'   -d '{"amount_minor": 4250, "merchant": "Corner Grocery"}'       # admins, a card
curl $CA -H "$APP" -H "$WHO" "$B/v1/bank-accounts/1/ledger?limit=50"   # its statement, newest first
```

## Settlement (transaction files)

The Settlement app (https://settlement.localhost) shows how many instructions are pending
on each rail. **Write … file** then:

1. claims them from the Broker, which re-checks their accounts and moves them to
   `submitted` in a new batch (instructions that fail the check stay pending);
2. decrypts each party's number with the private key, in memory;
3. writes the file to the outbox, **sealed** (`$OUTBOX_DIR/<rail>/<name>.sealed`,
   owner-only, written atomically; see below);
4. for Bacs, SEPA and wires, uploads the file to the correspondent bank: if it refuses
   the file, the file comes back out of the outbox and the batch is released (an upload
   that gets no answer is tried again; the correspondent gives the same file the same id);
5. reports the file name and SHA-256 (and the correspondent's id for it) to the Broker,
   or releases the batch (its instructions go back to pending) if anything failed. Once
   the Broker knows the correspondent has a Bacs, SEPA or wire file, the app deletes it
   from the outbox: nothing here needs it again.

**An upload that gets no answer may still have arrived**, and releasing its batch would
send the same payments again in a new file. So the app first asks the correspondent
whether it has a file by that name (`GET /files?name=`): if it has, the batch is written
with its id; only a "no" releases it. If even that gets no answer, the batch stays
**claimed**, its file in the outbox, and the page says so.

**Batches left claimed** (that, or a crash between writing a file and telling the
Broker) are finished in the background: every `RECOVER_SECONDS` (60), each batch claimed
for more than `RECOVER_STALE_MINUTES` (10) is **written** if its file is in the outbox
(and, abroad, the correspondent has it), **released** if there's no file or the
correspondent says it never got it, and left for the next round if the correspondent
can't be asked. This judges from the app's own outbox, so each batch is finished only by
an app with the outbox that claimed it. Each outbox has an id (`outbox-id` in its folder,
made the first time, `O-` and 16 hex digits); the app names it on every claim, the Broker
keeps it on the batch (`outbox`), and refuses a written or a release that names another
(409). A second Settlement app with its own outbox (another replica, say) leaves the
first one's batches alone, so recovery can stay on everywhere; apps sharing one outbox
folder share its id, and see the same files. `RECOVER_STALE_MINUTES=0` turns recovery
off. A batch claimed by an outbox that's gone for good isn't recovered, since nothing
here can tell whether its file was sent: an admin **finishes it by hand** on its batch
page (`finish.rs`), once it's been claimed 10 minutes.

| The batch | Abroad: the correspondent (`GET /files?prefix=`) | May be |
|---|---|---|
| ACH, checks | — | released or marked written, once the admin ticks that they checked whether the file was sent |
| abroad | has one file for it | marked written, with that file and its id (its results are collected as usual) |
| abroad | never got one | released |
| abroad | has several, or can't be asked | nothing yet |

A reason is required, and one `settlement.finish_by_hand` audit row records it. A batch
marked written by hand has no SHA-256 (and, at home, maybe no file name): no one has
them (`by_hand`). The Broker allows it only for a named admin, for the outbox the batch
is still claimed by. (A batch claimed through the API without an `outbox` is finished
by whoever claimed it, and never recovered.)

The correspondent answers for each payment later. Every `CORRESPONDENT_POLL_SECONDS`
(15) the app asks about each batch still waiting and records the results itself,
`completed` or `failed` with the correspondent's reason ("account closed"); the Broker
logs them as `settlement-app`. ACH and check results are still recorded by hand on the
page.

The files hold the decrypted numbers, so they're **never on disk in plain text**: each
is sealed to the Settlement app's own key, the same way the Broker seals account numbers
(HPKE, bound to the file's name, so a sealed file renamed won't open). Whoever takes an
ACH or check file to the bank opens it with the app's private key:

```sh
kubectl -n payment-system exec deploy/settlement-app -- \
  service open-file /outbox/files/ach/ach-000012-20261128T101500.ach.sealed > ach-000012.ach
```

(In the image the app is `/usr/local/bin/service`; `open-file` reads `SEAL_PRIVATE_KEY`, already set in the pod.) The Broker's SHA-256 is of
the plain file, what the bank gets. Files abroad go to the correspondent straight from
memory and are deleted once it has them. The rest don't stay either: the app deletes
each one `OUTBOX_KEEP_DAYS` days after it was written (14 by default), checking at
start-up and then hourly, and logs each file it deletes. The Broker keeps each file's
name and SHA-256 for good. The same sweep seals any file an older version left in plain
text (keeping its age, so it's still deleted on time), and makes the outbox folders 0700
and the files 0600 again if anything loosened them. In Kubernetes the outbox is `/outbox/files`, a folder
of the app's own: the volume's root belongs to root and is world-writable.

| Rail | File | Notes |
|---|---|---|
| ACH | NACHA, 94-character records in blocks of 10 | a debit entry for the debtor and a credit for the creditor (the Bank's own accounts at its routing number); a PPD batch (class 200) with every debit and the credits for payments and transfers, then a CIE batch (class 220, credits only) crediting billers, with the payer's name and the customer number as the individual ID (22 wide); entry hash and control totals per batch and for the file |
| Bacs | Bacs Standard 18, 100-character records | to the correspondent, paid from the GBP nostro: a credit (99) per payee and one contra (17) debiting the nostro; **header/trailer labels are simplified**, so check them against a bureau's spec before real use |
| SEPA | ISO 20022 `pain.001.001.09` XML | to the correspondent, paid from the EUR nostro (the debtor's bank is the correspondent's BIC); one credit transfer per instruction; SEPA character set |
| Wire | ISO 20022 `pain.001.001.09` XML, cross-border | to the correspondent, paid from the nostro in the payment's currency (`NOSTRO_ID-CCY`); the beneficiary's bank by BIC, charges shared; amounts in the currency's own decimals |
| Check | CSV, one row per check | the check number (the instruction's id), date, amount, the biller's name and mailing address, and the customer number as the memo; written from the Bank's own account, so no account number is in it. Print and mail them, then record each result |

The page shows batches, counts, totals and file hashes, never file contents. Our own
details at each scheme come from `ORIGINATOR_NAME`, `BANK_ROUTING_NUMBER` (the ACH
origin), `ACH_ODFI_NAME` and `ACH_COMPANY_ID`; at the correspondent, from
`CORRESPONDENT_BIC`, `BACS_SUN` (the service user number it sends our Bacs files under),
`BACS_SORT_CODE` and `BACS_ACCOUNT` (the GBP nostro), `SEPA_IBAN` (the EUR nostro) and
`NOSTRO_ID` (the others); test defaults in `services/settlement-app/src/main.rs`, which
match `correspondent-mock`'s. It reaches the correspondent at `CORRESPONDENT_URL` with
`CORRESPONDENT_TOKEN`: without it, those rails' batches are released unsent. Book
transfers have no file.

### Keys

```bash
cargo run -p settlement-app -- keygen      # or: docker run --rm paysys-settlement-app service keygen
```

prints a fresh set:

| Setting | Who has it | What for |
|---|---|---|
| `SEAL_PUBLIC_KEY` | Broker | seal numbers (can't open them) |
| `FINGERPRINT_KEY` | Broker | spot duplicate accounts |
| `SEAL_PRIVATE_KEY` | **Settlement app only** | open numbers to write files |
| `SETTLEMENT_TOKEN` | Broker, Settlement app | the Settlement app's calls: `/settlement`, bank results |
| `APP_TOKEN` | Broker, Funds Transfer, Disbursements, Bill Payment, Accounts, External accounts, Money | the other web apps' calls to the Broker |
| `IDENTITY_SIGNING_KEY` | **Identity only** | signs the identity tokens the components pass to the Broker |
| `IDENTITY_PUBLIC_KEY` | Broker | checks them |
| `SESSION_CHECK_TOKEN` | Identity, the Bank, every component | asking Identity whether a session is good |
| `CORRESPONDENT_TOKEN` | Broker, Settlement app, correspondent-mock | calls to the correspondent bank (`k8s/correspondent-keys.env`) |
| `BINDING_KEY` | Broker, Settlement app (the same) | bindings: see below |

If the keys don't match, the Settlement page says so and won't write files. Losing the
private key means the stored numbers can't be decrypted again: keep a copy safe.

### Bindings: what a file is made from can't be changed in the database alone

Whoever can write to the payments database (a leaked Broker password, an injected query,
a doctored backup) could otherwise send a payment elsewhere: seal their own account number
for a payee's reference, change a routing number, a biller's address, or an instruction's
amount or parties. So the Broker binds what every file is made from with a keyed MAC,
`BINDING_KEY`, which the database never sees (`services/broker/src/bindings.rs`):

- each account's **party** (its details as the Settlement app gets them: routing number,
  BIC, the sealed numbers and the reference they're sealed to, a bill's biller and
  mailing address), in `party_bindings`;
- each **instruction**'s parties, amount, currency, reference, rail and rate, in its
  `binding` column.

It binds them when they're legitimately written (an account opened, a biller changed or
merged, a number sealed again, an instruction made or moved to ACH), and only after
checking the binding as it stood before, so a change made behind its back is never made
to look legitimate. A claim leaves out, pending, any instruction whose bindings don't
check (`settlement.binding_failed` in the audit log: an admin looks into it), and the
Settlement app checks them again before it writes a file.

Everything from before bindings is bound once, at the Broker's first start with this
version (recorded in `binding_backfills`, which the Broker's role can add to but not
change). On top of that, the Broker's role can no longer change who an instruction pays,
its amount or an account's routing details at all (column grants), and the database
logs every change to those columns itself (`database.change`, columns only), whoever
makes it.

To change `BINDING_KEY`: `settlement-app keygen --rotate` makes a new one along with the
seal and fingerprint keys, and prints it as `BINDING_KEY` with the current one as
`BINDING_KEY_OLD`, for both services. Restart the Broker, then the Settlement app. At
start-up the Broker binds again with the new key everything that checks with the old.
Then remove `BINDING_KEY_OLD` from both and restart them again.

### Rotating keys

The seal keys, the fingerprint key and the binding key can be replaced without stopping
anything:

```bash
# With the current SEAL_PRIVATE_KEY, FINGERPRINT_KEY and BINDING_KEY in the environment:
cargo run -p settlement-app -- keygen --rotate
```

prints new keys for each service, with the current ones carried as `*_OLD`:

| Setting | Broker | Settlement app |
|---|---|---|
| `SEAL_PUBLIC_KEY` | new | |
| `SEAL_PRIVATE_KEY` | | new |
| `SEAL_PRIVATE_KEY_OLD` | | the old one |
| `FINGERPRINT_KEY` | new | new (only during a rotation) |
| `FINGERPRINT_KEY_OLD` | the old one | the old one |
| `BINDING_KEY` | new | new (the same) |
| `BINDING_KEY_OLD` | the old one | the old one |

1. Put them in `k8s/broker-keys.env` and `k8s/settlement-keys.env` (Compose: `.env`,
   where `FINGERPRINT_KEY` and `FINGERPRINT_KEY_OLD` serve both, and so do `BINDING_KEY`
   and `BINDING_KEY_OLD`), apply, and restart the **Broker first**, then the Settlement
   app. At start-up the Broker binds every account and instruction again with the new
   binding key (only those that check with the old).
2. The Settlement app opens every sealed number with the old key and seals it again with
   the new one, and works out each fingerprint again with the new key. It checks each
   against the old fingerprint, so nothing it writes is a guess. The Broker swaps them all
   in one transaction, with the key it records as active (`fingerprint_key`), so a
   fingerprint is never compared with one made with another key: duplicates and payees at
   this Bank are found throughout. One audit row (`keys.rotate`) records it.
3. The outbox's files are sealed again with the new key when it's tidied (at start-up and
   every hour), keeping their age.
4. When the Settlement page says the rotation is finished, remove every `*_OLD` line (and
   the Settlement app's `FINGERPRINT_KEY`) and restart both.

The Broker won't start with a `FINGERPRINT_KEY` that isn't the active one unless it also
has the active one as `FINGERPRINT_KEY_OLD`. Until the rotation is done it keeps
fingerprinting with the old key.

### Rotating tokens

A shared token can be changed without refusing anyone meanwhile. The service that checks
it also accepts the one it replaces, given as `*_OLD` (one, or several separated by
commas); callers only ever send the token itself.

| Token | Checked by | Its `*_OLD` goes in |
|---|---|---|
| `APP_TOKEN` | Broker | `k8s/broker-keys.env` |
| `SETTLEMENT_TOKEN` | Broker | `k8s/broker-keys.env` |
| `SESSION_CHECK_TOKEN` | Identity | `k8s/identity-keys.env` |
| `CORRESPONDENT_TOKEN` | the correspondent (here, the mock) | `k8s/correspondent-keys.env` |

1. Make a new token (`keygen` prints fresh ones). Where it's checked, set the new one
   and put the old one in `*_OLD`; restart that service. Both are accepted now.
2. Give the new token to every caller (the other `*-keys.env` files) and restart them,
   in any order. `CORRESPONDENT_TOKEN`'s callers share its file, so step 1 already
   gave it to them: restart them.
3. Remove `*_OLD` and restart the service that checks it: the old token is refused.

In Compose, one `.env` serves everyone: set the new token and `*_OLD` together,
`docker compose up -d`, then remove `*_OLD` and do it again.

A service won't start with an `*_OLD` that is its own token, shorter than 32 characters,
or (the Broker) shared between `APP_TOKEN` and `SETTLEMENT_TOKEN`. The Broker and
Identity log at start-up while one is set.

### Who may do what

- **People** sign in at Identity and get a session (below). Every page of every
  component needs one; only `/health` (for probes and the home page) and the stylesheet
  are open. A form sent from another site is refused with 403, so a page elsewhere can't
  use a signed-in browser.
- **The Bank** passes requests on, but never the browser's `Authorization`,
  `X-Acting-User`, `X-Identity-Token`, `X-Forwarded-*` or `Forwarded` headers: it sets
  `X-Forwarded-For` to the address it saw. It refuses paths that aren't plain (`..`,
  `//`, encoded dots or slashes: 400), bodies over 1 MiB (413), and never routes
  `/internal` (Identity's session check).
- **The components** call the Broker with `APP_TOKEN`, and name the signed-in person
  only with Identity's token for them (`X-Identity-Token`, 60 seconds, PASETO v4.public).
  The Broker checks it against `IDENTITY_PUBLIC_KEY`: a bad one gets 401. It keeps no
  users of its own and takes no other word for who someone is: the old `X-Acting-User`
  header is refused (400). They may open accounts, create, list and cancel instructions,
  read `/summary`, always for that person: every account and instruction call names one,
  reads included (400 without), and sees only what that person may (see [Owners](#owners)).
- **The Settlement app** calls it with `SETTLEMENT_TOKEN`: claim batches and receive
  sealed numbers, read instructions, and record bank results. It's the only caller that
  can mark an instruction completed or failed, and it can't open accounts or create or
  cancel instructions.
- **Admins** manage users at Identity (`/identity/users`); the Broker has no sign-in or
  user endpoints. The role in the identity token decides the rest: only an admin freezes,
  closes or reassigns accounts, opens one for someone else, or sees other people's
  accounts, instructions and audit entries.
- Anything else that can reach the Broker gets 401; only `/health`, `/health/db` and
  answer without a token (`/status`, with the Broker's version, host and database details,
  needs one of the two). Rules: `services/broker/src/auth.rs`.

### Identity: sign-in and sessions

Sign-in lives in **Identity** (`services/identity`), at https://bank.localhost/identity.

- **Its own database**, `identity`, on the same Postgres, with its own role. `identity
  migrate` (as the admin) creates it, sets up the role and copies the users, with their
  password hashes, from the Broker's database; running it again copies only newer rows.
- **Sessions.** Signing in sets one cookie, `__Host-session` (Secure, HttpOnly,
  SameSite=Strict, Path=/, no Domain), holding 32 random bytes. The `sessions` table keeps
  only their SHA-256. A session ends **20 minutes after it was last used**, when its user
  signs out, is disabled or has their password changed, or from their account page ("End"
  or "Sign out everywhere"). Every 30 minutes (and at start-up) a sweep deletes expired
  and stale rows; one replica at a time sweeps. The table is `UNLOGGED` (no WAL), so
  Postgres empties it after a crash or unclean shutdown: everyone signs in again. A clean
  restart keeps it.
- **Back where you were.** A page without a session sends the browser to
  `/identity/sign-in?return=<path>`, and back afterwards. Only paths on this host under
  `RETURN_PREFIXES` (default `/`) are followed. A form sent after the session ended isn't
  carried out: the browser goes back to its page, with a notice.
- **Every component checks the session** with Identity (`crates/common/src/session.rs`),
  and remembers a good answer for at most 10 seconds (never past the session's end). So a
  signed-out or disabled user is refused everywhere within 10 seconds. If Identity can't
  be reached, the component shows "Can't check your sign-in" (503) and lets no one in.
- **Checking a session.** Components `POST /internal/sessions/validate` with
  `{"session": "<cookie value>"}` and `Authorization: Bearer <SESSION_CHECK_TOKEN>`. A good
  session answers 200 with `user`, `role`, `expires_at` and a 60-second identity token for
  the Broker (PASETO v4.public, signed with `IDENTITY_SIGNING_KEY`); anything else 401.
  The Bank doesn't route `/internal`, so browsers can't reach it.
- **Pages:** `/identity/account` (who you are, your sessions, change your password) and
  `/identity/users` (admins: add people, change roles, disable, set passwords). Sign-ins
  are limited (below), and changes go to Identity's own `audit_log`.

`identity keygen` prints `IDENTITY_SIGNING_KEY`, `IDENTITY_PUBLIC_KEY`, `SESSION_CHECK_TOKEN`
and `IDENTITY_DB_PASSWORD`; the first admin of a fresh database comes from `identity
add-admin <name>`.

### Sign-ins and the audit log

Each person has their own name and password, in Identity's `users` table: an argon2id
hash of the password (never the password itself), a role, and whether they're active.
The components never see passwords or hashes. Names are 1-64 letters, digits, `.`, `_`,
`-` or `@`.

A new password must be 16 to 256 characters with no space at either end, have at least 6
different characters, not be one piece repeated (`horsebatteryhorsebattery`), not contain
the person's name, and not contain a very common password or keyboard run (`password`,
`qwerty`, `123456`, `letmein`, …). Existing passwords keep working.

Identity limits sign-in attempts, so passwords can't be guessed quickly and a flood of
guesses can't hold everyone else up (`crates/common/src/throttle.rs`):

- **5 wrong passwords in a row** for a name, from one address: then one more try a
  minute, even with the right password. A right one clears it. It's per address, so
  someone guessing elsewhere can't lock a person out.
- **30 attempts that aren't right a minute** from one address, whatever the names.
- Either way the sign-in page shows **Too many sign-in attempts** (429) with how long to
  wait.
- At most two password checks run at once. One that can't start within 2 seconds gets
  503 ("too many sign-ins at once") rather than waiting.

The address is the browser's as the Bank sees it. In Kubernetes only Traefik reaches the
Bank (`BEHIND_PROXY=true`: it takes the last `X-Forwarded-For` entry, the one Traefik
added) and only the Bank reaches Identity's pages, so Identity trusts the one address the
Bank passes on. Anywhere else that header is ignored. The limits are kept in memory: a
restart clears them.

- **Admins** use **Identity** (`/identity/users`) to add people, choose their role
  (`admin` or `user`), set a new password, and disable or re-enable them. Nobody is
  deleted, so a name in the audit log always means the same person. An admin can't
  disable or demote themselves, so there's always one admin left. A user who isn't an
  admin gets 403 there.
- **Everyone** can change their own password, and see and end their sessions, on
  **Your account** (`/identity/account`), linked in every header.
- A disabled user, or one whose password was changed, has their sessions ended at once:
  every component refuses them within 10 seconds.

**The first admin** comes from the command line, with a password typed twice (hidden):

```bash
kubectl -n payment-system exec -it deploy/identity -c identity -- service add-admin <name>  # Kubernetes
docker compose exec identity service add-admin <name>                                      # Compose
```

It runs inside Identity's container with its own database login, so it needs nothing
extra. It won't replace an existing user. Everyone else is then added at
`/identity/users`.

**Users from before Identity.** The Broker used to keep users itself. Its migration
`20261201000000_retire_users.sql` renames that table to `retired_users` (nothing is
deleted) and `broker migrate` takes the Broker's own access to it away, so the Broker
can't read the password hashes. Identity's `migrate` copies the users from it, under
either name, so everyone keeps their password. Once Identity has them all, an admin may
drop it: `kubectl -n payment-system exec db-0 -c postgres -- psql -U payments payments -c
'DROP TABLE retired_users'`. `broker add-admin` is gone: it says to use `identity
add-admin`.

Every change goes through the Broker with the signed-in person's name and Identity's
token for them (above), and the Broker refuses a change without one. It
writes an `audit_log` row in the same transaction as the change: when, who, from which
app, what, and to what. A change never happens without its row, and the row never
contains account numbers. Its database role may add and read rows there but never change
or delete them, so the log can't be rewritten from the Broker.

| Logged | When |
|---|---|
| `account.open`, `account.status` | an account is opened, frozen, unfrozen or closed |
| `instruction.create`, `instruction.status` | an instruction is created, cancelled, completed or failed |
| `settlement.claim`, `settlement.written`, `settlement.release` | a batch is claimed for a file, its file written, or the claim given back |
| `user.create`, `user.change`, `user.password` | a user is added, made admin or user, disabled or enabled, or their password set (by an admin, or by themselves) |

The Money hub's **Activity** page (`/activity`, `?actor=<name>` for one person) shows the
newest 200 changes; the Broker's `GET /audit` gives them to the web apps.

#### Request IDs

Every browser request gets an ID from the Bank (`R-` and 16 hex digits). The Bank ignores
any `X-Request-Id` the browser sends. The ID then goes, in `X-Request-Id`, to the
component, to Identity's session check, to the Broker and to the correspondent. Every
service but the Bank keeps a well-formed ID it's given (8-64 letters, digits, `.`, `_`
or `-`) and makes its own for anything else. While a request is handled:

- every log line carries it (`request{request_id=R-…}`);
- the answer carries it back in `X-Request-Id`;
- error pages show it as a **Reference**, and so does the frontend's error card;
- each `audit_log` row it causes stores it in `request_id`, shown on the Activity page.

To follow one change, take the row's ID and search the Bank's, the component's and the
Broker's logs for it. Each background round of the Settlement app (collecting the
correspondent's results, recovery) makes an ID of its own (`round{request_id=…}`). Rows
from before request IDs, and the Broker's own expiries, have none. The ID only labels
log lines: nothing is decided by it.

### TLS

```bash
cargo run -p settlement-app -- certgen certs        # Compose and `cargo run`
cargo run -p settlement-app -- certgen k8s/certs    # Kubernetes (its own CA)
```

writes a private CA (`ca.crt`, and its key `ca.key`) and certificates signed by it
(`*.key` are secrets; both folders are git-ignored and kept out of Docker builds). The
CA lasts ten years, the certificates two. `ca.key` is only for `certgen renew`: no
service is given it (Compose and Kubernetes name each file they mount). Where each
certificate is used:

| Hop | Protection |
|---|---|
| apps → Broker | HTTPS (`broker.crt`). The apps trust only `ca.crt` (`BROKER_CA`) and check the name, so they can't be pointed at an impostor; there's no plain-HTTP fallback. This hop carries the tokens, sealed numbers, and full numbers while an account is opened |
| Broker → Postgres | `sslmode=verify-full` against `ca.crt` (`db.crt`). Postgres refuses any network connection without TLS (`k8s/postgres/pg_hba.conf`) |
| browser → Ingress (Kubernetes) | HTTPS (`web.crt`); `http://` is redirected to `https://` before reaching an app. Trust `ca.crt` in your browser, or accept the warning once per host |
| browser → app (Compose) | plain HTTP, but the ports are published on 127.0.0.1 only: it never leaves your machine |
| Ingress → app (Kubernetes) | HTTPS (each app's own `<app>.crt`). Traefik trusts only `ca.crt` and checks the app's name (`k8s/traefik-backend-tls.yaml`) |
| Broker, Settlement app → correspondent bank | HTTPS (`correspondent-mock.crt`), trusted only through `ca.crt` (`BROKER_CA`), in Kubernetes and Compose alike. This hop carries the transaction files, with full account numbers |
| Money hub → app `/health` (Kubernetes) | HTTPS: the hub trusts only `ca.crt` (`BROKER_CA`) when its `*_INTERNAL_URL` are `https://`, and won't start with a mix |
| Compose, inside its networks | apps → Broker → Postgres as above; the hub's `/health` checks and browser → app are plain HTTP on the `apps` network and 127.0.0.1 |

In Kubernetes, then, nothing crosses the cluster network unencrypted. Every service
(the Broker and each web app) serves HTTPS whenever `TLS_CERT` and `TLS_KEY` are set;
without them (only sensible for `cargo run` and Compose's web apps) it serves plain
HTTP, and its callers log a warning.

> **Renewing, or a new service's certificate:** issue them again from the same CA,
>
> ```bash
> cargo run -p settlement-app -- certgen renew k8s/certs            # every certificate
> cargo run -p settlement-app -- certgen renew k8s/certs broker web # just these
> ```
>
> then re-apply (or restart, in Compose). `ca.crt` doesn't change, so nothing needs to
> trust anything new. A service key that leaked is replaced the same way. `renew`
> refuses a `ca.key` that isn't `ca.crt`'s, and never issues past the CA's end.
>
> **A new CA** is only needed if `ca.key` leaks, the CA nears its end, or the folder was
> made by an older `certgen` (it threw the CA's key away, so there's no `ca.key`):
> `certgen` into an empty folder, replace every file in `k8s/certs/`, re-apply, and
> trust the new `ca.crt` in your browser.

> **On this laptop:** Norton's Web/Mail Shield intercepts TLS on `localhost` and re-signs
> it with its own untrusted root, so **native** processes (`cargo run`,
> `tests/regression.py` run directly) can't verify the Broker. Compose and Kubernetes
> aren't affected (their traffic stays inside Rancher's VM). Run the regression test in
> CI, or in a Linux container; or use plain HTTP for a quick local `cargo run`.

### Containers

Every container runs as an unprivileged user (the services as 10001, Postgres as 999),
with a read-only root filesystem, no Linux capabilities, no way to gain privileges, the
runtime's default seccomp filter and a memory limit. Pods get no Kubernetes API token.
The `payment-system` namespace **enforces** Kubernetes' `restricted` Pod Security
standard, so a pod that breaks these rules is refused rather than started. Compose
applies the same rules (`x-hardened` in `compose.yaml`).

Third-party images are pinned by digest: a rebuild starts from exactly what was tested.
The services run on Debian 13 (trixie), built with `rust:*-trixie`; the frontend's nginx
on Alpine; Postgres on `postgres:17-trixie`. The services' own images are built locally
(`docker compose build`) and run with `imagePullPolicy: Never`, so they're never pulled
from anywhere.

**Keeping them current.**
- **Weekly, Dependabot** proposes new digests and tags: the Rust and Node build images,
  Debian and nginx, and Postgres. Postgres is pinned in four places (`compose.yaml`,
  `k8s/db.yaml`, and the wait-for-db init containers in `k8s/broker.yaml` and
  `k8s/identity.yaml`); one pull request updates all four, and
  `tests/check_image_pins.py` fails CI if they ever disagree. The regression test reads
  its Postgres image from `k8s/db.yaml`. Merge these once CI is green.
- **Each build** applies Debian's and Alpine's security fixes itself (`apt-get upgrade`
  and `apk upgrade` in the runtime `base` stages). A fix reaches the images on the next
  rebuild, without waiting for a new base image.
- **Weekly, CI scans** those base stages with Trivy (`.github/workflows/images.yml`). It
  fails on a HIGH or CRITICAL finding that has a fix, and reports Postgres's findings
  without failing. A red scan means rebuild and redeploy.
- **Any time, locally:** `scripts/scan-images.sh` (from WSL or any Linux shell) scans the
  images the cluster actually runs (`paysys-*:latest`) and the pinned Postgres, with the
  same Trivy as CI. It prints a summary and saves reports under `./trivy-reports/`.
  `--all` includes unfixed findings, `--severity` changes the levels, and naming images
  scans just those (`--help` for the rest). It exits 1 if one of our images has findings.
- **Redeploy at least monthly**, and soon after a red scan: merging changes nothing on
  the cluster until the images are rebuilt and the pods restarted.
- **Debian's next release** (14, "forky", expected around 2027): move within about a year.
  Change the `Dockerfile`'s two `FROM` lines together, so a binary is never built against
  a newer glibc than it runs with. Trixie has security support until about mid-2028, and
  LTS until about mid-2030.

## Run on Kubernetes (Rancher Desktop)

```bash
cp k8s/secrets.env.example k8s/secrets.env   # first time only; then set a password
# First time only: generate keys and split them between the three files (see Keys above),
# and the certificates (see TLS above)
cargo run -p settlement-app -- keygen
cargo run -p settlement-app -- certgen k8s/certs
cp k8s/broker-keys.env.example k8s/broker-keys.env          # paste the Broker section
cp k8s/web-keys.env.example k8s/web-keys.env                # paste the web apps' section
cp k8s/settlement-keys.env.example k8s/settlement-keys.env  # paste the Settlement section
cp k8s/correspondent-keys.env.example k8s/correspondent-keys.env  # paste the correspondent section
cargo run -p identity -- keygen                             # Identity's own keys:
cp k8s/identity-keys.env.example k8s/identity-keys.env      # paste all four
docker compose build                         # the cluster uses these locally built images
kubectl apply -k k8s/                        # create / update everything
kubectl -n payment-system get pods           # all thirteen should be Running
# First time only: the first admin (see Sign-ins and the audit log)
kubectl -n payment-system exec -it deploy/identity -c identity -- service add-admin <your-name>
```

> **The React frontend:** nginx needs its own certificate, `k8s/certs/frontend.crt` and
> `.key`, and `certgen` can't add one to an existing CA (its key is gone): generate a
> fresh `k8s/certs/` folder, trust the new `ca.crt` (see *Replacing the certificates*),
> then `docker compose build` and re-apply. https://bank.localhost/web-check should say
> the frontend is working.
>
> **Cards as bills (phase 8, step 4):** nothing to add: rebuild, re-apply and restart. The
> Broker's `migrate` step closes every external card still open or frozen, and cancels any
> instruction still waiting on the card rail (it could never be filed now), logging each.
> Re-add a card as a bill under its issuer.
>
> **One Instructions app (phase 8, step 2):** `instruction-app` replaces `payment-app` and
> `transfer-app`. It needs its own certificate, `certs/instruction-app.crt` and `.key`,
> which only `certgen` makes, and `certgen` makes a new CA each time (see TLS): run it,
> trust the new `ca.crt`, then re-apply. `kubectl apply` doesn't remove what's no longer
> listed, so delete the old apps once:
> `kubectl -n payment-system delete deploy,svc payment-app transfer-app`, and their
> certificates (named with a hash suffix):
> `kubectl -n payment-system get secret -o name | grep -E '/(payment|transfer)-app-tls-' | xargs kubectl -n payment-system delete`.
>
> **Owners (phase 8, step 1):** the cluster already has accounts and instructions, so add
> `EXISTING_DATA_OWNER=<user name>` to `k8s/secrets.env` before re-applying: the
> Broker's `migrate` step gives them all to that person (it refuses to run without it).
> It's read once; it can stay or go afterwards.
>
> **The Broker without users (phase 6):** nothing to add. `ADMIN_TOKEN` can come out of
> `k8s/broker-keys.env` (the Broker ignores it now), and `k8s/users-keys.env` can go. The
> Broker's migration retires its users table (see *Users from before Identity*).
>
> **Adding the correspondent bank (phase 5):** run `keygen` and put just its
> `CORRESPONDENT_TOKEN` in `k8s/correspondent-keys.env` (keep your other keys). The mock
> needs a certificate, and `certgen` can't add one to an existing CA (its key is gone),
> so generate a fresh `k8s/certs/` folder and trust the new `ca.crt` (see *Replacing the
> certificates*). Then `docker compose build` and re-apply: the Broker and the Settlement
> app pick up the mock at `https://correspondent-mock:3000`.
>
> **Moving to the Bank:** re-run `certgen k8s/certs` for the Bank's certificate (a new
> CA: trust it again), add `IDENTITY_PUBLIC_KEY` to `k8s/identity-keys.env` (the Broker
> needs it to start), and delete `k8s/users-keys.env` (the Users app is gone: users are
> managed at Identity). Identity's `migrate` step copies the existing users, so everyone
> keeps their password. Old addresses (money.localhost, payments.localhost, …) are sent
> to their path on bank.localhost.
>
> **Upgrading to the 14-day outbox:** the Settlement app now writes to `/outbox/files`.
> Move the existing files there once, after re-applying, or they're kept for good:
> `kubectl -n payment-system exec deploy/settlement-app -- sh -c 'mkdir -p /outbox/files && mv /outbox/ach /outbox/bacs /outbox/card /outbox/sepa /outbox/files/'`
> (then restart it, `kubectl -n payment-system rollout restart deploy/settlement-app`, to
> tidy them at once, or wait up to an hour).
>
>
> **Upgrading an older cluster:** the Broker and web apps need `APP_TOKEN`, and won't
> start without it. Run `keygen`, copy just that value
> into the three files above (keep your existing keys), run
> `certgen k8s/certs`, then rebuild and re-apply. The web apps move to `https://`.
>
> The migration that adds bank and card accounts
> **deletes all existing accounts and instructions** and starts again (they had no bank
> details). It runs when the new Broker starts.
>
> The Broker now has its own database login: add `BROKER_DB_PASSWORD` (from `keygen`) to
> `k8s/secrets.env`, or `.env` for Compose. Without it the Broker's `migrate` step fails
> and the Broker doesn't start.

### Database roles

The Broker doesn't use the database's admin (`POSTGRES_USER`, a superuser). Before each
start, a short-lived `broker migrate` step (a Kubernetes init container, the Compose
service `broker-migrate`) connects as the admin, applies the migrations, and sets up the
role `broker` with the password `BROKER_DB_PASSWORD`. Only that step gets the admin
password. The Broker then connects as `broker`, which can:

| May | May not |
|---|---|
| read, add and change rows in its tables, use their sequences | delete rows, or change, create or drop tables |
| read the migration history | change the migration history, the audit log or the ledger (only add to them) |
| connect to this database | create roles or databases, read server files, run programs (`COPY … PROGRAM`), see password hashes |

The Broker refuses to start if its login can administer the database, or if migrations
are missing. Running `migrate` again re-applies these rights and sets the password, so
changing `BROKER_DB_PASSWORD` and restarting rotates it.

Then open https://bank.localhost. `*.localhost` always points at your own machine, so
there's nothing to add to the hosts file. Only the Bank has an Ingress. The Broker and
database have none: they're reachable only inside the cluster,
and `k8s/network-policy.yaml` narrows that further:

| Pod | May be reached by | May connect to |
|---|---|---|
| Bank | Traefik, on 3000 | Identity and the components (3000), DNS |
| Identity | the Bank and the components, on 3000 | Postgres (5432), DNS |
| Funds Transfer, Disbursements, Bill Payment, Accounts, External accounts, Settlement | the Bank, and Money's `/health` checks, on 3000 | Identity, the Broker (8080), DNS |
| Money | the Bank, on 3000 | Identity, the Broker, the four components (3000), DNS |
| Broker | the five components, on 8080 | Postgres (5432), DNS |
| Postgres | the Broker and Identity, on 5432 | nothing |

Everything else is refused by a default-deny, both ways and for any pod added later. So
no pod can reach the internet, other services or the Kubernetes API. In particular the
Settlement app, which holds the private key, can talk only to the Broker. Another pod
in the cluster can't even try a token on the Broker.

> **On this laptop:** Norton intercepts `kubectl`'s connection to the cluster, so run
> `kubectl` inside Rancher's VM instead, from the project folder:
> `rdctl shell kubectl ...`, with paths under `/mnt/c/...`, e.g.
> `rdctl shell kubectl apply -k /mnt/c/Users/randy/RustroverProjects/payment-system/k8s`.

After changing code, rebuild and restart:

```bash
docker compose build                                       # or name one service: docker compose build broker
kubectl -n payment-system rollout restart deploy/broker    # restart whichever you rebuilt
kubectl -n payment-system logs -f deploy/broker            # follow logs
kubectl -n payment-system exec -it db-0 -- psql -U payments payments   # SQL shell
kubectl delete -k k8s/                                     # remove it all, INCLUDING the database volume
```

`kubectl apply -k` doesn't remove what's no longer in `k8s/`. After the instruction apps
were merged, a cluster from before still runs `disbursement-app` and `bill-payment-app`;
once the Bank routes to `instruction-app`, remove them by hand:

```bash
kubectl -n payment-system delete deploy,svc disbursement-app bill-payment-app
kubectl -n payment-system get secret -o name | grep -E 'disbursement-app-tls|bill-payment-app-tls' \
  | xargs kubectl -n payment-system delete
```

## Run with Docker Compose (no Kubernetes)

```bash
cp .env.example .env    # then set a password, and paste the keys from `keygen`
cargo run -p settlement-app -- certgen certs   # first time only (see TLS above)
docker compose up -d --build
docker compose exec identity service add-admin <your-name>   # first time only
```

The Bank is then at http://localhost:8000 (`BANK_PORT`), from this machine only
(127.0.0.1); nothing else has a published port. Compose gives
the Broker only the public key and the Settlement app only the private key, and keeps
Postgres on a network of its own that only the Broker joins (`data`, with no way out).
The mock correspondent bank is likewise alone with the Broker and the Settlement app on
`correspondent`. Set `CORRESPONDENT_TOKEN` in `.env` (from `keygen`): the mock won't start
without it, and the Broker and the Settlement app then leave payments abroad off.
`MOCK_RESULT_SECONDS` (default 30) sets how soon it answers.

> **Linux hosts:** `certgen` writes the keys owner-only (0600), but the Broker runs as
> user 10001 and Postgres as 999 in their containers. Give them their keys before
> `docker compose up`: `sudo chown 10001 certs/broker.key && sudo chown 999 certs/db.key`.
> (Windows and macOS bind mounts don't enforce this.)

## Run a service with `cargo run`

```bash
# Broker (needs a reachable Postgres, and SEAL_PUBLIC_KEY, FINGERPRINT_KEY,
# SETTLEMENT_TOKEN, APP_TOKEN, IDENTITY_PUBLIC_KEY; TLS_CERT / TLS_KEY for HTTPS)
# First, as the admin: apply the migrations and set up the broker role.
DATABASE_URL='postgres://payments:PASSWORD@localhost:5432/payments?sslmode=verify-full&sslrootcert=certs/ca.crt' \
  BROKER_DB_PASSWORD=... cargo run -p broker -- migrate
# Then run it as that role.
DATABASE_URL='postgres://broker:BROKER_DB_PASSWORD@localhost:5432/payments?sslmode=verify-full&sslrootcert=certs/ca.crt' \
  TLS_CERT=certs/broker.crt TLS_KEY=certs/broker.key cargo run -p broker
# Identity (needs IDENTITY_SIGNING_KEY, SESSION_CHECK_TOKEN; TLS_CERT / TLS_KEY for HTTPS).
# First, as the admin: create its database and role, and copy the Broker's users.
DATABASE_URL=postgres://payments:…@localhost:5432/payments IDENTITY_DB_PASSWORD=…   cargo run -p identity -- migrate
# Then as its own role, in its own database.
DATABASE_URL=postgres://identity:…@localhost:5432/identity PORT=3006 cargo run -p identity
# The first admin (same DATABASE_URL as Identity's): asks for a password.
cargo run -p identity -- add-admin <your-name>

# Settlement app (needs SEAL_PRIVATE_KEY, SETTLEMENT_TOKEN; writes to OUTBOX_DIR, kept
# OUTBOX_KEEP_DAYS days, 14 by default)
BROKER_URL=https://localhost:8080 BROKER_CA=certs/ca.crt OUTBOX_DIR=./outbox PORT=3004 \
  cargo run -p settlement-app

# A component (needs APP_TOKEN, IDENTITY_URL and SESSION_CHECK_TOKEN; Broker defaults to
# http://localhost:8080). Its pages are under its path: http://localhost:3001/money/transfers
BROKER_URL=https://localhost:8080 BROKER_CA=certs/ca.crt IDENTITY_URL=http://localhost:3006 PORT=3001 \
  cargo run -p instruction-app

# The Bank in front of them (services/bank/functions.compose.toml lists where each one is)
FUNCTIONS_FILE=my-functions.toml IDENTITY_URL=http://localhost:3006 PORT=8000 cargo run -p bank
```

## Tests

```bash
cargo test --workspace         # unit tests (CI runs these, plus fmt and clippy)
python tests/regression.py     # end-to-end regression: about 1,040 checks, a few minutes (CI runs it too)
python tests/regression.py --only billers,web   # some areas, with what they need first
cargo audit                    # known vulnerabilities in dependencies (cargo install cargo-audit)
```

CI runs `cargo audit` on every change and every Monday, and fails on a vulnerability.

The regression test needs Docker, cargo and Python 3.9+ (no packages). It builds the
workspace, then starts a **throwaway** stack: its own Postgres container, every service,
and freshly generated keys. It never touches Compose or the cluster, and removes everything
when it's done. It covers:

- opening every account kind in all three families (ACC-, EXT-, BIL-), and every
  validation rule and duplicate case;
- every rail (book, ACH, Bacs, SEPA, wire, check, bill payments), cards as bills, the biller
  directory, the rails' limits, which pairs
  of accounts are refused, and every instruction and account status change;
- the correspondent: Bacs, SEPA and wire files sent to the mock, results collected by
  Settlement (both failure triggers, with their reasons), the nostro balances matching
  what completed, and files it refuses (released, and taken out of the outbox);
- payments abroad: quotes from the mock correspondent (the markup, yen rounding, both
  directions, refusals), and quotes that are used, expired, someone else's or don't match;
- paying abroad on the pages: the quote shown before anything is paid, either currency,
  Confirm and pay, a fresh quote for one that was used or ran out, and the cost, rate and
  failure reason in the lists;
- the Settlement API (token, batch rules, concurrent claims) and each file format's
  structure and totals;
- skipped (frozen) accounts, a sealed number moved to another account, and a Settlement
  app with the wrong private key;
- migrating a database from before the account families (built from the older
  migrations), and the Settlement app re-sealing its numbers; and that the rules the
  one-off data migrations left (an open bill has a biller, no external card is open, a
  biller is private exactly while it has no bank details, every ledger entry balances)
  still hold;
- the web pages and the hub;
- that full numbers appear in none of the database, the HTTP responses or the logs; only in
  the transaction files.

**Running some areas.** `--only` takes area names (`owners`, `fx`, `settlement`, `book`,
`billers`, `correspondent`, `recovery`, `idempotency`, `migration`, `settlement-api`,
`ledger`, `fx-expiry`, `access`, `tls`, `database`, `audit`, `web`, `web-fx`, `bank`,
`identity`, `leak`; `--help` lists them). Every area runs after the accounts and
instructions they all use, and with the areas it needs first: most need `settlement`,
which files what the others pending leave behind. Each area passes on its own. It's for
working on one area: a PR runs everything. A new area goes in `STEPS`, naming what it
needs.

It prints each check and exits non-zero if any fail. `--keep` keeps the logs, keys and
outbox files for a look afterwards; `--no-build` skips the build. Postgres uses port 55433
(`REGRESSION_DB_PORT` to change it), and the services use 18181–18182 and 13100–13118.

## Where things go

| To… | Edit |
|---|---|
| Add a Broker endpoint | `services/broker/src/` (instructions: `instructions.rs`) |
| Change the database schema | add a new file in `services/broker/migrations/` (never edit an applied one) |
| Change instruction rules | `crates/common/src/instructions.rs` |
| Change account rules | `crates/common/src/accounts.rs` (Broker side: `services/broker/src/accounts.rs`) |
| Change routing number / sort code / IBAN / BIC checks | `crates/common/src/account_rules.rs` |
| Change masking | `crates/common/src/sensitive.rs` |
| Change how numbers are encrypted | `crates/sealing/src/lib.rs` |
| Change which accounts an instruction may use, or rail limits | `services/broker/src/account_checks.rs`, `Rail` in `crates/common/src/instructions.rs` |
| Change a transaction file format | `services/settlement-app/src/files/` (`nacha.rs`, `bacs.rs`, `sepa.rs`, `wire.rs`, `check.rs`; CSV escaping in `csv.rs`) |
| Change exchange rates, quotes or the markup | `crates/common/src/fx.rs` (arithmetic), `services/broker/src/fx.rs` (quotes) |
| Change how files reach the correspondent or results come back | `services/settlement-app/src/correspondent.rs`; the API in `crates/common/src/correspondent.rs` |
| Change the mock correspondent bank | `services/correspondent-mock/` (`files.rs` checks files, `rates.rs` the rates); deployed by `k8s/correspondent-mock.yaml` |
| Change how batches are claimed | `services/broker/src/settlement.rs` (types: `crates/common/src/settlement.rs`) |
| Change Account Management (the Bank's own accounts) | `services/account-app/src/` (`api.rs`, `pages.rs`), `frontend/src/pages/` |
| Change the External accounts page | `services/external-account-app/src/` (`api.rs`, `pages.rs`), `frontend/src/pages/` |
| Change the My bills or Billers pages | `services/instruction-app/src/` (`bill_api.rs`, `bills.rs`), `frontend/src/pages/` |
| Change a Bank home-page card | `k8s/bank/functions.toml` and `services/bank/functions.compose.toml` (cards show in the file's order) |
| Change the Bank's routing number or card BIN, or how it numbers accounts | `crates/common/src/bank_identity.rs` (settings `BANK_ROUTING_NUMBER`, `BANK_CARD_BIN`) |
| Change Money's overview | `services/money-app/src/hub.rs`, `frontend/src/pages/`; its numbers come from `services/broker/src/summary.rs` |
| Change a type the Broker returns | `crates/common/src/broker.rs` (shared by the Broker and the apps) |
| Call a new Broker endpoint from the apps | `crates/common/src/broker.rs` (`BrokerClient`) |
| Change the shared layout, connectivity pages, or styles | `frontend/src/` (`Layout.tsx`, `style.css`); the server-drawn sign-in and error pages: `crates/common/src/html.rs` |
| Change how amounts are typed or shown | `crates/common/src/money.rs` |
| Change the payment / transfer / disbursement / bill payment pages (all at once) | `crates/common/src/instruction_pages.rs` (rules and words), `instruction_api.rs`, `frontend/src/pages/` |
| Change one app's wording (labels, placeholders) or which families its pickers offer | the `PAGES` settings in its `src/main.rs` |
| Give an app pages of its own | a JSON API in the app (`src/api.rs`, passed to `webapp::run_api`; types with `ts-rs`), a page in `frontend/src/pages/` routed in `App.tsx`, and its path in `[web] pages` in both functions files |
| Add a function to the Bank, or move one | `k8s/bank/functions.toml` (and `services/bank/functions.compose.toml`); the component's `AppInfo.base` |
| Change the Bank's routing, proxying or home page | `services/bank/src/` (`functions.rs`, `proxy.rs`, `pages.rs`), `frontend/src/pages/` |
| Change how components check sessions | `crates/common/src/session.rs`, `require_session` in `crates/common/src/webapp.rs` |
| Change sign-in, sessions or the account / users pages | `services/identity/src/` (`sessions.rs`, `web.rs`, `api.rs`, `users.rs`), `frontend/src/pages/` |
| Change Identity's database | add a new file in `services/identity/migrations/` |
| Change the identity token | `crates/common/src/identity_token.rs` |
| Change Kubernetes settings | `k8s/` |
| Add an end-to-end check | `tests/regression.py` (one function per area; `check(name, condition)`) |

## Endpoints

**Broker** (internal, port 8080)

Token column: **app** = `APP_TOKEN`, **settlement** = `SETTLEMENT_TOKEN`, **none** = open.
Without the right one: 401 (none or unknown) or 403 (the other token).

| Method | Path | Token | What |
|---|---|---|---|
| GET | `/health` | none | Process is up (liveness and readiness probes) |
| GET | `/health/db` | none | 200 if the database answers, 503 if not |
| GET | `/status` | either | Broker identity plus a live database check (JSON; always 200; the database error is only its kind, the details are in the Broker's log) |
| POST | `/v1/{type}` | app | Create one of that type (`payments`, `transfers`, `disbursements` or `bill-payments`; body above, no `kind`; `fx_quote_id` abroad), or at `instructions` a payment or transfer, whichever it is (see *Payments or transfers*); 201 (a book transfer comes back `completed`) |
| POST | `/v1/fx/quotes` | app | Quote a payment abroad (see *Payments abroad*); 201, 503 if the correspondent can't be reached |
| GET | `/v1/{type}` | app, settlement | That type only (`instructions`: payments and transfers), newest first. Optional `?status=`, `?limit=` (1–200, default 50) |
| GET | `/v1/{type}/{id}` | app, settlement | Fetch one; 404 if it's another type |
| POST | `/v1/{type}/{id}/cancel` | app | Cancel a pending one; 404 if it's another type; 403 for a user who didn't submit it |
| GET | `/v1/transactions` | app, settlement | Every type, newest first. Optional `?kind=`, `?status=`, `?limit=` |
| GET | `/v1/transactions/{id}` | app, settlement | Fetch one, whatever its type |
| POST | `/v1/transactions/{id}/result` | settlement | `{"status": "completed"}` or `"failed"`, for a `submitted` one. ACH and check results need a named **admin** (the Broker checks, not only the Settlement app's own gate); Bacs, SEPA and wire results come only from the Settlement app's poller, naming no one (403 / 409 otherwise) |
| POST | `/v1/{family}` | app | Open an account (`bank-accounts`, `external-accounts` or `billing-accounts`; bodies above); 201, or 409 if it's already open |
| GET | `/v1/{family}` | app | That family, newest first. Optional `?status=`, `?limit=` (1–200, default 50) |
| GET | `/v1/{family}/{id}` | app | Fetch one (ids are per family) |
| PATCH | `/v1/{family}/{id}` | app | `{"status": "active" \| "frozen" \| "closed"}`; follows the lifecycle above; admins only |
| PUT | `/v1/{family}/{id}/owner` | app | `{"owner": "alice"}`: give it to someone else; admins only; 409 if they already have it open |
| GET | `/v1/accounts` | app | Every family, newest first. Optional `?family=bank,external`, `?status=`, `?limit=` |
| GET | `/v1/billers?q=` | app | Up to 20 active billers whose name contains `q` (2+ characters), shared or the asker's own; `?mine=true` the asker's private ones; admins: `?review=true` every private one, or leave out `q` for the whole directory (`?status=`) |
| GET | `/v1/billers/{id}` | app | One biller (a retired one, or someone else's private one: admins only); bank details, `added_by` and `duplicate_of` for admins only |
| POST | `/v1/billers` | app | `{"name", "category", "address": {"line1", "line2", "city", "state", "postal_code"}}`, plus `"bank"` (admins); 201, or 409 if it's listed |
| PATCH | `/v1/billers/{id}` | app | Any of `name`, `category`, `address`, `bank`, `status` (`active` / `retired`); admins only. `bank` on a private biller shares it (409 if a shared one has its name and ZIP code: merge instead) |
| POST | `/v1/billers/{id}/merge` | app | `{"into"}`: a private biller into a shared one, its bills moved, then retired; admins only |
| GET | `/summary` | app | Counts of instructions (by kind and status) and accounts (by family and status), completed volume per kind and currency, and files written; a user's count only what they may see; used by the hub |
| GET | `/settlement` | settlement | Pending per rail and the latest batches |
| POST | `/settlement/batches` | settlement | `{"rail": "ach"}`: claim pending instructions; returns them with sealed numbers |
| GET | `/settlement/batches/{id}` | settlement | One batch and its entries, by id: each instruction with its parties' masked labels, no sealed numbers; 404 if there's none |
| POST | `/settlement/batches/{id}/written` | settlement | `{"file_name", "file_sha256"}` |
| POST | `/settlement/batches/{id}/release` | settlement | `{"error"}`: its instructions go back to pending |
| GET | `/settlement/reseal` | settlement | Numbers still sealed under an old reference (accounts from before the families) |
| POST | `/settlement/reseal` | settlement | `{"items": [{"account_ref", "sealed_ref", "number_sealed"}]}`: swap in the new seals, all or none (409 if any changed meanwhile) |

**The Bank** (https://bank.localhost; port 3000 in the cluster)

| Method | Path | What |
|---|---|---|
| GET | a path in `[web] pages` | The frontend's page shell (after the session check); `/` is the home page |
| GET | `/api/shell`, `/api/home` | Who you are, and a card per function for your role, with its health and `summary.json` numbers |
| GET | `/static/style.css` | The stylesheet, for sign-in and the error pages (open) |
| any | everything else | Passed to the function with the longest matching `prefix`; 404 if none |
| GET | `/health` | Process is up (open) |

Settings: `FUNCTIONS_FILE` (the list), `PUBLIC_URL` (where old hosts are sent),
`BEHIND_PROXY`, `IDENTITY_URL`, `SESSION_CHECK_TOKEN`, `BROKER_CA` (for https components),
`TLS_CERT` / `TLS_KEY`.

**Identity** (https://bank.localhost/identity; port 3000 in the cluster)

| Method | Path | Who | What |
|---|---|---|---|
| GET / POST | `/identity/sign-in` | anyone | The form; `?return=<path>` says where to go after. Sets `__Host-session` |
| POST | `/identity/sign-out` | anyone | End this browser's session, clear the cookie |
| GET | `/identity/api/account` | signed in | Who you are, your sessions (the Your account page) |
| POST | `/identity/api/account/password` | signed in | `{current_password, new_password, confirm_password}`: other sessions end, this browser gets a fresh one |
| POST | `/identity/api/account/sessions/{id}/end` | signed in | End one of your other sessions |
| POST | `/identity/api/account/sign-out-everywhere` | signed in | End all of yours |
| GET / POST | `/identity/api/users` | admins | List; add someone (`{name, role, password, confirm_password}`) |
| POST | `/identity/api/users/{id}` | admins | `{to}`: `admin`, `user`, `disable` or `enable` |
| POST | `/identity/api/users/{id}/password` | admins | Set their password; their sessions end |
| POST | `/internal/sessions/validate` | `SESSION_CHECK_TOKEN` | `{"session"}` → 200 `{user, role, expires_at, token}` or 401 (not routed by the Bank) |
| GET | `/health`, `/health/db` | none | Process / database |

The components draw no pages: the frontend does (see [The React frontend](#the-react-frontend)).
Each answers a JSON API under its own path on the Bank, at `{base}/api` (so Funds
Transfer's list is `/money/transfers/api/transfers`). Every API path needs a session: without
one it's a 401 `{"error": "sign_in"}`, not a redirect. A write must be JSON (415 otherwise)
from the Bank's own pages (403 otherwise), and no answer is kept by the browser. A refusal
is a 400 whose `message` says why, in the words the page shows.

**Every component** (port 3000 in the container)

| Method | Path | What |
|---|---|---|
| GET | `/api/app` | Its header: name, links, theme |
| GET | `/api/connectivity` | Component → Broker → database, every hop (its Connectivity page) |
| GET | `/status` | The same check as JSON (session) |
| GET | `/health` | Process is up (open; at the root, not under the path) |

**Funds Transfer** (`/money/transfers`), **Disbursements** (`/money/disbursements`) and
**Bill Payment** (`/money/bill-payments`)

The same API; `{kind}` is `transfers`, `disbursements` or `bill-payments`. The pickers
offer active deposit accounts: ACC- deposits and EXT- bank accounts for the first two;
ACC- deposits to pay from, and bills and the Bank's credit cards to pay, for bill
payments. Funds Transfer lists payments and transfers together, with each one's kind.
The Bank sends a GET for the old `/money/payments` or `/money/instructions` (and
anything under them) to `/money/transfers` (308).

| Method | Path | What |
|---|---|---|
| GET | `/api/{kind}?status=` | The list, the pickers and the page's words |
| POST | `/api/{kind}` | Create one (`{amount, currency, debtor_account, creditor_account, reference, idempotency_key}`): created, or a quote to confirm for a payee abroad |
| POST | `/api/{kind}/confirm` | Pay abroad at a quote (its fields) |
| POST | `/api/{kind}/{id}/cancel` | Cancel a pending one (bank results are recorded in the Settlement app) |

Bill Payment's My bills and Billers:

| Method | Path | What |
|---|---|---|
| GET | `/api/bills?status=` | My bills (admins: everyone's, grouped by owner) |
| POST | `/api/bills` | Add one (`{biller_id, nickname, customer_number, owner}`) |
| POST | `/api/bills/{id}/status` | Freeze / unfreeze / close a bill (admins) |
| POST | `/api/bills/{id}/owner` | Give a bill to someone else (admins) |
| GET | `/api/billers?q=` | Search the directory, to add a bill |
| GET | `/api/billers/{id}` | One biller |
| GET | `/api/directory?q=&status=` | The Billers page: your billers waiting for review; admins all of it (`status=review` for the review list), bank details masked |
| POST | `/api/billers` | Add a biller (private; with bank details, admins: shared) |
| POST | `/api/billers/{id}` | Correct a biller, add bank details, retire it (admins) |
| POST | `/api/billers/{id}/clear` | Clear a private biller for electronic payment with its bank details (admins) |
| POST | `/api/billers/{id}/merge` | Merge a private biller into shared biller `into` (admins) |

**Money** (`/money`)

| Method | Path | What |
|---|---|---|
| GET | `/api/overview` | The overview: a card per component, with its health and numbers |
| GET | `/api/activity?actor=` | Recent changes, with who made them |
| GET | `/summary.json` | The Bank's home-page numbers |

Settings: `INSTRUCTIONS_URL` / `DISBURSEMENTS_URL` / `BILL_PAYMENTS_URL` /
`ACCOUNTS_URL` / `EXTERNAL_ACCOUNTS_URL` / `SETTLEMENT_URL` (links; paths on the Bank by
default) and `INSTRUCTIONS_INTERNAL_URL` etc. (where it checks `/health`); defaults suit
Kubernetes.

**Account Management** (`/accounts`)

| Method | Path | What |
|---|---|---|
| GET | `/api/accounts?status=` | The Bank's own accounts (admins: everyone's, grouped by owner) |
| POST | `/api/accounts` | Open a deposit or issue a credit card (`{kind, name, account_type, credit_limit, owner}`) |
| GET | `/api/accounts/{id}` | One account's statement: its lines, each with the balance after |
| POST | `/api/accounts/{id}/status` | Freeze / unfreeze / close (admins) |
| POST | `/api/accounts/{id}/owner` | Give it to someone else (admins) |
| POST | `/api/accounts/{id}/deposit`, `/charge` | `{amount, text}`: a cash deposit or a card charge (admins) |
| GET | `/summary.json` | The Bank's home-page numbers (active and frozen accounts) |

**External accounts** (`/money/accounts`)

| Method | Path | What |
|---|---|---|
| GET | `/api/accounts?status=` | Outside accounts, masked (admins: everyone's, grouped by owner) |
| POST | `/api/accounts` | Open one (`us_bank`, `uk_bank`, `eu_bank` or `other_bank`; cards are bills, in Bill Payment) |
| POST | `/api/accounts/{id}/status` | Freeze / unfreeze / close (admins) |
| POST | `/api/accounts/{id}/owner` | Give it to someone else (admins) |
| any | `/bills…`, `/billers…` | Moved to Bill Payment: 308 to the same path there |

**Settlement** (`/money/settlement`; admins only, 403 otherwise)

| Method | Path | What |
|---|---|---|
| GET | `/api/overview` | Pending per rail, instructions awaiting the bank, the latest batches, and the nostro check |
| POST | `/api/files` | `{rail}`: write that rail's file |
| POST | `/api/results/{id}` | `{status}`: `completed` or `failed`, the bank's answer for a check or ACH entry |
| GET | `/api/batches/{id}` | One batch: rail, status, file name and SHA-256, totals, and every entry (parties masked, from the Bank's records, never the file) |
