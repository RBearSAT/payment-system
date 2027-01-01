# Payment System

A mock US bank with one front door, https://bank.localhost. The **Bank** routes each path
to the component that owns it, a **React frontend** draws the pages, **Identity** signs
people in, and the components call the **Payment Broker**, the only service that talks to
the payments database. The **Settlement app** writes the transaction files the banks get,
and a mock **correspondent bank** pays everything abroad.

```
                       ┌─────────────────────────────────────────────────┐
  browser ─▶ Traefik ─▶│ Bank (bank.localhost): routing, home page       │
             │         │  /identity           → Identity                 │
             │         │  /accounts           → Account Management       │
             │         │  /money              → Money (the overview)     │
             │         │  /money/transfers, /money/bill-payments,        │
             │         │  /money/disbursements → instruction-app         │
             │         │  /accounts/external  → External accounts        │
             │         │  /money/settlement   → Settlement               │
             │         │  a page              → the frontend's shell     │
             │         └──────┬────────────────────────┬─────────────────┘
             │                │ session checks         │ JSON (that app's token + identity token)
             │         ┌──────▼─────┐           ┌──────▼─────────┐     ┌──────────┐
             │         │ Identity   │──────────▶│ Postgres       │◀────│ Broker   │
             │         └────────────┘           └────────────────┘     └────┬─────┘
             │                                                              │ quotes
             └─ /assets ─▶ frontend (nginx)      Settlement app ──▶ files ──▶ correspondent-mock
                                                   └─▶ outbox: NACHA / check files
```

| Service | Folder | Role |
|---|---|---|
| `bank` | `services/bank/` | **The Bank**: the one public address. Routes each path to its function (`k8s/bank/functions.toml`) and serves the home page's data. |
| `frontend` | `frontend/` | **The React frontend** (Vite, TypeScript), served by nginx. It draws every user-facing page. |
| `identity` | `services/identity/` | Sign-in, sessions and users, in its own database. |
| `broker` | `services/broker/` | JSON API, and the only service that talks to the payments database: payment instructions, the three account families, the ledger, quotes, settlement batches. |
| `instruction-app` | `services/instruction-app/` | Everything that makes payment instructions, as three apps in one service, each with its own page and home-page card: **Funds Transfer** (`/money/transfers`), **Disbursements** (`/money/disbursements`) and **Bill Payment** (`/money/bill-payments`, with My bills and the biller directory). |
| `account-app` | `services/account-app/` | **Account Management**: the Bank's own accounts (ACC-): admins open deposits, issue credit cards, freeze and close them; users see theirs. |
| `external-account-app` | `services/external-account-app/` | **External accounts** (`/accounts/external`, under Account Management): accounts at other banks (EXT-), in the US and abroad. |
| `money-app` | `services/money-app/` | **Money**: the overview of its components, with live status and headline numbers, the Activity page and the Ledger (the Bank's books). |
| `settlement-app` | `services/settlement-app/` | Writes the transaction files sent to the banks. The only holder of the private key. |
| `correspondent-mock` | `services/correspondent-mock/` | A stand-in correspondent bank, labelled MOCK: rates, files abroad, results, nostro balances. |
| `common` | `crates/common/` | Shared code: server setup, the Broker client and its API types, account and instruction rules, the JSON API helpers. |
| `sealing` | `crates/sealing/` | Seals (encrypts) account numbers to a public key, fingerprints and bindings. |

All of it is Rust (axum, sqlx) in one Cargo workspace, except the React frontend.

**Contents:** [Using it](#using-it) · [The React frontend](#the-react-frontend) ·
[Payment instructions](#payment-instructions) · [Payments abroad](#payments-abroad) ·
[Accounts](#accounts) · [Balances](#balances-the-ledger) ·
[Settlement](#settlement-transaction-files) · [Security](#security) ·
[Running it](#running-it) · [Tests](#tests) · [Where things go](#where-things-go) ·
[Endpoints](#endpoints)

## Using it

**Start at the Bank** (https://bank.localhost) and **sign in** once, at Identity, with
your own name and password: every component then knows who you are. The home page has a
card for each function you may use (Identity, Account Management, Funds Transfer, Bill
Payment, and Money for admins), each with an up/down indicator and some with headline numbers. If the
Broker is down the pages still load, just without numbers.

- **Account Management** (`/accounts`) lists the Bank's own accounts: deposits, and the
  credit cards it issues. Only admins open them; a user sees their own. A deposit opens on
  a product, with its opening deposit; **Products** (`/accounts/products`) is the catalog:
  everyone sees what's offered, admins add products, new terms and retire them.
  **Days** (`/accounts/days`, admins only: the menu shows it to them alone) lists the
  days the Bank has closed, with each day's interest and what each month end paid and
  charged, and closes any days it missed. A deposit's statement shows the interest it has
  earned and not yet been paid.
  Each deposit and card also has **monthly statements**
  (`/accounts/accounts/:id/statements/:month`), on Mock National Bank's letterhead, to
  read, print or download as a PDF.
- **External accounts** (`/accounts/external`, under Account Management) adds accounts at
  other banks, in the US and abroad: the only accounts a user adds. They're for moving
  money in and out in Funds Transfer, never for paying bills.
- **Funds Transfer** (`/money/transfers`) moves money between deposit accounts. You don't
  say which kind: between two of your own accounts it's a transfer, to anyone else a
  payment.
- **Disbursements** (`/money/disbursements`, admins) pays money out: refunds, payroll,
  loan payouts.
- **Bill Payment** (`/money/bill-payments`) pays bills and the Bank's own credit cards
  from a deposit, with **My bills** and the **biller directory**.
- **Money** (`/money`, admins) is the overview: a card for each of its components with
  instruction counts, completed volume per currency, account counts by status and files
  written, plus the Broker and database status. Its **Activity** page lists every change
  and who made it. Its **Ledger** page (`/money/ledger`) is the Bank's own books: a trial
  balance, now or at the end of any past day, with each GL account's lines and the
  customer accounts behind the rolled-up rows.
- **Settlement** (`/money/settlement`, admins only) writes each rail's transaction file
  and records the bank's answer for each instruction.
- **Identity**: **Your account** (`/identity/account`: your sessions, your password) and
  **Users** (`/identity/users`, admins only).

Every account belongs to a person, and you see only your own; admins see everyone's (see
[Owners](#owners)). Every payment has a **payment date** (see [Payment
dates](#payment-dates)). Between two of the Bank's own accounts money moves on that day (a
book transfer); everything else goes out in a file, sent just before it. Every component also has a
**Connectivity** page: the full path (component → Broker → database), checked live, hop
by hop. Admins also see pod names, versions, timings and errors there (and as JSON at
`/status`, which is for them only); anyone else sees just which hops are up.

**Opening balances are demo money**: see [Balances](#balances-the-ledger).

## The React frontend

Every page is drawn by a React app (`frontend/`: Vite, TypeScript, React Router, TanStack
Query), served by its own nginx. The Bank stays the one router:

```
browser ──▶ Traefik ──┬─ /assets/…  ───────────▶ frontend (nginx): the built JS and CSS
                      └─ everything else ─▶ Bank ─┬─ a page the frontend draws → its shell
                                                  │    (index.html from nginx), after the
                                                  │    session check
                                                  └─ everything else → its component
```

- **Pages.** The function list's `[web]` section (`k8s/bank/functions.toml`, and
  `services/bank/functions.compose.toml` for Compose) names nginx and the pages the
  frontend draws, as exact paths (a `:name` segment stands for any one segment). A GET
  for one is answered with the shell once the session is checked, so signing in works as
  everywhere else. The components have no pages of their own, so every page path must be
  listed there; `frontend/src/App.tsx` routes them, and the Bank's tests check each one is
  there.
- **Assets.** `/assets/…` is hashed by Vite, so browsers keep it for good. In Kubernetes
  Traefik sends it straight to nginx; in Compose (no Traefik) the Bank passes it on.
- **nginx** sends the same security headers as the Rust services, CSP included, serves
  nothing but the built files, and connects to nothing.
- **Server-drawn.** Only sign-in and the error pages are drawn on the server: a few lines
  of escaped HTML in `crates/common/src/html.rs`, with the same stylesheet
  (`frontend/src/style.css`, which the Bank compiles in and serves at
  `/static/style.css`).
- **The JSON API** (`crates/common/src/webapi.rs`). Every component answers JSON under
  `{base}/api/…`, on the same session as its pages. Signed out it's `401` (the frontend
  sends the browser to sign in), never a redirect. Every error is
  `{"error", "title", "message"}`, with the error pages' own words. Nothing is cached
  (`no-store`). A write must be `Content-Type: application/json` and come from the Bank's
  own pages; one that works answers `{"message", "id"}`. Every app has `GET
  {base}/api/app` (its header: name, theme, links, who's signed in), and the Bank has
  `GET /api/shell` and `GET /api/home`.
- **One set of rules.** A page and its API call the same steps (e.g.
  `instruction_pages`' load, create, confirm and cancel), so a refusal reads the same in
  both. Account, card and customer numbers are never sent back: lists carry masked
  numbers only. Notes on a form are plain text, with `[label](/path)` links at most.
- **Types.** The API's Rust types derive `ts_rs::TS`, and `cargo test` writes them as
  TypeScript to `frontend/src/api/generated/` (`.cargo/config.toml`). Commit them: CI
  fails if they're out of date.

| Function | Pages |
|---|---|
| Bank | the home page (`/`), `/web-check` (shows it's wired up) |
| Account Management | the accounts list (`/accounts`), statements (`/accounts/accounts/{id}`), deposit products (`/accounts/products`), closed days (`/accounts/days`, admins), External accounts (`/accounts/external`) |
| Money (admins) | the overview (`/money`), Activity (`/money/activity`) |
| Funds Transfer, Disbursements, Bill Payment | the instructions page (`/money/transfers`, `/money/disbursements`, `/money/bill-payments`), with the quote for a payee abroad |
| Bill Payment | My bills (`/money/bill-payments/bills`), the biller directory (`/money/bill-payments/billers`) |
| Settlement (admins) | the overview (`/money/settlement`), a batch (`/money/settlement/batches/{id}`) |
| Identity | Your account (`/identity/account`), Users (`/identity/users`, admins) |
| Every component | its Connectivity page |

```bash
cd frontend
npm ci
npm test              # unit tests (Vitest)
npm run build         # type-check, then dist/
```

## Payment instructions

Every instruction moves money from a **debtor** account (money comes from) to a
**creditor** account (money goes to). `kind` says what it is:

| Kind | Example |
|---|---|
| `payment` | A customer paying a merchant |
| `transfer` | Moving money between two accounts of one person |
| `disbursement` | Paying money out: refunds, payroll, loan payouts |
| `bill_payment` | One of the Bank's own accounts paying a bill (`BIL-`) or one of its credit cards |

- **Payments or transfers:** `POST /v1/instructions` takes either and decides which: a
  **transfer** when both accounts belong to one person (for a payee at this Bank, the
  deposit it's paid into counts), a **payment** otherwise. `/v1/payments` and
  `/v1/transfers` take the kind from the path.
- **Amounts** are whole numbers of the currency's minor unit (`amount_minor: 12550` with
  `currency: "USD"` is $125.50), so there's no floating-point rounding.
- **Status:**

  ```
  pending ──(Settlement writes its file)──▶ submitted ──(bank's answer)──▶ completed / failed
     ├──▶ failed      (as it's sent: not enough money, or its accounts no longer usable)
     └──▶ cancelled   (only before its file is written)

  book transfer (ACC- to ACC-): pending until its date, then completed (or failed)
  ```

  Only the Settlement app makes an instruction `submitted`, and only it may record the
  bank's answer, once the file is in the outbox. Final instructions can't change (409).
- **Rail:** decided by the two accounts when the instruction is created. Every
  instruction has one of the Bank's own accounts (`ACC-`) on at least one side: the Bank
  never moves money between two outside accounts.

  | Debtor → creditor | Rail | |
  |---|---|---|
  | ACC → ACC | **Book** | posted on its date; no file |
  | ACC → EXT at this Bank | **Book** | into the deposit with the payee's number, on its date (see below) |
  | ACC ↔ EXT US bank | **ACH** | either way: a push to the outside account, or a pull from it |
  | ACC → ACC credit card | **Book** | the Bank's own card, paid from a deposit on its date; bill payments only |
  | ACC → BIL, biller with bank details | **ACH** | into the biller's own US bank account, with the customer number; bill payments only |
  | ACC → BIL, biller with an address only | **Check** | a check mailed to the biller, the customer number as its memo; bill payments only |
  | ACC → EXT UK | **Bacs** | in GBP, at a quoted rate, through the correspondent bank |
  | ACC → EXT EU | **SEPA** | in EUR, at a quoted rate, through the correspondent bank |
  | ACC → EXT other foreign | **Wire** | in the payee's currency, at a quoted rate, through the correspondent bank |
  | EXT foreign → anything | — | refused: foreign accounts only receive |
  | EXT ↔ EXT, or a biller paying | — | refused |
  | a card paying | — | refused: cards are only ever paid |

  **Paying someone at this Bank** works like paying anyone: add them in External accounts
  as a US bank account with this Bank's routing number and their account number. Paying
  that payee books the money straight into the open deposit with that number (the
  Broker matches it by fingerprint: it never unseals the payee's number). With no open
  deposit by that number it's refused, and the refusal names nothing. The payee stays the
  creditor on record, so the payer never learns the deposit's `ACC-` reference; the
  deposit's owner sees the payment, with `paid_into` naming their account. A payee at this
  Bank is never the paying side: that would let anyone who knew a deposit's number take
  money from it.

  Book, ACH and checks are in USD. Each rail has a maximum amount (ACH $99,999,999.99,
  checks $999,999.99, Bacs £20m, SEPA €999,999,999.99, and a wire may cost at most
  `WIRE_LIMIT_USD`, $10m by default).
- **No delete.** Financial records are cancelled, never removed. Before it's sent, a
  pending one's amount or date can change (see [Payment dates](#payment-dates)); nothing
  else about it can.
- **Never made twice.** Creating an instruction needs an `Idempotency-Key` header: a new
  random key (a UUID fits; 16-64 letters, digits, `-` or `_`) for each instruction you
  mean to make, and the same key again for a retry. The same key and request again
  answers `200` with the instruction already made (`Idempotent-Replayed: true`); the same
  key with a different request is refused (409). Keys are per person and kept with the
  instruction (a unique index, so two at once can't both get in). The web forms carry a
  key of their own, so a double click or a resubmitted form makes one instruction.
- **Accounts are checked.** Both accounts must exist and be `active` (a bill's biller
  must not be retired), and each must hold the instruction's currency (abroad, the ACC-
  side pays in its own dollars, converted at the quote's rate). A card's expiry doesn't
  matter: what's owed on an expired card can still be paid. A bill payment must go to a
  bill or one of the Bank's credit cards, and only a bill payment may. This is checked
  when the instruction is created (400 otherwise) and again when its file is written: an
  instruction whose account was frozen or closed in between is left out and stays
  pending. The check runs in the same transaction as the change, with the accounts
  locked, and foreign keys back it up. Rules: `services/broker/src/account_checks.rs`.
- Rules live in `crates/common/src/instructions.rs` (shared with the web apps); the
  database has matching CHECK constraints as a backstop.

```bash
# The Broker speaks HTTPS with a certificate from our own CA (see TLS), and every call
# needs that app's token: INSTRUCTION_TOKEN for a payment, ACCOUNT_TOKEN for a Bank
# account, EXTERNAL_ACCOUNT_TOKEN for an outside account, MONEY_TOKEN for the ledger
# and the audit log, SETTLEMENT_TOKEN for the Settlement app. Every account and
# instruction call also needs the person's identity token, which only Identity signs
# (a component gets one with each session check; it lasts a minute).
B=https://localhost:8080; CA="--cacert certs/ca.crt"; APP="authorization: Bearer $INSTRUCTION_TOKEN"
WHO="x-identity-token: $IDENTITY_TOKEN"
# Create (the path is the kind: /v1/payments, /v1/transfers, /v1/disbursements,
# /v1/bill-payments; a body that names one is refused)
curl $CA -X POST $B/v1/payments -H "$APP" -H "$WHO" -H 'content-type: application/json' \
  -H "idempotency-key: $(uuidgen)" -d '{
  "amount_minor": 12550, "currency": "USD",
  "debtor_account": "ACC-00001001", "creditor_account": "EXT-00001002", "reference": "Invoice 42"
}'
# List one kind (newest first; filters optional), or every kind at /v1/transactions
curl $CA -H "$APP" -H "$WHO" "$B/v1/payments?status=pending&limit=20"
curl $CA -H "$APP" -H "$WHO" "$B/v1/transactions?kind=transfer"
# Cancel a pending one at its own kind's path (a payment's ID under /v1/transfers is 404)
curl $CA -X POST $B/v1/payments/1/cancel -H "$APP" -H "$WHO"
# Change its amount or date, before its window opens
curl $CA -X POST $B/v1/payments/1/change -H "$APP" -H "$WHO" -H 'content-type: application/json' \
  -d '{"amount_minor": 1250, "payment_date": "2026-12-09"}'
```

Errors are always JSON: `{"error": "..."}` with 400 (invalid input), 401 (no token, or an
unknown one), 403 (a known token whose holder may not do that), 404, 409 (not allowed in
its current state) or 503 (database or correspondent bank unavailable).

### Payment dates

Every payment, transfer, disbursement and bill payment has a **payment date**: the day it
should arrive (`payment_date`, a weekday). The Bank's days are US Eastern days, and only
weekdays count: there's no holiday list (`common::dates`).

| Paid by | Earliest date (and the default) | Sent (its window opens) |
|---|---|---|
| anything electronic: book, ACH, Bacs, SEPA, wire | the next weekday | the weekday before its date (book: on the date) |
| check | 5 weekdays from today | 5 weekdays before its date (mailed) |

A date on a weekend, too early, or more than a year away is refused (400, saying the
earliest). **On the pages** the form has a **Payment date**: type it (2026-12-07 or
12/07/2026) or pick it from a calendar that offers only the weekdays allowed
(`frontend/src/DateField.tsx`). It starts at the earliest, and moves to 5 weekdays out
when the payee is a biller paid by check. The lists show each one's pay date, and a
quote abroad says it's an estimate (its rate is fixed when it's sent).

Each instruction shows its `payment_date` and `sends_on` (when its window opens). Until
then nothing is held and nothing is checked, and it can still be **cancelled** or
**changed**:

- **Cancel** (`POST /v1/{type}/{id}/cancel`): marked cancelled, never deleted.
- **Change** (`POST /v1/{type}/{id}/change`, `{"amount_minor"}`, `{"payment_date"}` or
  both): only the amount and the date can change, in place, under the same number. A new
  date follows the same rules as a new payment, and its window moves with it. Abroad the
  amount is what arrives, so its dollar estimate moves too, at the rate it was made with.
  The Broker makes its binding again, and the audit log has the old and new values: the
  Broker's own `instruction.change` ("amount 10.00 → 12.50 USD"), and the database's
  `database.change`, with the values for these two columns. To pay someone else, cancel
  it and make a new one.
- Either one is for whoever submitted it, or an admin. A user changes it only while both
  its accounts are still theirs (403 otherwise; they can still cancel it). On the pages a
  pending one not yet in its window has **Change** (a new amount, and a date from the
  same calendar) and **Cancel**.
- An admin can't give an account to someone else while anyone but the new owner has a
  payment pending from or into it (409, naming them): cancel those first. Otherwise its
  submitter could still raise the amount, and on its date it would spend the new
  owner's money.

Once its window opens both are refused (409: "already being sent"), and it's being sent:

- **In a file:** the Settlement app's claim takes only instructions whose window has
  opened, fixes each payment abroad's rate (see below), then checks each one's money:
  one without enough fails, with why.
- **Book transfers** are posted on their date by the Broker itself, every
  `BOOK_POST_SECONDS` (60): their accounts checked again, the money (and a card owing at
  least as much), then completed, or failed with why. Logged as the Broker's own
  (`broker`).

### Payments abroad

Bacs, SEPA and wires all go through the **correspondent bank**, which pays them from the
Bank's own accounts there (its *nostro* accounts, one per currency). The ACC- account
pays in US dollars; the payee gets their own currency.

1. **Quote** (`POST /v1/fx/quotes`, for the person signed in): give what you send
   (`send_amount_minor`, USD) *or* what should arrive (`receive_amount_minor`). The Broker
   takes the correspondent's mid-market rate, less `FX_MARGIN_BPS` (100 = 1%), and works
   out the other amount, rounded half-to-even to the currency's minor unit (yen have
   none). The quote holds for **two minutes**.
2. **Pay** with its `fx_quote_id`, for exactly its target amount and currency, between
   the same accounts. It's refused if it has expired or been used (409), or was given to
   someone else (403): get a new one. The quote is an **estimate**: the instruction keeps
   it until the payment is sent.
3. **Sent**: when its window opens (see [Payment dates](#payment-dates)), the Settlement
   app's claim first asks the correspondent for the rate then, less the margin, and keeps
   it as a quote of its own (used at once): the dollar amount changes to match, the fee
   doesn't. The instruction keeps both amounts, the rate, the mid rate, the markup and
   that quote (`rate_fixed: true`), its binding is made again, and the audit log has the
   new rate beside the estimate (`instruction.rate`). If the correspondent doesn't answer,
   the payment waits for the next file.

**The fee.** Each payment abroad also costs a **flat fee** in dollars, on top of what's
sent: **wire $25.00, Bacs $5.00, SEPA $5.00** (`common::fx::abroad_fee_minor`). The quote
fixes it (`fee_minor`) and the instruction keeps it (`fx.fee_minor`). When it's sent the
deposit must have what's sent plus the fee, and holds both until the bank answers. When the
payment completes the deposit pays both, and the fee goes to `GL:fee-income`. A cancelled
or failed payment costs nothing.

**On the pages**, every payee abroad is marked in the To list with its fee. Choosing one
shows the quote first: what you send, the fee, the total that leaves the account, what
arrives, the rate (and the mid-market rate it came from), the rail and when it runs out.
Give the amount in either currency. Nothing is paid until **Confirm and pay**; a quote
that ran out or was used is replaced by a fresh one, shown to confirm again, never taken
silently. The lists show what each payment abroad cost, at what rate, and why a failed one
failed.

**What the currency cost.** The customer pays the quote, but the Bank buys the currency
when the correspondent pays, at the rate it deals then. Each completed payment abroad
comes back with that rate and its dollar cost (`settled`), and is booked at it (see
[Balances](#balances-the-ledger)): the gap is the Bank's exchange gain or loss. Since the
rate is fixed only as a payment is sent, a payment dated weeks ahead never waits on an
old rate.

Rates are fixed-point (`NUMERIC(18,8)`, `rust_decimal`), never floats. Currencies: GBP
(Bacs), EUR (SEPA), and CAD, MXN, CHF, JPY, AUD by wire (`FX_CURRENCIES`).

```bash
curl $CA -X POST $B/v1/fx/quotes -H "$APP" -H "$WHO" -H 'content-type: application/json' \
  -d '{"debtor_account": "ACC-00001001", "creditor_account": "EXT-00001003", "send_amount_minor": 10000}'
# {"id": "Q-3f…", "rail": "bacs", "source_amount_minor": 10000, "source_currency": "USD",
#  "target_amount_minor": 7821, "target_currency": "GBP", "rate": "0.7821", "mid_rate": "0.79", …}
curl $CA -X POST $B/v1/payments -H "$APP" -H "$WHO" -H 'content-type: application/json' \
  -H "idempotency-key: $(uuidgen)" -d '{"amount_minor": 7821, "currency": "GBP", "debtor_account": "ACC-00001001",
       "creditor_account": "EXT-00001003", "fx_quote_id": "Q-3f…"}'
```

### The mock correspondent bank

`correspondent-mock` (`services/correspondent-mock`) is internal only and labelled MOCK.
Its rates drift up to ±0.2% a minute (`MOCK_FX_FIXED=true` holds them still). It checks
each file's totals and refuses malformed ones. Results come `MOCK_RESULT_SECONDS` (30)
after upload; an amount ending in .13 fails ("account closed"), and so does a payee named
"REJECT ME". Its page shows the nostro balances. The Broker finds it at
`CORRESPONDENT_URL` with `CORRESPONDENT_TOKEN`; without the token, or with a blank one,
payments abroad are off.

It serves HTTPS with its own certificate, with no Ingress and no published port. Only the
Broker (rates) and the Settlement app (files and results) can reach it: in Kubernetes the
network policy admits just those two and lets the mock connect to nothing; in Compose it
sits alone with them on the internal `correspondent` network.

What it has taken is kept in `MOCK_STATE_DIR` (`/state`, its own volume:
`correspondent-mock-state` in Kubernetes, `mockstate` in Compose) as one `state.json`,
rewritten whole after each change: each file's name, SHA-256 and payments (instruction,
amount, currency and beneficiary name; no account numbers), their results, and the nostro
accounts. So a restart picks up where it left off. The rates start afresh. To start the
mock clean, delete the volume (or `state.json`). Without `MOCK_STATE_DIR` it keeps
everything in memory, and a restart forgets every file.

## Accounts

Every account has an **account reference** the Broker assigns. Every app, URL, log line
and instruction uses it; the account's own number is never used to refer to it. The
prefix says which **family** it belongs to, and one sequence numbers all three, so a
number is never used twice (`ACC-00001001`, then `EXT-00001002`). References can have gaps
(a refused open still uses one up).

| Family | Prefix | What | Opened in |
|---|---|---|---|
| Bank | `ACC-` | This Bank's own accounts: deposits, and the credit cards it issues. Always USD | Account Management (`/accounts`) |
| External | `EXT-` | Accounts at other banks | External accounts (`/accounts/external`) |
| Billing | `BIL-` | Bills: one person's account with a biller from the directory, paid by ACH or check as the biller is | Bill Payment → My bills |

| Kind | Family | Sealed, shown masked | Plain, shown in full | Checks | Currency |
|---|---|---|---|---|---|
| `deposit` | ACC | account number (10 random digits, issued by the Broker) | the Bank's routing number, checking/savings | | USD |
| `credit_card` | ACC | card number (the Bank's BIN, 7 random digits and a check digit; issued) | limit, expiry (4 years on) | limit up to $10m | USD |
| `us_bank` | EXT | account number (4–17 digits) | routing number, checking/savings | ABA checksum; at the Bank's own routing number, someone at this Bank (paid by book) | USD |
| `foreign_bank` | EXT | UK account number (8 digits), IBAN, or other account number | scheme (`bacs`, `sepa` or `wire`), sort code or BIC, country | format; IBAN length per SEPA country, mod-97 | GBP (Bacs), EUR (SEPA), or CAD / MXN / CHF / JPY / AUD (wire) |
| `biller` | BIL | the customer's number with the biller (1–22 letters and digits; other characters are dropped) | the biller (from the directory), a nickname | the biller must be active | USD |

**Cards are bills.** A card is only ever paid, never paid from. The Bank's own cards are
paid from Bill Payment, by book. A card issued elsewhere is added as a bill, with its
issuer as the biller (kind `card_issuer`) and the card number as the account number with
it; `{"kind": "card"}` for an external account is refused (400), its number dropped unread.
CVVs are never taken.

The Bank's identity is `BANK_ROUTING_NUMBER` (default `091000019`) and `BANK_CARD_BIN`
(default `92026110`): its deposits are numbered under the one, its cards under the
other, and its ACH files are sent from that routing number. Issued numbers are random,
not counted up, so one says nothing about another or how many there are; a unique keyed
fingerprint keeps them from ever being issued twice.

- **Numbers are sealed.** When an account is opened (or a number issued), the Broker
  validates the number, encrypts it to the Settlement app's public key (HPKE: X25519,
  HKDF-SHA256, ChaCha20-Poly1305; see `crates/sealing`), and stores only that, a masked
  copy and a keyed fingerprint. **The Broker can't decrypt it:** only the Settlement app
  has the private key, and it decrypts only in memory, to write transaction files. A
  sealed number is bound to its account reference, so it can't be copied onto another
  account; see also [Bindings](#bindings).
- **Masked everywhere:** all but the last 4 characters are X (`XXXXX6789`,
  `XXXX XXXX XXXX 4242`). API responses, pages and logs never carry a full number. A
  rejected form is shown again without the number.
- **No duplicates:** the same bank account or bill can't be open twice for one person
  (409, naming the open one), found through an HMAC fingerprint, since sealed values
  can't be compared.
- **Status:** `active` ⇄ `frozen`, and either can become `closed`, which is final. Other
  moves are refused (409). No delete: accounts are closed, never removed. A **deposit**
  closes only at 0.00 and with nothing in flight: while it holds money (or is
  overdrawn), or while an instruction from or into it is pending or awaiting the bank,
  closing is refused with 409 saying what's left. The check holds the deposit's ledger
  lock to the commit, so no instruction slips in as it closes.
- **Dormant deposits** (`services/broker/src/dormancy.rs`). A deposit nobody has used
  for 12 months becomes `dormant` (`DORMANT_AFTER_MONTHS`). The Broker checks after it
  closes the days, so every `DAY_CLOSE_SECONDS` and at start. Using it means money in or
  out by anything but the Bank's own interest and fees, a payment made from it (even one
  cancelled since), opening it, or reactivating it (`deposit_last_used` in the
  migration). A dormant deposit still takes money in and earns interest (and pays its
  fee), but payments out of it are refused, and money in doesn't wake it. Its **owner**
  (or an admin) **reactivates** it with `POST /v1/bank-accounts/{id}/reactivate`, or the
  **Reactivate** button in Account Management. The 12 months then start again from that
  day. It's a step of its own, not a status change: `PATCH {"status": "active"}` is
  refused. An admin may still freeze or close a dormant deposit. Credit cards never go
  dormant. Both steps are in the audit log (`account.dormant` by `broker`,
  `account.reactivated`).
- **Notices** (`services/broker/src/notices.rs`, `crates/common/src/notices.rs`). The
  Bank tells an account's owner when their deposit goes dormant or is active again; when
  an admin freezes, unfreezes or closes one of their accounts; when an account is given
  to someone else (the old and the new owner are both told, neither who the other is);
  when one of their payments fails, as it's sent or by the bank's result (its submitter
  and the owner of the account it was from); and when a month closes, that its statement
  is ready (once per account and month); and when a certificate of deposit matures in
  30 days, and when it matures or is closed early. Each notice is written in the same transaction
  as the change it tells of, and names accounts by reference, never by number. They're
  personal: everyone, admins too, sees only their own. Every page's header shows
  **Notices** with the unread count, linking to Account Management's **Notices** page
  (`/accounts/notices`, also linked from Your account); opening it marks what it shows
  as read. Notices older than 12 months are removed as the Broker closes the days.
- **Deposit products** (`crates/common/src/products.rs`, `services/broker/src/products.rs`):
  every deposit is on one version of a product. A version holds the terms: APY, monthly
  fee and the balance that waives it, minimum opening deposit, overdraft limit (checking
  only) and monthly withdrawal limit (savings only). A version is never changed: new
  terms are a new version, which new deposits get. Deposits already open keep theirs
  until an admin moves them (`PUT /v1/bank-accounts/{id}/product`). Admins add, re-term,
  retire and re-offer products; everyone sees the active ones. A deposit opened with just
  an `account_type` goes on the oldest active product of that type. The migration put
  existing deposits on Basic Checking and Basic Savings v1, which have neutral terms.
- **Certificates of deposit** (`crates/common/src/certificates.rs`,
  `services/broker/src/certificates.rs`). A product may be a `certificate`: a term in
  months, a fixed APY, a minimum opening deposit and an early-close penalty of so many
  days' interest (no fee, overdraft or withdrawal limit). To ACH and the bindings a CD
  is a savings account. It's **funded once**: its term starts the day its opening
  deposit arrives, it takes nothing more in, and it's never a payment's source (nor on
  the payment forms' pickers). Interest compounds monthly like every deposit's, at its
  version's rate for the whole term; admins can't move it to other terms. Its owner
  chooses what happens **at maturity** (`PUT /v1/bank-accounts/{id}/certificate`):
  renew (the default) for another term on the product's terms then, or pay out to one
  of their own checking or savings accounts, which closes it. They get a notice 30 days
  ahead and another when it matures; the day close does the rest. **Closing early**
  (`POST …/certificate/close`, with `GET …/certificate` saying what it would pay) pays
  the interest to date in, takes the penalty, capped at the interest earned this term so
  the owner never gets back less than the term began with (after a renewal that includes
  what the old term earned, posted yet or not), and pays the rest out. No
  penalty in the 10 days after a renewal. A CD never goes dormant.
- **What the terms do now.** A product with a minimum needs an `opening_deposit` of at
  least that much. Its source is `"cash"`, posted as the deposit opens, or one of the
  owner's own accounts: an ACC- deposit, moved by book, or an EXT- US bank account,
  pulled by ACH. The transfer is an ordinary instruction made by the admin who opened
  the deposit. The deposit is **pending funding** until its balance reaches the minimum,
  then the Broker makes it active by itself. While pending, it can receive money but not
  pay any out. Nobody can make it active or freeze it, and it closes only at $0 with
  nothing on its way. A checking product's **overdraft** limit counts toward what the
  deposit may spend. A savings product's **withdrawal limit** caps the payments out
  dated in one calendar month: a payment over it is refused (409) when it's made or
  re-dated, and fails if it's still over the limit when it's sent.
- **Interest and monthly fees** (`crates/common/src/deposit_days.rs`,
  `services/broker/src/deposit_days.rs`). The Broker closes each US Eastern day once it's
  over, by itself (every `DAY_CLOSE_SECONDS`, 300), and catches up on days it missed
  while down. Each deposit's balance at the end of the day earns balance × r / 365, where
  r = 12 × ((1 + APY)^(1/12) − 1) compounds monthly to the product's APY. It's kept to
  1/10^8 of a cent, in Postgres's exact NUMERIC. A balance of zero or less earns nothing.
  On a month's last day the month's interest is paid, rounded to the cent, from
  `GL:interest-expense`. The monthly fee is charged to `GL:fee-income` unless the balance
  stayed at or above the product's waiver every day; a deposit opened that month pays
  none. A fee may take a deposit below zero: the overdraft limit is for the customer's
  spending, not the Bank's charges. Both are dated at the end of the month's last day. A
  day closes once (`deposit_days`, insert-only), with a lock so two Brokers can't both
  close it. The first close after the deploy covers only yesterday: no history is made
  up. A deposit closed mid-month isn't paid that month's interest (it had to be emptied
  to close).
  Admins see the closed days on the **Days** page (`/accounts/days`); a deposit's
  statement shows what it has earned since its last payment.
- **Monthly statements** (`crates/common/src/statements.rs`,
  `services/broker/src/statements.rs`, `services/account-app/src/statements.rs` and
  `statement_pdf.rs`). Every deposit and credit card has one per calendar month (US
  Eastern), from the month it opened to today's: a closed month's is **final** once the
  Broker has closed its last day (so its interest and fee are on it); today's month is
  **to date** and says so. Each has the opening and closing balance (a card: what's owed),
  money in and out, every line with the balance after it (up to 2,000; the totals count
  them all), and for a deposit its days' average and lowest balance, the interest they
  earned and the fee, charged or why not. The Broker reads it all on one snapshot of the
  ledger. The Accounts app formats it once, and both the page and the PDF draw that: the
  PDF is made in the app by `printpdf` (pure Rust, the built-in PDF fonts, no files or
  network), US Letter, with the bank's print logo. Only the account's owner and admins
  see them.
- **The bank's logo**: Mock National Bank's temple, whose third column is a pencil (it's
  only a mock-up). Two versions in `frontend/src/assets/`: `mnb-logo.svg` (cream and gold
  on a navy tile) for the pages and the favicon, and `mnb-logo-print.svg` (navy on paper)
  for what's printed and the PDF. The Bank serves both at `/static/`; the React header
  draws the same one inline (`frontend/src/Logo.tsx`).
- Rules live in `crates/common/src/accounts.rs` and `account_rules.rs`; the tables are
  created by the migrations in `services/broker/migrations/`.

```bash
# Account Management. The payment examples above used INSTRUCTION_TOKEN.
APP="authorization: Bearer $ACCOUNT_TOKEN"
# The Bank's own: a deposit, or a credit card (the Broker issues the number)
curl $CA -X POST $B/v1/bank-accounts -H "$APP" -H "$WHO" -H 'content-type: application/json' \
  -d '{"name": "Jane Doe", "details": {"kind": "deposit", "product_id": 1,
        "opening_deposit": {"source": "EXT-00001002", "amount_minor": 10000}}}'   # or "source": "cash"
#   {"kind": "deposit", "account_type": "checking"}   (that type's oldest active product)
#   {"kind": "credit_card", "credit_limit_minor": 500000}
# Deposit products (adding, re-terming, retiring and moving: admins)
curl $CA -H "$APP" -H "$WHO" $B/v1/deposit-products
curl $CA -X POST $B/v1/deposit-products -H "$APP" -H "$WHO" -H 'content-type: application/json' \
  -d '{"name": "High-Yield Savings", "kind": "savings", "terms": {"apy_bps": 425, "min_opening_minor": 10000, "monthly_withdrawal_limit": 6}}'
curl $CA -X POST $B/v1/deposit-products/3/versions -H "$APP" -H "$WHO" -H 'content-type: application/json' \
  -d '{"terms": {"apy_bps": 450, "min_opening_minor": 10000, "monthly_withdrawal_limit": 6}}'
curl $CA -X PATCH $B/v1/deposit-products/3 -H "$APP" -H "$WHO" -H 'content-type: application/json' -d '{"status": "retired"}'
curl $CA -X PUT $B/v1/bank-accounts/1/product -H "$APP" -H "$WHO" -H 'content-type: application/json' -d '{"version_id": 4}'
# Closed days, interest and fees (the list and closing now: admins)
curl $CA -H "$APP" -H "$WHO" "$B/v1/deposit-days?limit=31"
curl $CA -X POST $B/v1/deposit-days/close -H "$APP" -H "$WHO"     # {"closed": [...]}: the days waiting, now
curl $CA -H "$APP" -H "$WHO" $B/v1/bank-accounts/1/interest       # earned, not yet paid
# Monthly statements: the months (newest first), then one month
curl $CA -H "$APP" -H "$WHO" $B/v1/bank-accounts/1/statements
curl $CA -H "$APP" -H "$WHO" $B/v1/bank-accounts/1/statements/2026-11
# (the PDF is the Accounts app's: /accounts/api/accounts/1/statements/2026-11/pdf, signed in)
# External accounts
APP="authorization: Bearer $EXTERNAL_ACCOUNT_TOKEN"
curl $CA -X POST $B/v1/external-accounts -H "$APP" -H "$WHO" -H 'content-type: application/json' -d '{"name": "Acme",
  "details": {"kind": "us_bank", "routing_number": "021000021", "account_number": "123456789", "account_type": "checking"}}'
# Other kinds' details:
#   {"kind": "uk_bank", "sort_code": "12-34-56", "account_number": "31415926"}
#   {"kind": "eu_bank", "iban": "DE89 3704 0044 0532 0130 00", "bic": "COBADEFFXXX"}
#   {"kind": "other_bank", "country": "CA", "bic": "ROYCCAT2", "account_number": "0001234567"}  (+ "currency": "CAD")
# Bill Payment: a biller in the directory (anyone; paid by check), then a bill with it
APP="authorization: Bearer $INSTRUCTION_TOKEN"
curl $CA -X POST $B/v1/billers -H "$APP" -H "$WHO" -H 'content-type: application/json' \
  -d '{"name": "City Power", "category": "utility", "address": {"line1": "1 Grid Way", "city": "Springfield", "state": "IL", "postal_code": "62701"}}'
curl $CA -H "$APP" -H "$WHO" "$B/v1/billers?q=power"
curl $CA -X POST $B/v1/billing-accounts -H "$APP" -H "$WHO" -H 'content-type: application/json' \
  -d '{"biller_id": 1, "customer_number": "CP-1234-5678", "nickname": "Electric"}'
# An admin makes it electronic: its bills are paid by ACH from now on
curl $CA -X PATCH $B/v1/billers/1 -H "$APP" -H "$WHO" -H 'content-type: application/json' \
  -d '{"bank": {"routing_number": "021000021", "account_number": "7770001112", "account_type": "checking"}}'
curl $CA -H "$APP" -H "$WHO" "$B/v1/accounts?family=bank,billing"     # every family at once: the instruction apps only
curl $CA -X PATCH $B/v1/bank-accounts/1 -H "authorization: Bearer $ACCOUNT_TOKEN" -H "$WHO" -H 'content-type: application/json' -d '{"status": "frozen"}'
```

### Billers

The **biller directory** holds the companies people pay bills to: each one's name, kind
(utility, card issuer, phone and internet, insurance, loan, government, other) and US
mailing address. A bill is one person's account with one of them: the biller, their
account number with it (sealed) and a nickname.

**Only electronic billers are shared.** A biller with only its address is **private** to
whoever added it: nobody else finds it, fetches it or adds a bill with it, and it never
stops anyone else adding the same one. Admins see every biller.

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
  copies (`POST /v1/billers/{id}/merge`): its bills move there, are paid by ACH, and it's
  retired. A merged bill keeps its old duplicate-check fingerprint, so the retired biller
  remembers which biller it went into, and a bill added to that biller later is checked
  against each biller merged into it: the same number isn't added twice.
- **Search** with `GET /v1/billers?q=` (two characters at least, any case): up to 20
  active billers whose name contains it, those starting with it first, the shared ones
  and the asker's own private ones. `?mine=true` lists the asker's private ones.
- **Not listed?** Anyone may add a biller with its name, kind and full address: it's
  theirs, paid by check (one shared biller per name and ZIP code, and one private one per
  person). Only admins correct, clear, merge or **retire** one: a retired biller can't be
  found by users, chosen for a new bill or paid.
- `SEED_BILLERS=true` fills an empty directory with made-up billers. Neither Compose nor
  the cluster sets it: admins add billers by hand. The regression adds its own.

### Owners

Every account has an **owner**, the Identity user it belongs to, and every instruction
records who **submitted** it (`submitted_by`), both taken from the signed-in person's
identity token, never from what a page sends.

| | user | admin |
|---|---|---|
| See accounts | their own (anyone else's is 404) | all, grouped by owner, each with how many (and, for the Bank's own, what they hold and owe) |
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
everything. Rules: `services/broker/src/auth.rs` (who sees what) and `account_checks.rs`
(which accounts an instruction may use).

### Balances (the ledger)

The Broker keeps a double-entry ledger of the Bank's own accounts (ACC-): every entry's
lines sum to zero (the database refuses one that doesn't, at commit), between customer
accounts and the Bank's own books (`GL:cash`, `GL:opening`, `GL:card-purchases`,
`GL:fee-income`, the FX accounts below, and a `GL:clearing:<rail>` per rail). Entries are
only ever added: the `broker` role can't change or delete one. Each ACC- account comes
back with `balance_minor` and `held_minor`.

| What | Posted |
|---|---|
| a book transfer or payment (ACC → ACC, or to someone at this Bank) | on its payment date: one side down, the other up |
| a payment out (ACH, check, Bacs, SEPA, wire) | when it completes: the deposit down, the rail's clearing account up |
| an ACH pull into a deposit | when it completes |
| cancelled or failed | nothing |
| an admin's cash deposit / card charge | at once |

- **No overdrafts.** A deposit may spend what's *available*: its balance less its holds
  (the payments out of it sent and not yet answered; a payment abroad holds what it costs
  in dollars, fee included). The money is checked **when a payment is sent**, not when
  it's made: a claim takes each one's cost from what's available, in order, and one that
  needs more than is left is **failed** ("not enough money when it was sent: … had …
  available"), never put in the file. A book transfer is checked on its date, the same
  way. The check and the posting share a transaction, with the account locked, so two at
  once can't both spend the same money.
- **Cards.** A card's balance is negative while something is owed on it. An admin posts
  its purchases, up to its credit limit; a bill payment can't pay more than is owed.
- **Opening balances are demo money.** Each deposit open when the ledger arrived was
  given 10,000.00 USD, invented so the demo had something to spend (`ledger.opening`,
  against `GL:opening`). Statements show it as "Demo opening balance (not real money)",
  and the home page says so. A new deposit opens at 0.00: it's funded by incoming
  payments or an admin's cash deposit.
- **Payments abroad** are booked at the correspondent's rate when they complete: the
  deposit pays the quoted dollars, `GL:fx-conversion` buys the currency, the currency
  leaves `GL:nostro:<currency>`, and the quote less the cost goes to `GL:fx-gain-loss`
  (positive: a gain). The deposit pays the flat fee too, to `GL:fee-income`.
- **Nostro reconciliation.** The Settlement app checks the correspondent's statement
  against the ledger's nostro movements (`GET /settlement/nostro?since=`), payment by
  payment. Its page shows each currency's balance there, what both sides moved, every
  difference (paid there but not booked, booked but not paid there, or different
  amounts) and the exchange gain or loss so far; the poller logs a warning when the
  differences change. A difference is only flagged: payments abroad keep going.
- **The books, for admins** (`common::gl`, `services/broker/src/gl.rs`, Money's
  `ledger.rs`). The ledger keeps one sign everywhere: positive is what the Bank owes or
  has earned (a deposit, fee income), negative what it holds or has spent (cash, a
  nostro, interest expense, what a card holder owes). So the trial balance shows a
  negative balance as a **debit** and a positive one as a **credit**. Each currency is a
  block of its own that must sum to zero, as every entry does. There's no conversion
  between currencies. Customers' deposits and cards are one row each and open into
  their accounts. Each GL account opens its lines, newest first, 50 at a time, between
  two days if asked, each with the entry's other accounts. `as_of` reads everything at
  the end of a past day (US Eastern), on one snapshot, and says whether the Bank has
  closed that day yet.

```sh
APP="authorization: Bearer $ACCOUNT_TOKEN"
curl $CA -X POST $B/v1/bank-accounts/1/deposits -H "$APP" -H "$WHO" -H 'content-type: application/json' -d '{"amount_minor": 50000, "memo": "branch deposit"}'     # admins
curl $CA -X POST $B/v1/bank-accounts/2/charges -H "$APP" -H "$WHO" -H 'content-type: application/json' -d '{"amount_minor": 4250, "merchant": "Corner Grocery"}'  # admins, a card
curl $CA -H "$APP" -H "$WHO" "$B/v1/bank-accounts/1/ledger?limit=50"   # its statement, newest first
# The Bank's books (admins, Money): trial balance, a GL account's lines, the customers behind a row
APP="authorization: Bearer $MONEY_TOKEN"
curl $CA -H "$APP" -H "$WHO" "$B/v1/ledger/trial-balance?as_of=2026-11-30"
curl $CA -H "$APP" -H "$WHO" "$B/v1/ledger/lines?account=GL:fee-income&from=2026-11-01&to=2026-11-30&limit=50"   # &before=<line id>: older
curl $CA -H "$APP" -H "$WHO" "$B/v1/ledger/customers?kind=deposits"     # or cards
```

## Settlement (transaction files)

The Settlement page (`/money/settlement`, admins only) shows how many instructions are
pending on each rail. **Write … file** then:

1. claims them from the Broker (for the admin signed in), which re-checks their accounts
   and their [bindings](#bindings) and moves them to `submitted` in a new batch
   (instructions that fail a check stay pending, and the page says why);
2. checks each item's bindings again, and decrypts each party's number with the private
   key, in memory;
3. writes the file to the outbox, **sealed** (`$OUTBOX_DIR/<rail>/<name>.sealed`,
   owner-only, written atomically; see below);
4. for Bacs, SEPA and wires, uploads the file to the correspondent bank: if it refuses
   the file, the file comes back out of the outbox and the batch is released (an upload
   that gets no answer is tried again; the correspondent gives the same file the same id);
5. reports the file name and SHA-256 (and the correspondent's id for it) to the Broker,
   or releases the batch (its instructions go back to pending) if anything failed. Once
   the Broker knows the correspondent has a file abroad, the app deletes it from the
   outbox: nothing here needs it again.

**An upload that gets no answer may still have arrived**, and releasing its batch would
send the same payments again in a new file. So the app first asks the correspondent
whether it has a file by that name: if it has, the batch is written with its id; only a
"no" releases it. If even that gets no answer, the batch stays **claimed**, its file in
the outbox, and the page says so.

**Batches left claimed** (that, or a crash between writing a file and telling the Broker)
are finished in the background: every `RECOVER_SECONDS` (60), each batch claimed for more
than `RECOVER_STALE_MINUTES` (10) is **written** if its file is in the outbox (and,
abroad, the correspondent has it), **released** if there's no file or the correspondent
says it never got it, and left for the next round if the correspondent can't be asked.
`RECOVER_STALE_MINUTES=0` turns recovery off.

This judges from the app's own outbox, so each batch is finished only by an app with the
outbox that claimed it. Each outbox has an id (`outbox-id` in its folder, `O-` and 16 hex
digits); the app names it on every claim, the Broker keeps it on the batch, and refuses a
written or a release that names another (409). A second Settlement app with its own
outbox leaves the first one's batches alone; apps sharing one outbox folder share its id.

**Finishing a batch by hand.** A batch claimed by an outbox that's gone for good isn't
recovered, since nothing here can tell whether its file was sent: an admin finishes it on
its batch page once it's been claimed 10 minutes.

| The batch | Abroad: the correspondent | May be |
|---|---|---|
| ACH, checks | — | released or marked written, once the admin ticks that they checked whether the file was sent |
| abroad | has one file for it | marked written, with that file and its id (its results are collected as usual) |
| abroad | never got one | released |
| abroad | has several, or can't be asked | nothing yet |

A reason is required, and one `settlement.finish_by_hand` audit row records it. A batch
marked written by hand has no SHA-256 (`by_hand`). The Broker allows it only for a named
admin, for the outbox the batch is still claimed by.

**Results.** The correspondent answers for each payment later. Every
`CORRESPONDENT_POLL_SECONDS` (15) the app asks about each batch still waiting and records
the results itself, `completed` or `failed` with the correspondent's reason; the Broker
logs them as `settlement-app`. ACH and check results are recorded by an admin on the page.

**The files hold the decrypted numbers**, so they're never on disk in plain text: each is
sealed to the Settlement app's own key (HPKE, bound to the file's name, so a sealed file
renamed won't open). Whoever takes an ACH or check file to the bank opens it with the
app's private key:

```sh
kubectl -n payment-system exec deploy/settlement-app -- \
  service open-file /outbox/files/ach/ach-000012-20261128T101500.ach.sealed > ach-000012.ach
```

(In the image the app is `/usr/local/bin/service`; `open-file` reads `SEAL_PRIVATE_KEY`,
already set in the pod.) The Broker's SHA-256 is of the plain file, what the bank gets.
The app deletes each file `OUTBOX_KEEP_DAYS` days after it was written (14 by default),
checking at start-up and then hourly, and logs each one; the Broker keeps each file's name
and SHA-256 for good. The same sweep seals any file left in plain text, seals files again
after a key change, and makes the outbox folders 0700 and the files 0600 again if anything
loosened them. In Kubernetes the outbox is `/outbox/files`, a folder of the app's own.

| Rail | File | Notes |
|---|---|---|
| ACH | NACHA, 94-character records in blocks of 10 | a debit entry for the debtor and a credit for the creditor (the Bank's own accounts at its routing number); a PPD batch (class 200) with every debit and the credits for payments and transfers, then a CIE batch (class 220, credits only) crediting billers, with the payer's name and the customer number as the individual ID; entry hash and control totals per batch and for the file |
| Bacs | Bacs Standard 18, 100-character records | to the correspondent, paid from the GBP nostro: a credit (99) per payee and one contra (17) debiting the nostro; **header/trailer labels are simplified**, so check them against a bureau's spec before real use |
| SEPA | ISO 20022 `pain.001.001.09` XML | to the correspondent, paid from the EUR nostro (the debtor's bank is the correspondent's BIC); one credit transfer per instruction; SEPA character set |
| Wire | ISO 20022 `pain.001.001.09` XML, cross-border | to the correspondent, paid from the nostro in the payment's currency (`NOSTRO_ID-CCY`); the beneficiary's bank by BIC, charges shared; amounts in the currency's own decimals |
| Check | CSV, one row per check | the check number (the instruction's id), date, amount, the biller's name and mailing address, and the customer number as the memo; written from the Bank's own account, so no account number is in it. Print and mail them, then record each result |

The page shows batches, counts, totals and file hashes, never file contents. Our own
details at each scheme come from `ORIGINATOR_NAME`, `BANK_ROUTING_NUMBER` (the ACH
origin), `ACH_ODFI_NAME` and `ACH_COMPANY_ID`; at the correspondent, from
`CORRESPONDENT_BIC`, `BACS_SUN`, `BACS_SORT_CODE` and `BACS_ACCOUNT` (the GBP nostro),
`SEPA_IBAN` (the EUR nostro) and `NOSTRO_ID` (the others). The test defaults are in
`services/settlement-app/src/main.rs` and match `correspondent-mock`'s. Without
`CORRESPONDENT_TOKEN`, batches abroad are released unsent. Book transfers have no file.

## Security

### Who may do what

- **People** sign in at Identity and get a session (below). Every page and API of every
  component needs one; only `/health` and the stylesheet are open. A write, sign-in and
  sign-out included, must show it came from the Bank's own pages (`Sec-Fetch-Site`, else
  `Origin`, else `Referer`); one from another site, or with none of the three, is refused
  (403), so a page elsewhere can't use someone's browser. A script that posts to these
  pages must send `Origin`; the Broker's API isn't affected.
- **The Bank** passes requests on, but never the browser's `Authorization`,
  `X-Acting-User`, `X-Identity-Token`, `X-Forwarded-*`, `Forwarded` or `X-Request-Id`
  headers: it sets `X-Forwarded-For` to the address it saw. It refuses paths that aren't
  plain (`..`, `//`, encoded dots or slashes: 400) and bodies over 1 MiB (413), and never
  routes `/internal` (Identity's session check). Only Identity's answers may set cookies:
  a `Set-Cookie` from any other component is dropped and logged.
- **The components** each call the Broker with their own token (`INSTRUCTION_TOKEN`,
  `ACCOUNT_TOKEN`, `EXTERNAL_ACCOUNT_TOKEN` or `MONEY_TOKEN`), and the Broker allows only
  the routes that app needs. They name the signed-in person only
  with Identity's token for them (`X-Identity-Token`, 60 seconds, PASETO v4.public). The
  Broker checks it against `IDENTITY_PUBLIC_KEY` (a bad one gets 401), keeps no users of
  its own, and takes no other word for who someone is. Every account and instruction call
  names a person, reads included (400 without), and sees only what that person may.
- **The Settlement app** calls the Broker with `SETTLEMENT_TOKEN`. Claiming a batch needs
  a named admin. Recording a batch's file or releasing it needs a named admin, or the app
  on its own (recovery, the poller). ACH and check results need a named admin; results
  abroad come only from the app's poller. It can't open accounts or make instructions.
- **Admins** manage users at Identity. The role in the identity token decides the rest:
  only an admin opens the Bank's own accounts, freezes, closes or reassigns accounts, adds
  an external account for someone else, sees other people's accounts, instructions and
  audit entries, makes disbursements, or uses Money and Settlement.
- **A request that can't be read** (a field missing, sent twice or of the wrong kind, an
  ID that isn't one) gets a 400 in our own words, as JSON or a page. The framework's text
  names Rust types and can quote what was sent, so a middleware in every web app
  (`own_errors` in `crates/common/src/webapi.rs`) replaces it. The Broker
  does the same (`services/broker/src/error.rs`).
- Anything else that can reach the Broker gets 401; only `/health` and `/health/db`
  answer without a token. Rules: `services/broker/src/auth.rs`.

### Identity: sign-in and sessions

Sign-in lives in **Identity** (`services/identity`), at https://bank.localhost/identity,
with **its own database** (`identity`, on the same Postgres) and its own role.

- **Sessions.** Signing in sets one cookie, `__Host-session` (Secure, HttpOnly,
  SameSite=Strict, Path=/, no Domain), holding 32 random bytes; the `sessions` table keeps
  only their SHA-256. A session ends **20 minutes after it was last used**, and **12 hours
  after it began** however busy it's been; also when its user signs out, is disabled or
  has their password changed, or from their account page ("End" or "Sign out
  everywhere"). A sign-in still waiting for its code ends too if the password it began with
  is changed or reset, or the user disabled. Every 30 minutes a sweep deletes expired rows. The table is `UNLOGGED`, so
  Postgres empties it after a crash: everyone signs in again.
- **Back where you were.** A page without a session sends the browser to
  `/identity/sign-in?return=<path>`, and back afterwards. Only paths on this host under
  `RETURN_PREFIXES` (default `/`) are followed.
- **Every component checks the session** with Identity (`crates/common/src/session.rs`)
  on every request, including a page. A sign-out, disable, demotion, or password change
  is seen on the next request. If Identity can't be reached, the request is refused
  (503). Checking counts as activity, and Identity writes that down at most once a
  minute, so a session still ends 20 minutes after it was last used.
- **Checking a session.** Components `POST /internal/sessions/validate` with
  `{"session": "<cookie value>"}` and `Authorization: Bearer <SESSION_CHECK_TOKEN>`. A good
  session answers 200 with `user`, `role`, `expires_at` and a 60-second identity token for
  the Broker (signed with `IDENTITY_SIGNING_KEY`); anything else 401.

**Passwords.** Each person has their own name and password: an argon2id hash (never the
password), a role, and whether they're active. The components never see passwords or
hashes. Names are 1-64 letters, digits, `.`, `_`, `-` or `@`. A new password must be 16
to 256 characters with no space at either end, have at least 6 different characters, not
be one piece repeated, not contain the person's name, and not contain a very common
password or keyboard run.

**Authenticator codes** (`services/identity/src/mfa.rs`, `pending.rs`). Everyone signs in
with their password and then a 6-digit code from an authenticator app (TOTP, RFC 6238,
with **HMAC-SHA-256**, every 30 seconds, one step either side, each code usable once).

- **The password alone is never answered.** The first step checks it but always goes on
  to the code page. Whether it was right is kept only in the `pending_sign_ins` table (by
  the SHA-256 of a one-time `__Host-signin` cookie, for 5 minutes, used once). The second
  step says either that you're in or that the name, password and code don't match.
- **Setting up** takes a one-use **setup code**, good for 7 days: adding someone shows
  theirs, `add-admin` prints it, and an admin can issue a new one on the Users page (not
  for themselves), which resets that person's app and ends their sessions. Give it in
  person. Entered in place of the app's code, it shows a QR code; the app's first code
  finishes it. Some apps ignore the algorithm and make SHA-1 codes: their first code
  never matches, so use another app.
- **Recovery codes.** Setting up shows 10, once. Each signs you in once in place of the
  app's code; **Your account** makes new ones, with a code from the app.
- **At rest.** App secrets are sealed (XChaCha20-Poly1305) with `IDENTITY_TOTP_KEY`, tied
  to their user; setup and recovery codes are kept only as SHA-256.

An admin who can't sign in (or anyone, with access to the cluster) gets a new setup code
from the command line:

```bash
kubectl -n payment-system exec deploy/identity -c identity -- service setup-code <name>  # Kubernetes
docker compose exec identity service setup-code <name>                                  # Compose
```

**Test accounts**, strictly for testing, sign in with a password alone: no code page.
Only the server's command line makes one, with a random 32-character password it prints
once; a name already in use is refused, so no real user becomes one. A test account is
always a user, never an admin (the database enforces it), can't be given a setup code,
and each sign-in is logged as a warning and in the audit log as a test account's. A wrong
password goes on to the code page like anyone's. Disable it on the Users page when
testing is done. `scripts/seed-test-account.py <name>` then gives it a checking account
(2,500.00), a savings account (10,000.00) and a credit card (5,000.00 limit, 125.40
owed), as an admin: it asks for your name, password and code, and signs out after.

```bash
kubectl -n payment-system exec deploy/identity -c identity -- service test-account <name>  # Kubernetes
python3 scripts/seed-test-account.py <name>                                              # on the server
```

**Sign-in limits** (`crates/common/src/throttle.rs`), so passwords and codes can't be
guessed quickly:

- **5 wrong sign-ins in a row** (a wrong password, code or both) for a name, from one
  address: then one more try a minute, even with the right ones. Signing in clears it. It's per address, so
  someone guessing elsewhere can't lock a person out.
- **30 attempts that aren't right a minute** from one address, whatever the names.
- Either way the page shows **Too many sign-in attempts** (429) with how long to wait.
- **Changing your own password** checks the current one under the same limits (same name,
  same address), so a stolen session can't be used to guess it: wrong ones count towards
  sign-in's pause too, and each is logged. A new password that breaks the rules is
  refused first and costs no try.
- At most two password checks run at once; one that can't start within 2 seconds gets 503.

The address is the browser's as the Bank sees it (`BEHIND_PROXY=true`: the last
`X-Forwarded-For` entry, the one Traefik added). Traefik only knows it if its Service has
`externalTrafficPolicy: Local`: with Kubernetes' default, everyone comes from one address
inside the cluster (`10.42.0.1` on k3s) and shares one set of limits, so anyone's wrong
tries hold up everyone. The k3s steps below set it. The limits are kept in Identity's
database, so a restart does not clear them. If they can't be written, the attempt is refused.

**Admins** add people at `/identity/users`, choose their role (`admin` or `user`), set a
new password, and disable or re-enable them. Nobody is deleted, so a name in the audit log
always means the same person. An admin can't disable or demote themselves, so there's
always one admin. **Everyone** can change their own password and see and end their
sessions on **Your account**. **The first admin** comes from the command line, with a
password typed twice (hidden). It prints their setup code:

```bash
kubectl -n payment-system exec -it deploy/identity -c identity -- service add-admin <name>  # Kubernetes
docker compose exec identity service add-admin <name>                                      # Compose
```

### The audit log

Every change goes through the Broker with the signed-in person's identity token, and the
Broker writes an `audit_log` row in the same transaction: when, who, from which app, what,
and to what. A change never happens without its row, and the row never contains account
numbers. The Broker's role may add and read rows but never change or delete them.

| Logged | When |
|---|---|
| `account.open`, `account.status`, `account.owner` | an account is opened, frozen, unfrozen, closed or given to someone else |
| `account.dormant`, `account.reactivated` | a deposit unused for 12 months goes dormant (by `broker`); its owner or an admin wakes it |
| `instruction.create`, `instruction.status` | an instruction is created, cancelled, completed or failed (the Broker's own, as it's sent, by `broker`) |
| `instruction.rate` | a payment abroad's rate is fixed as it's sent (with the estimate it replaced) |
| `instruction.change` | a pending one's amount or payment date is changed (old → new) |
| `settlement.claim`, `settlement.written`, `settlement.release`, `settlement.finish_by_hand` | a batch is claimed, its file written, the claim given back, or an admin finishes it |
| `settlement.binding_failed` | a claim left an instruction out because its bindings don't check |
| `keys.rotate` | the numbers and fingerprints moved to new keys |
| `database.change` | a change to who pays whom, made in the database itself (its columns, never values) |

Identity keeps its own `audit_log` (sign-ins, sessions, users). Money's **Activity** page
(`/money/activity`, `?actor=<name>` for one person) shows the newest 200 changes.

**Request IDs.** Every browser request gets an ID from the Bank (`R-` and 16 hex digits),
which goes in `X-Request-Id` to the component, to Identity, to the Broker and to the
correspondent. Every log line carries it (`request{request_id=R-…}`), the answer carries
it back, error pages show it as a **Reference**, and each audit row it causes stores it
(shown on the Activity page). To follow one change, search the logs for its row's ID.
Each background round of the Settlement app makes an ID of its own. The ID only labels:
nothing is decided by it.

### Keys

```bash
cargo run -p settlement-app -- keygen      # or: docker run --rm paysys-settlement-app service keygen
cargo run -p identity -- keygen            # Identity's own
```

| Setting | Who has it | What for |
|---|---|---|
| `SEAL_PUBLIC_KEY` | Broker | seal numbers (can't open them) |
| `SEAL_PRIVATE_KEY` | **Settlement app only** | open numbers to write files |
| `FINGERPRINT_KEY` | Broker | spot duplicate accounts, payees at this Bank |
| `BINDING_KEY` | Broker, Settlement app (the same) | [bindings](#bindings) |
| `SETTLEMENT_TOKEN` | Broker, Settlement app | the Settlement app's calls |
| `INSTRUCTION_TOKEN` | Broker, instruction-app | Funds Transfer, Disbursements and Bill Payment |
| `ACCOUNT_TOKEN` | Broker, account-app | the Bank's own accounts |
| `EXTERNAL_ACCOUNT_TOKEN` | Broker, external-account-app | accounts at other banks |
| `MONEY_TOKEN` | Broker, money-app | the overview, the activity log and the ledger |
| `CORRESPONDENT_TOKEN` | Broker, Settlement app, correspondent-mock | calls to the correspondent bank |
| `BROKER_DB_PASSWORD` | `broker migrate`, Broker | the Broker's own database login |
| `IDENTITY_SIGNING_KEY` | **Identity only** | signs the identity tokens |
| `IDENTITY_PUBLIC_KEY` | Broker | checks them |
| `SESSION_CHECK_TOKEN` | Identity, the Bank, every component | asking Identity whether a session is good |
| `IDENTITY_DB_PASSWORD` | Identity | its own database login |
| `IDENTITY_TOTP_KEY` | **Identity only** | seals the authenticator apps' secrets; if it's lost, everyone sets up their app again |

If the seal keys don't match, the Settlement page says so and won't write files. Losing
the private key means the stored numbers can't be decrypted again: keep a copy safe.

### Bindings

Whoever can write to the payments database (a leaked Broker password, an injected query,
a doctored backup) could otherwise send a payment elsewhere: seal their own account
number for a payee's reference, or change a routing number, a biller's address, or an
instruction's amount or parties. So the Broker binds what every file is made from with a
keyed MAC (HMAC-SHA256 with `BINDING_KEY`, which the database never sees;
`services/broker/src/bindings.rs`):

- each account's **party** (its details as the Settlement app gets them: routing number,
  BIC, the sealed numbers and the reference they're sealed to, a bill's biller and
  mailing address), in `party_bindings`;
- each **instruction**'s id, kind, amount, currency, parties, reference, rail, rate and
  submitter, in its `binding` column.

It binds them when they're legitimately written (an account opened, a biller changed or
merged, a number sealed again, an instruction made or moved to ACH), and only after
checking the binding as it stood before, so a change made behind its back is never made
to look legitimate. A claim leaves out, pending, any instruction whose bindings don't
check (`settlement.binding_failed`: an admin looks into it), and the Settlement app checks
them again before it writes a file, releasing the batch if one fails.

Everything from before bindings was bound once, at the Broker's first start with them
(recorded in `binding_backfills`, which the Broker's role can add to but not change).
After that a missing binding is a failure, never bound afresh. On top of that, the
Broker's role can't change who an instruction pays, its amount or an account's routing
details at all (column grants), and a trigger logs every change to those columns
(`database.change`), whoever makes it, the admin role included.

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
   where each serves both), apply, and restart the **Broker first**, then the Settlement
   app. At start-up the Broker binds every account and instruction again with the new
   binding key (only those that check with the old).
2. The Settlement app opens every sealed number with the old key and seals it again with
   the new one, and works out each fingerprint again with the new key, checking each
   against the old fingerprint. The Broker swaps them all in one transaction, with the
   key it records as active (`fingerprint_key`), so duplicates and payees at this Bank are
   found throughout. One audit row (`keys.rotate`) records it.
3. The outbox's files are sealed again with the new key when it's tidied (at start-up and
   every hour), keeping their age.
4. When the Settlement page says the rotation is finished, remove every `*_OLD` line (and
   the Settlement app's `FINGERPRINT_KEY`) and restart both.

The Broker won't start with a `FINGERPRINT_KEY` that isn't the active one unless it also
has the active one as `FINGERPRINT_KEY_OLD`.

### When the Broker won't start over its fingerprint key

Its log says which key the stored fingerprints use and which it was given:

```
the stored fingerprints were made with fingerprint key X, but FINGERPRINT_KEY is Y and FINGERPRINT_KEY_OLD holds [...]
```

- **A rotation went wrong** (the new keys went in without `*_OLD`, or `*_OLD` was
  removed before the Settlement page said the rotation was finished): put key X back as
  `FINGERPRINT_KEY_OLD`, for the Broker and the Settlement app, and restart the Broker.
  The rotation finishes; then remove `*_OLD` as usual.
- **The wrong key was pasted in:** put key X back as `FINGERPRINT_KEY` and restart.
- **Key X is lost for good:** recover, below.

### Recovering a lost fingerprint key

Every fingerprint can be made again from the sealed numbers, which the Settlement app
can open, without the lost key. Nothing checks the new fingerprints against the old, so
it's an admin's decision, never automatic:

1. Give the Broker a new `FINGERPRINT_KEY` (`settlement-app keygen` prints one) and
   `FINGERPRINT_KEY_LOST=X`, the lost key's id from the error, in
   `k8s/broker-keys.env` (Compose: `.env`). Apply and restart it. It starts, but refuses
   to add accounts or billers (503) until step 2: it can't check them for duplicates. A
   `FINGERPRINT_KEY_LOST` naming any other key is refused.
2. Where the Settlement app runs, with the Broker's new key:

   ```bash
   rdctl shell kubectl -n payment-system exec deploy/settlement-app -- \
     env FINGERPRINT_KEY=<the Broker's new key> settlement-app recover-fingerprints
   ```

   It opens each number and fingerprints the identity the Broker would take of that
   account today; the Broker swaps them all in one transaction, records the new key as
   active and writes one audit row (`keys.recover`). It refuses if the Broker's key isn't
   lost, or if it's given any key but the Broker's.
3. Remove `FINGERPRINT_KEY_LOST` and restart the Broker.

A bill moved by a biller merge, or a card turned into a bill, gets the fingerprint a new
bill would have, so duplicates are found as they would be today.

### Rotating tokens

A shared token can be changed without refusing anyone meanwhile. The service that checks
it also accepts the one it replaces, given as `*_OLD` (one, or several separated by
commas); callers only ever send the token itself.

| Token | Checked by | Its `*_OLD` goes in |
|---|---|---|
| `INSTRUCTION_TOKEN` | Broker | `k8s/broker-keys.env` |
| `ACCOUNT_TOKEN` | Broker | `k8s/broker-keys.env` |
| `EXTERNAL_ACCOUNT_TOKEN` | Broker | `k8s/broker-keys.env` |
| `MONEY_TOKEN` | Broker | `k8s/broker-keys.env` |
| `SETTLEMENT_TOKEN` | Broker | `k8s/broker-keys.env` |
| `SESSION_CHECK_TOKEN` | Identity | `k8s/identity-keys.env` |
| `CORRESPONDENT_TOKEN` | the correspondent (here, the mock) | `k8s/correspondent-keys.env` |

1. Make a new token (`keygen` prints fresh ones). Where it's checked, set the new one and
   put the old one in `*_OLD`; restart that service. Both are accepted now.
2. Give the new token to every caller (the other `*-keys.env` files) and restart them.
   `CORRESPONDENT_TOKEN`'s callers share its file, so step 1 already gave it to them.
3. Remove `*_OLD` and restart the service that checks it: the old token is refused.

In Compose, one `.env` serves everyone: set the new token and `*_OLD` together,
`docker compose up -d`, then remove `*_OLD` and do it again. A service won't start with an
`*_OLD` that is its own token or shorter than 32 characters, or (the Broker) one shared
between `INSTRUCTION_TOKEN`, `ACCOUNT_TOKEN`, `EXTERNAL_ACCOUNT_TOKEN`, `MONEY_TOKEN`
and `SETTLEMENT_TOKEN`.

### TLS

```bash
cargo run -p settlement-app -- certgen certs        # Compose and `cargo run`
cargo run -p settlement-app -- certgen k8s/certs    # Kubernetes (its own CA)
```

writes a private CA (`ca.crt`, and its key `ca.key`) and certificates signed by it (the
`*.key` files are secrets; both folders are git-ignored and kept out of Docker builds).
The CA lasts ten years, the certificates two. `ca.key` is only for `certgen renew`: no
service is given it.

| Hop | Protection |
|---|---|
| browser → Ingress (Kubernetes) | HTTPS (`web.crt`, HSTS with `includeSubDomains`), TLS 1.2 or newer with AEAD cipher suites only (`k8s/traefik-tls.yaml`); Traefik puts the security headers on every answer, its own errors included, and drops `Server` (`k8s/traefik-headers.yaml`); `http://` is redirected before reaching an app. Trust `ca.crt` in your browser, or accept the warning once |
| Ingress → Bank, frontend (Kubernetes) | HTTPS with each one's own certificate; Traefik trusts only `ca.crt` and checks the name (`k8s/traefik-backend-tls.yaml`) |
| Bank → components, Identity, frontend | HTTPS, trusting only `ca.crt` (`BROKER_CA`) and checking the name |
| components → Broker | HTTPS (`broker.crt`), trusting only `ca.crt`; no plain-HTTP fallback. This hop carries the tokens and sealed numbers, and full numbers while an account is opened |
| Broker, Identity → Postgres | `sslmode=verify-full` against `ca.crt` (`db.crt`). Postgres refuses any network connection without TLS, and any local connection without a password (`k8s/postgres/pg_hba.conf`) |
| Broker, Settlement app → correspondent | HTTPS (`correspondent-mock.crt`), trusting only `ca.crt`. This hop carries the files abroad, with full account numbers |
| browser → Bank (Compose) | plain HTTP, published on 127.0.0.1 only: it never leaves your machine |

In Kubernetes nothing crosses the cluster network unencrypted. Compose is the same on
every hop above except the last: the browser reaches the Bank over plain HTTP, and only
on 127.0.0.1. Every service serves HTTPS whenever `TLS_CERT` and `TLS_KEY` are set;
without them (only sensible for `cargo run`) it serves plain HTTP, and its callers log
a warning.

**Post-quantum key exchange.** The services' TLS (rustls on `aws-lc-rs`, set up by
`common::server::install_crypto`) offers the hybrid X25519MLKEM768 first and falls back to
X25519, so a recorded session can't be decrypted later by a quantum computer. Traefik and
nginx offer it too, and Postgres 18 does through `ssl_groups`
(`k8s/postgres/start-postgres.sh`), so every hop above uses it; the regression checks it
for Postgres and the Broker. Certificates stay ECDSA P-256: post-quantum (ML-DSA) certificates aren't
supported yet by browsers, Traefik, cert-manager or step-ca. A new `reqwest` client must
be built after `install_crypto()` (as `internal_http_client` does), or it panics with "No
provider set".

**Renewing, or a new service's certificate:** issue them again from the same CA, then
re-apply (or restart, in Compose). `ca.crt` doesn't change, so nothing needs to trust
anything new; a service key that leaked is replaced the same way. `renew` refuses a
`ca.key` that isn't `ca.crt`'s, and never issues past the CA's end.

```bash
cargo run -p settlement-app -- certgen renew k8s/certs            # every certificate
cargo run -p settlement-app -- certgen renew k8s/certs broker web # just these
```

**A new CA** is only needed if `ca.key` leaks or the CA nears its end: `certgen` into an
empty folder, replace every file in `k8s/certs/`, re-apply, and trust the new `ca.crt`.

### Database roles

Neither the Broker nor Identity uses the database's admin (`POSTGRES_USER`, a superuser).
Before each start, a short-lived `migrate` step (a Kubernetes init container; the
Compose services `broker-migrate` and `identity-migrate`) connects as the admin, applies
the migrations, and sets up the service's own role (`broker` with `BROKER_DB_PASSWORD`,
`identity` with `IDENTITY_DB_PASSWORD`). Only that step gets the admin password. The
Broker's role can:

| May | May not |
|---|---|
| read and add rows in its tables, use their sequences | create, change or drop tables |
| change only the columns its work changes (an instruction's status, batch and settled rate; an account's status, owner and sealed number; whether a notice was read) | change who an instruction pays, its amount or FX, or an account's routing details, or a notice's text |
| delete notices (only those: after 12 months) | delete any other row |
| read the migration history | change the migration history, the audit log, the ledger or `binding_backfills` (only add to them) |
| connect to this database | create roles or databases, read server files, run programs (`COPY … PROGRAM`), see password hashes |

The Broker refuses to start if its login can administer the database, or if migrations
are missing. Running `migrate` again re-applies these rights and sets the password, so
changing `BROKER_DB_PASSWORD` and restarting rotates it.

### The network

Only the Bank and the frontend's assets have an Ingress. In Kubernetes,
`k8s/network-policy.yaml` denies everything by default, both ways and for any pod added
later, and then allows only:

| Pod | May be reached by | May connect to |
|---|---|---|
| Bank | Traefik (3000) | Identity, the components (3000), the frontend (8443) |
| frontend | Traefik, the Bank (8443) | nothing |
| Identity | the Bank and the components (3000) | Postgres (5432) |
| Funds Transfer etc. (instruction-app), Accounts, External accounts, Settlement | the Bank, Money's health checks (3000) | the Broker (8080), Identity (3000); Settlement also the correspondent (3000) |
| Money | the Bank (3000) | the Broker, the components, Identity |
| Broker | the components (8080) | Postgres (5432), the correspondent (3000) |
| correspondent-mock | the Broker, the Settlement app (3000) | nothing |
| Postgres | the Broker, Identity (5432) | nothing |

(Every pod that connects anywhere may also reach DNS.) So no pod can reach the internet
or the Kubernetes API, and the Settlement app, which holds the private key, can talk only
to the Broker and the correspondent.

### Containers

Every container runs as an unprivileged user (the services as 10001, the frontend as
101, Postgres as 999), with a read-only root filesystem, no Linux capabilities, no way to
gain privileges, the runtime's default seccomp filter and a memory limit. Pods get no
Kubernetes API token. The `payment-system` namespace **enforces** Kubernetes' `restricted`
Pod Security standard, so a pod that breaks these rules is refused. Compose applies the
same rules (`x-hardened` in `compose.yaml`).

| Image | Build stage | Runtime |
|---|---|---|
| the services (`Dockerfile`) | `rust:*-trixie` | `debian:trixie-slim` (Debian 13) |
| the frontend (`frontend/Dockerfile`) | `node:*-trixie-slim` | `nginxinc/nginx-unprivileged:*-alpine` |
| Postgres (`postgres/Dockerfile`) | — | `postgres:18-trixie` (Debian 13), plus Debian's fixes |

Base images are pinned by digest, so a rebuild starts from exactly what was tested.
Every image the system runs, Postgres included (`paysys-postgres`), is built locally
(`docker compose build`) and run with `imagePullPolicy: Never`: none is pulled from
anywhere at run time. The regression builds the same Postgres image.

**Keeping them current:**

- **Weekly, Dependabot** proposes new digests and tags for every base image. Postgres's
  (only in `postgres/Dockerfile`) stays within Postgres 18: a new major version can't
  open the cluster's data directory without a dump and restore (see "Upgrading
  Postgres"). `tests/check_image_pins.py` fails CI if any base image isn't pinned. Merge
  these once CI is green.
- **Each build** applies Debian's and Alpine's security fixes itself (`apt-get upgrade`
  and `apk upgrade` in the runtime `base` stages, and in `postgres/Dockerfile`), without
  waiting for a new base image. Docker caches that step: to pick up fixes released since
  the last build, clear the layer cache first (`docker builder prune -af --filter
  type=regular`; the cargo and npm caches are kept).
- **Weekly, CI scans** those images with Trivy (`.github/workflows/images.yml`). It fails
  on a HIGH or CRITICAL finding that has a fix. A red scan means rebuild and redeploy.
  Postgres's `gosu` is skipped: a Go program used only to drop from root at startup,
  whose Go findings apt can't fix, and Compose and Kubernetes start Postgres as its own
  user, so it never runs there.
- **Any time, locally:** `scripts/scan-images.sh` (from WSL or any Linux shell) scans the
  images the cluster runs (`paysys-*:latest`, Postgres included) with the same Trivy,
  prints a summary, and saves reports under `./trivy-reports/`. `--all` includes unfixed
  findings, `--severity` changes the levels, naming images scans just those. It exits 1
  if one of our images has findings.
- **Redeploy at least monthly**, and soon after a red scan: merging changes nothing on the
  cluster until the images are rebuilt and the pods restarted.
- **Debian's next release** (14, expected around 2027): move within about a year,
  changing the `Dockerfile`'s two `FROM` lines together so a binary is never built against
  a newer glibc than it runs with. Trixie has security support until about mid-2028.

## Running it

### On Kubernetes (Rancher Desktop)

```bash
# First time only: settings, keys and certificates
cp k8s/secrets.env.example k8s/secrets.env       # set POSTGRES_PASSWORD, HEALTHCHECK_PASSWORD, BROKER_DB_PASSWORD
cargo run -p settlement-app -- keygen             # split its sections between these files:
cp k8s/broker-keys.env.example k8s/broker-keys.env
cp k8s/web-keys.env.example k8s/web-keys.env
cp k8s/settlement-keys.env.example k8s/settlement-keys.env
cp k8s/correspondent-keys.env.example k8s/correspondent-keys.env
cargo run -p identity -- keygen                   # Identity's own keys:
cp k8s/identity-keys.env.example k8s/identity-keys.env
cargo run -p settlement-app -- certgen k8s/certs

docker compose build                         # the cluster uses these locally built images
kubectl apply -k k8s/                        # create / update everything
kubectl -n payment-system get pods           # all eleven should be Running
# First time only: the first admin
kubectl -n payment-system exec -it deploy/identity -c identity -- service add-admin <your-name>
```

Then open https://bank.localhost (`*.localhost` always points at your own machine). The
`k8s/*.env` files and `k8s/certs/` are secrets: they're git-ignored, never commit them.

After changing code, rebuild and restart:

```bash
docker compose build                                       # or one service: docker compose build broker
kubectl -n payment-system rollout restart deploy/broker    # restart whichever you rebuilt
kubectl -n payment-system logs -f deploy/broker            # follow logs
# A local connection needs the admin password. The running pod does not have it;
# the prepare container's secret does. The name has a content hash. The password
# goes in on stdin and is kept in a file removed when psql exits. It is not a
# command argument.
SECRET=$(kubectl -n payment-system get sts db -o jsonpath='{.spec.template.spec.initContainers[0].env[0].valueFrom.secretKeyRef.name}')
kubectl -n payment-system get secret "$SECRET" -o jsonpath='{.data.POSTGRES_PASSWORD}' | base64 -d \
  | kubectl -n payment-system exec -i db-0 -- bash -c 'umask 077; IFS= read -r pw || [ -n "$pw" ]; pw=${pw//\\/\\\\}; pw=${pw//:/\\:}; printf "*:*:*:payments:%s\n" "$pw" > /tmp/psql.pgpass'
kubectl -n payment-system exec -it db-0 -- bash -c 'trap "rm -f /tmp/psql.pgpass" EXIT; PGPASSFILE=/tmp/psql.pgpass psql -U payments payments'
kubectl delete -k k8s/                                     # remove it all, INCLUDING the database volume
```

When a change adds a key, apply the new secret first: the Broker and the Settlement app
restart on their own when their secret changes, and the Settlement app may log a warning
or two if it comes up before the Broker; it retries every minute. `kubectl apply -k`
doesn't remove what's no longer in `k8s/`: delete a retired service by hand.

> **On this laptop:** Norton intercepts `kubectl`'s connection to the cluster, so run it
> inside Rancher's VM instead: `rdctl shell kubectl ...`, with paths under `/mnt/c/...`,
> e.g. `rdctl shell kubectl apply -k /mnt/c/Users/randy/RustroverProjects/payment-system/k8s`.

### On another computer, for your home network (k3s)

`k8s-lan/` is the same deployment at **https://bank.home.arpa** (`home.arpa` is reserved
for home networks), for a cluster on a Linux computer that the others browse to. It's
`k8s/` with that name, and only that name, on the Ingress (443, and the redirect from 80)
and as the Bank's `PUBLIC_URL`. Its browser certificate comes from the home network's own
CA instead of `certgen`: cert-manager asks a ClusterIssuer named `step-ca` (an ACME server
such as smallstep's step-ca) for it with an HTTP-01 challenge, and renews it
(`k8s-lan/web-certificate.yaml`). The services' own certificates are still `certgen`'s.
The images are built elsewhere and shipped in.

```bash
# On the cluster's computer (Ubuntu, say): k3s, at a pinned version
curl -sfL https://get.k3s.io | sudo INSTALL_K3S_VERSION=v1.37.3+k3s1 sh -
# Its Traefik must see each browser's own address (the sign-in limits and the audit log
# use it): k3s reads this file by itself, and applies it to every site behind Traefik
sudo tee /var/lib/rancher/k3s/server/manifests/traefik-config.yaml >/dev/null <<'YAML'
apiVersion: helm.cattle.io/v1
kind: HelmChartConfig
metadata:
  name: traefik
  namespace: kube-system
spec:
  valuesContent: |-
    service:
      spec:
        externalTrafficPolicy: Local
YAML

# From the computer that builds: the settings, keys and certificates (secrets: scp, never git)
scp -r k8s k8s-lan server:paysys/              # k8s/*.env and k8s/certs/ included
docker compose build
docker save $(docker compose config --images | grep '^paysys-' | sort -u) | ssh server sudo k3s ctr images import -
ssh server sudo k3s kubectl apply -k paysys/k8s-lan
```

On each computer that browses to it: point `bank.home.arpa` at the cluster's computer (a
hosts-file line such as `192.168.1.50 bank.home.arpa`, or an entry in your router's DNS),
and trust the home network CA's root certificate. The cluster must resolve the name too, so
the CA can fetch the challenge: e.g. a CoreDNS `hosts` entry (`coredns-custom`). After a
rebuild, ship the images again and `rollout restart` as above.

### With Docker Compose

```bash
cp .env.example .env    # then set the passwords, and paste the keys from both `keygen`s
cargo run -p settlement-app -- certgen certs   # first time only
docker compose up -d --build
docker compose exec identity service add-admin <your-name>   # first time only
```

The Bank is then at http://localhost:8000 (`BANK_PORT`), from this machine only; nothing
else has a published port. Compose gives the Broker only the public key and the
Settlement app only the private key, and keeps Postgres on a network of its own (`data`,
with no way out) that only the Broker and Identity join. The mock correspondent is alone
with the Broker and the Settlement app on `correspondent`; without `CORRESPONDENT_TOKEN`
it won't start, and payments abroad stay off.

> **Linux hosts:** `certgen` writes the keys owner-only (0600). The services run as
> user 10001, Postgres as 999, and the frontend's nginx as 101. Give them their keys
> first:
> `sudo chown 10001 certs/broker.key certs/identity.key certs/instruction-app.key certs/account-app.key certs/external-account-app.key certs/money-app.key certs/settlement-app.key && sudo chown 999 certs/db.key && sudo chown 101 certs/frontend.key`.

### A service with `cargo run`

```bash
# Broker (needs Postgres, SEAL_PUBLIC_KEY, FINGERPRINT_KEY, BINDING_KEY, SETTLEMENT_TOKEN,
# INSTRUCTION_TOKEN, ACCOUNT_TOKEN, EXTERNAL_ACCOUNT_TOKEN, MONEY_TOKEN,
# IDENTITY_PUBLIC_KEY; TLS_CERT / TLS_KEY for HTTPS). First, as the admin:
# apply the migrations and set up the broker role; then run it as that role.
DATABASE_URL='postgres://payments:PASSWORD@localhost:5432/payments?sslmode=verify-full&sslrootcert=certs/ca.crt' \
  BROKER_DB_PASSWORD=... cargo run -p broker -- migrate
DATABASE_URL='postgres://broker:BROKER_DB_PASSWORD@localhost:5432/payments?sslmode=verify-full&sslrootcert=certs/ca.crt' \
  TLS_CERT=certs/broker.crt TLS_KEY=certs/broker.key cargo run -p broker
# Identity (needs IDENTITY_SIGNING_KEY, SESSION_CHECK_TOKEN). First, as the admin: create
# its database and role; then as its own role, in its own database.
DATABASE_URL=postgres://payments:…@localhost:5432/payments IDENTITY_DB_PASSWORD=… cargo run -p identity -- migrate
DATABASE_URL=postgres://identity:…@localhost:5432/identity PORT=3006 cargo run -p identity
cargo run -p identity -- add-admin <your-name>    # same DATABASE_URL; asks for a password

# Settlement app (needs SEAL_PRIVATE_KEY, BINDING_KEY, SETTLEMENT_TOKEN; writes to OUTBOX_DIR)
BROKER_URL=https://localhost:8080 BROKER_CA=certs/ca.crt OUTBOX_DIR=./outbox PORT=3004 \
  cargo run -p settlement-app

# A component (needs its own Broker token, IDENTITY_URL and SESSION_CHECK_TOKEN)
BROKER_URL=https://localhost:8080 BROKER_CA=certs/ca.crt IDENTITY_URL=http://localhost:3006 PORT=3001 \
  cargo run -p instruction-app

# The Bank in front of them (services/bank/functions.compose.toml lists where each one is)
FUNCTIONS_FILE=my-functions.toml IDENTITY_URL=http://localhost:3006 PORT=8000 cargo run -p bank
```

> **On this laptop:** Norton's Web/Mail Shield intercepts TLS on `localhost` and re-signs
> it with its own untrusted root, so **native** processes (`cargo run`,
> `tests/regression.py` run directly) can't verify the Broker. Compose and Kubernetes
> aren't affected (their traffic stays inside Rancher's VM). Run the regression in CI or
> in a Linux container, or use plain HTTP for a quick local `cargo run`.

### Older databases

The migrations bring any older database up to date by themselves when the Broker
starts, with two settings to know about:

- **`EXISTING_DATA_OWNER`** (an Identity user name, for `broker migrate`): a database
  from before owners gives all its accounts and instructions to that person. The
  migration refuses to run without it on such a database.
- **Identity's `migrate`** copies the users the Broker used to keep (its old `users`
  table, now `retired_users`), password hashes included, so everyone keeps their
  password. The Broker can no longer read that table; an admin may drop it once Identity
  has them all.

Accounts from before the three families became `EXT-` accounts with the same number,
and the Settlement app re-seals their numbers under the new reference by itself at
start-up. External cards were closed when cards became bills, and bills from before the
directory were closed (they had no address); both keep their history.

### Upgrading Postgres

A new major version (18 -> 19) can't open the old one's data directory, so Dependabot
never proposes one: it's a pull request by hand that changes the `FROM` in
`postgres/Dockerfile` and gives `PGDATA` in `k8s/db.yaml` a new subfolder (`pgdata19`).
Once merged, on the cluster's computer, in a checkout of that commit (not
`paysys-deploy`, which would start the new version on the empty subfolder):

```bash
scripts/pg-major-upgrade.sh --check    # first: changes nothing
scripts/pg-major-upgrade.sh            # the k8s-lan overlay; or name another
```

It builds `paysys-postgres`, stops the apps, counts every table's rows, dumps everything with the new version's
`pg_dumpall` (into `/data/paysys-backups`), starts Postgres on the new version in the
empty subfolder, restores, and counts again. It starts the apps only if every count and
role matches. The old data stays beside the new in the same volume: checking out the
previous commit, rebuilding Postgres and `kubectl apply -k` goes back to it. Compose
starts a new major on a fresh volume (rename `pgdata18` in `compose.yaml`).

## Tests

```bash
cargo test --workspace         # unit tests (CI runs these, plus fmt and clippy)
python tests/regression.py     # end-to-end: about 1,900 checks, a few minutes (CI runs it too)
python tests/regression.py --only billers,web   # some areas, with what they need first
python tests/regression.py --today 2027-03-13 --only payment-dates   # as if today were that day
python tests/check_image_pins.py                # every third-party image pinned, the same everywhere
python tests/check_security_headers.py          # the same in the services, nginx and Traefik
cargo audit                    # known vulnerabilities in the crates (cargo install cargo-audit)
```

**CI** (`.github/workflows/ci.yml`) runs formatting, clippy, the build and unit tests,
checks the generated TypeScript is current, runs the frontend's type check, tests, build
and `npm audit`, `cargo audit`, and the full regression, on every change and every
Monday. After the full run it runs `payment-dates`, `cancel-change` and `book` again on a
fixed Friday, Saturday and Sunday, so the date rules are checked around a weekend
whatever day CI runs on. Release builds stop on integer overflow
(`overflow-checks = true`) rather than wrap, so an overflowing amount fails its request. `images.yml` checks the image pins and runs the Trivy scan.

The regression needs Docker, cargo and Python 3.9+ (no packages). It builds the
workspace, then starts a **throwaway** stack: its own Postgres container, every service,
and freshly generated keys. It never touches Compose or the cluster, and removes
everything when it's done. It covers every account kind and validation rule, every rail
and file format, the correspondent and payments abroad, settlement (claims, recovery,
finishing by hand, bindings and tampering), the ledger, owners and access, TLS, database
roles, the audit log, the pages' APIs, Identity, token and key rotation, migrating an old
database, and that full numbers appear in none of the database, the HTTP responses or the
logs, only in the transaction files.

**Layout.** `tests/regression.py` only runs the `tests/regression/` package:
`harness.py` (the shared state and helpers: HTTP, the stack, `boot()`), `areas/` (one
module per area, with the helpers only it uses), and `__main__.py` (`STEPS`, the areas in
order with what each needs, and `main()`). What a function reassigns, such as `SESSION`
or `WORK`, lives in `harness` and is reached from an area as `H.SESSION`, so every module
sees the current value. A check that looks for a log line uses `wait_log()`, which waits
for it, since a service writes a line a moment after what it reports.

**Running some areas.** `--only` takes area names (`owners`, `fx`, `settlement`, `book`,
`billers`, `correspondent`, `recovery`, `stuck-batches`, `idempotency`, `migration`,
`settlement-api`, `ledger`, `deposit-close`, `products`, `funding`, `payment-dates`,
`cancel-change`, `access`, `tls`, `database`, `audit`, `request-ids`, `web`, `web-fx`,
`bank`, `api`, `identity`, `interest`, `leak`, `tokens`, `rotation`, `fingerprint-recovery`; `--help`
lists them). Each area runs with the areas it needs first, and passes on its own. A PR
runs everything. A new area gets a module in `tests/regression/areas/`, an entry in
`STEPS` naming what it needs, and a place in one of the `SHARDS` (a run refuses to start
until it has one).

**In CI** the regression runs as six parallel jobs: `--shard 1`, `2` and `3` (each its own
stack; together they run every area, and each ends with `leak`, which scans what that shard
did), and the payment-date areas on a fixed Friday, Saturday and Sunday, one job each. A run ends with
`time:`, the seconds each area took, to keep the shards even.

It prints each check and exits non-zero if any fail. `--keep` keeps the logs, keys and
outbox files; `--no-build` skips the build. `--today YYYY-MM-DD` runs as if the Bank's
today were that day: it sets `PAYSYS_TODAY`, which `common::dates::today()` reads in
**debug builds only** (release builds, which the images use, never look at it). Payment
dates and windows follow it; session, quote and card-expiry clocks don't. Postgres uses port 55433
(`REGRESSION_DB_PORT`), and the services use 18181–18182 and 13100–13118.

## Where things go

| To… | Edit |
|---|---|
| Add a Broker endpoint | `services/broker/src/` (instructions: `instructions.rs`) |
| Change the database schema | add a new file in `services/broker/migrations/` (never edit an applied one) |
| Change instruction rules | `crates/common/src/instructions.rs` |
| Change account rules | `crates/common/src/accounts.rs` (Broker side: `services/broker/src/accounts.rs`) |
| Change routing number / sort code / IBAN / BIC checks | `crates/common/src/account_rules.rs` |
| Change masking | `crates/common/src/sensitive.rs` |
| Change how numbers are sealed, fingerprinted or bound | `crates/sealing/src/lib.rs`; bindings: `services/broker/src/bindings.rs` |
| Change which accounts an instruction may use, or rail limits | `services/broker/src/account_checks.rs`, `Rail` in `crates/common/src/instructions.rs` |
| Change the ledger | `services/broker/src/ledger.rs` |
| Change a transaction file format | `services/settlement-app/src/files/` (`nacha.rs`, `bacs.rs`, `sepa.rs`, `wire.rs`, `check.rs`; CSV escaping in `csv.rs`) |
| Change exchange rates, quotes or the markup | `crates/common/src/fx.rs` (arithmetic), `services/broker/src/fx.rs` (quotes) |
| Change how files reach the correspondent or results come back | `services/settlement-app/src/correspondent.rs`; the API in `crates/common/src/correspondent.rs` |
| Change the mock correspondent bank | `services/correspondent-mock/` (`files.rs` checks files, `rates.rs` the rates); deployed by `k8s/correspondent-mock.yaml` |
| Change how batches are claimed, recovered or finished | `services/broker/src/settlement.rs` (types: `crates/common/src/settlement.rs`); the app's side: `services/settlement-app/src/` (`recover.rs`, `finish.rs`, `outbox.rs`) |
| Change a page | `frontend/src/pages/`, routed in `frontend/src/App.tsx`; its data from the component's `src/api.rs` |
| Add a page | a JSON API in the component (`src/api.rs`, types with `ts-rs`), a page in `frontend/src/pages/` routed in `App.tsx`, and its path in `[web] pages` in both functions files |
| Change the payment / transfer / disbursement / bill payment rules and words (all at once) | `crates/common/src/instruction_pages.rs`, `instruction_api.rs` |
| Change one app's wording or which families its pickers offer | the `PAGES` settings in its `src/main.rs` |
| Change the My bills or Billers pages' data | `services/instruction-app/src/` (`bill_api.rs`, `bills.rs`) |
| Change a Bank home-page card, or add or move a function | `k8s/bank/functions.toml` and `services/bank/functions.compose.toml` (cards show in the file's order); the component's `AppInfo.base` |
| Change the Bank's routing number or card BIN | `crates/common/src/bank_identity.rs` (settings `BANK_ROUTING_NUMBER`, `BANK_CARD_BIN`) |
| Change Money's overview numbers | `services/money-app/src/hub.rs`; they come from `services/broker/src/summary.rs` |
| Change a type the Broker returns, or call a new endpoint from the apps | `crates/common/src/broker.rs` (`BrokerClient`) |
| Change the shared layout or styles | `frontend/src/` (`Layout.tsx`, `style.css`); sign-in and error pages: `crates/common/src/html.rs` |
| Change how amounts are typed or shown | `crates/common/src/money.rs` |
| Change the Bank's routing or proxying | `services/bank/src/` (`functions.rs`, `proxy.rs`, `pages.rs`) |
| Change how components check sessions | `crates/common/src/session.rs`, `require_session` in `crates/common/src/webapp.rs` |
| Change sign-in, sessions or users | `services/identity/src/` (`sessions.rs`, `web.rs`, `api.rs`, `users.rs`); its schema: `services/identity/migrations/` |
| Change the identity token | `crates/common/src/identity_token.rs` |
| Change Kubernetes settings | `k8s/` |
| Add an end-to-end check | `tests/regression/areas/<area>.py` (one module per area; `check(name, condition)`); a new area also goes in `STEPS` in `tests/regression/__main__.py` |

## Endpoints

### Broker (internal, port 8080)

Token: **instruction** = `INSTRUCTION_TOKEN`, **account** = `ACCOUNT_TOKEN`,
**external** = `EXTERNAL_ACCOUNT_TOKEN`, **money** = `MONEY_TOKEN`,
**settlement** = `SETTLEMENT_TOKEN`, **any** = any of those five, **none** = open.
Without the right one: 401 (none or unknown) or 403 (another app's token). Every account and
instruction call also needs the person's identity token.

| Method | Path | Token | What |
|---|---|---|---|
| GET | `/health`, `/health/db` | none | Process is up; 200 if the database answers, 503 if not |
| GET | `/status` | any | Broker identity plus a live database check |
| POST | `/v1/{type}` | instruction | Create one (`payments`, `transfers`, `disbursements` or `bill-payments`; no `kind` in the body; `fx_quote_id` abroad), or at `instructions` a payment or transfer, whichever it is; 201 (a book transfer comes back `completed`) |
| GET | `/v1/{type}` | instruction | That type, newest first (`instructions`: payments and transfers). `?status=`, `?limit=` (1–200, default 50) |
| GET | `/v1/{type}/{id}` | instruction | Fetch one; 404 if it's another type |
| POST | `/v1/{type}/{id}/cancel` | instruction | Cancel a pending one before its window opens (409 after); 403 for a user who didn't submit it |
| POST | `/v1/{type}/{id}/change` | instruction | `{amount_minor?, payment_date?}`: change it in place before its window opens (409 after); 403 for a user who didn't submit it, or whose accounts it uses aren't all theirs now |
| GET | `/v1/transactions`, `/v1/transactions/{id}` | instruction, settlement | Every type, newest first (`?kind=`, `?status=`, `?limit=`); one, whatever its type |
| POST | `/v1/transactions/{id}/result` | settlement | `{"status": "completed" \| "failed"}` for a `submitted` one. ACH and check: a named admin; abroad: the app's poller only |
| POST | `/v1/fx/quotes` | instruction | Quote a payment abroad; 201, 503 if the correspondent can't be reached |
| POST | `/v1/bank-accounts` | account | Open one of the Bank's accounts; 201 |
| POST | `/v1/external-accounts` | external | Open an account at another bank; 201, or 409 if it's already open |
| POST | `/v1/billing-accounts` | instruction | Open a bill; 201, or 409 if it's already open |
| GET | `/v1/bank-accounts`, `/v1/bank-accounts/{id}` | account; instruction may read | That family, newest first (`?status=`, `?limit=`); one (ids are per family). Account Management may also use the subpaths below |
| GET | `/v1/external-accounts`, `/v1/external-accounts/{id}` | external; instruction may read | Outside accounts, newest first; one |
| GET | `/v1/billing-accounts`, `/v1/billing-accounts/{id}` | instruction | Bills, newest first; one |
| PATCH | `/v1/bank-accounts/{id}` | account | `{"status": "active" \| "frozen" \| "closed"}`; admins only |
| PATCH | `/v1/external-accounts/{id}` | external | `{"status": "active" \| "frozen" \| "closed"}`; admins only |
| PATCH | `/v1/billing-accounts/{id}` | instruction | `{"status": "active" \| "frozen" \| "closed"}`; admins only |
| POST | `/v1/bank-accounts/{id}/reactivate` | account | Wake a dormant deposit: its owner or an admin; 409 if it isn't dormant |
| GET | `/v1/bank-accounts/{id}/certificate` | account | A CD: what closing it now would pay (balance, interest to date, penalty, payout); its owner or an admin |
| PUT | `/v1/bank-accounts/{id}/certificate` | account | `{"at_maturity": "renew" \| "pay_out", "pay_out_to"?}`: what happens when it matures |
| POST | `/v1/bank-accounts/{id}/certificate/close` | account | `{"pay_to"}`: close it early into one of its owner's checking or savings accounts |
| GET | `/v1/notices` | account | The signed-in person's own notices, newest first, and how many are unread (`?limit=`, at most 100); 403 with no person |
| GET | `/v1/notices/unread` | account | How many of their notices are unread |
| POST | `/v1/notices/read` | account | `{"up_to": id}`: theirs up to that one are read; the unread count after |
| PUT | `/v1/bank-accounts/{id}/owner` | account | `{"owner": "alice"}`; admins only; 409 if they already have it open, or while someone else has a payment pending on it |
| PUT | `/v1/external-accounts/{id}/owner` | external | `{"owner": "alice"}`; admins only |
| PUT | `/v1/billing-accounts/{id}/owner` | instruction | `{"owner": "alice"}`; admins only |
| GET | `/v1/accounts` | instruction (any `family`); account only `?family=bank`; external only `?family=external` | Newest first (`?family=`, `?status=`, `?limit=`). Omitting `family` lists every family, and only the instruction apps may |
| POST | `/v1/bank-accounts/{id}/deposits` | account | `{"amount_minor", "memo"}`: a cash deposit; admins only |
| POST | `/v1/bank-accounts/{id}/charges` | account | `{"amount_minor", "merchant"}`: a card purchase, up to its limit; admins only |
| GET | `/v1/bank-accounts/{id}/ledger` | account | Its statement, newest first, each line with the balance after (`?limit=`) |
| GET | `/v1/bank-accounts/{id}/interest` | account | A deposit's interest earned and not yet paid, with the days it covers |
| GET | `/v1/deposit-days` | account | The closed days, newest first, with month ends' interest and fees (admins; `?limit=`, 1-366) |
| POST | `/v1/deposit-days/close` | account | Close the days waiting now, rather than at the next look (admins) |
| GET | `/v1/billers?q=` | instruction | Up to 20 active billers whose name contains `q`; `?mine=true` the asker's private ones; admins: `?review=true`, or no `q` for the whole directory (`?status=`) |
| GET | `/v1/billers/{id}` | instruction | One biller; bank details, `added_by` and `duplicate_of` for admins only |
| POST | `/v1/billers` | instruction | `{"name", "category", "address"}`, plus `"bank"` (admins); 201, or 409 if it's listed |
| PATCH | `/v1/billers/{id}` | instruction | Any of `name`, `category`, `address`, `bank`, `status`; admins only |
| POST | `/v1/billers/{id}/merge` | instruction | `{"into"}`: a private biller into a shared one; admins only |
| GET | `/audit` | money | Recent audit rows (`?actor=`, `?limit=`): a user's own, an admin's everyone's |
| GET | `/summary` | account, money | Counts of instructions and accounts, completed volume per kind and currency, files written; for the hub and home page |
| GET | `/settlement` | settlement | Pending per rail and the latest batches |
| POST | `/settlement/batches` | settlement | `{"rail", "outbox"}`: claim pending instructions (an admin); returns them with sealed numbers and bindings |
| GET | `/settlement/batches/{id}` | settlement | One batch and its entries, parties masked |
| POST | `/settlement/batches/{id}/written` | settlement | `{"file_name", "file_sha256", "outbox"}` |
| POST | `/settlement/batches/{id}/release` | settlement | `{"error", "outbox"}`: its instructions go back to pending |
| POST | `/settlement/batches/{id}/finish` | settlement | Finish a stuck batch by hand (a named admin, with a reason) |
| GET | `/settlement/nostro?since=` | settlement | The ledger's nostro movements, for the reconciliation |
| GET, POST | `/settlement/reseal` | settlement | Numbers still sealed under an old reference; swap in the new seals, all or none |
| GET, POST | `/settlement/rotation` | settlement | What a key rotation still has to move; swap in the new seals and fingerprints |

### The Bank (https://bank.localhost)

| Method | Path | What |
|---|---|---|
| GET | a path in `[web] pages` | The frontend's page shell (after the session check); `/` is the home page |
| GET | `/api/shell`, `/api/home` | Who you are, and a card per function for your role, with its health and numbers |
| GET | `/static/style.css` | The stylesheet, for sign-in and the error pages (open) |
| any | everything else | Passed to the function with the longest matching `prefix`; 404 if none |
| GET | `/health` | Process is up (open) |

Settings: `FUNCTIONS_FILE` (the list), `PUBLIC_URL` (where old hosts such as
`money.localhost` are sent), `BEHIND_PROXY`, `IDENTITY_URL`, `SESSION_CHECK_TOKEN`,
`BROKER_CA`, `TLS_CERT` / `TLS_KEY`. Old paths (`/money/payments`, `/money/instructions`)
are sent to `/money/transfers` (308).

### Identity (https://bank.localhost/identity)

| Method | Path | Who | What |
|---|---|---|---|
| GET / POST | `/identity/sign-in` | anyone | Name and password; `?return=<path>` says where to go after. Always goes on to the code |
| GET / POST | `/identity/sign-in/code` | a waiting sign-in | `code`: the app's, a recovery code or a setup code. Sets `__Host-session` |
| GET / POST | `/identity/setup` | after a setup code | The QR code; the app's first `code` finishes it and shows the recovery codes |
| POST | `/identity/sign-out` | anyone | End this browser's session, clear the cookie |
| GET | `/identity/api/account` | signed in | Who you are, your sessions |
| POST | `/identity/api/account/password` | signed in | `{current_password, new_password, confirm_password}`: other sessions end |
| POST | `/identity/api/account/recovery-codes` | signed in | `{code}` from your app: 10 new recovery codes, the old ones gone |
| POST | `/identity/api/account/sessions/{id}/end` | signed in | End one of your other sessions (404 if it isn't yours, or is over) |
| POST | `/identity/api/account/sign-out-everywhere` | signed in | End all of yours |
| GET / POST | `/identity/api/users` | admins | List; add someone (`{name, role, password, confirm_password}`) |
| POST | `/identity/api/users/{id}` | admins | `{to}`: `admin`, `user`, `disable` or `enable` |
| POST | `/identity/api/users/{id}/password` | admins | Set their password; their sessions end |
| POST | `/identity/api/users/{id}/setup-code` | admins | Not for yourself or a test account: reset their app, a new setup code; their sessions end |
| POST | `/internal/sessions/validate` | `SESSION_CHECK_TOKEN` | `{"session"}` → 200 `{user, role, expires_at, token}` or 401 (not routed by the Bank) |
| GET | `/health`, `/health/db` | none | Process / database |

### The components

Each answers a JSON API under its own path on the Bank, at `{base}/api` (so Funds
Transfer's list is `/money/transfers/api/transfers`). Every API path needs a session
(401 `{"error": "sign_in"}` without one); a write must be JSON (415 otherwise) from the
Bank's own pages (403 otherwise); a refusal is a 400 whose `message` says why.

**Every component**

| Method | Path | What |
|---|---|---|
| GET | `/api/app` | Its header: name, links, theme |
| GET | `/api/connectivity` | Component → Broker → database, every hop (its Connectivity page); hosts, versions, timings and errors are null unless you're an admin |
| GET | `/status` | The same check as JSON, in full (admins; 403 otherwise) |
| GET | `/health` | Process is up (open; at the root, not under the path) |

**Funds Transfer** (`/money/transfers`), **Disbursements** (`/money/disbursements`) and
**Bill Payment** (`/money/bill-payments`): the same API, `{kind}` being `transfers`,
`disbursements` or `bill-payments`.

| Method | Path | What |
|---|---|---|
| GET | `/api/{kind}?status=` | The list, the pickers and the page's words |
| POST | `/api/{kind}` | Create one (`{amount, currency, debtor_account, creditor_account, reference, idempotency_key}`). `idempotency_key` is required (16 to 64 letters, digits, `-` or `_`); the same key again returns the instruction already made, and a request without one is refused. A payee abroad answers with a quote to confirm |
| POST | `/api/{kind}/confirm` | Pay abroad at a quote |
| POST | `/api/{kind}/{id}/cancel` | Cancel a pending one, before it's sent |
| POST | `/api/{kind}/{id}/change` | A new amount or date (`{amount, payment_date}`), before it's sent |

Creating or confirming one is limited to 5 a minute for a sign-in and 30 a minute from
one address. The next one is refused (429) until that minute has passed. Cancelling or
changing one is not limited. The address is the one the Bank puts in `X-Forwarded-For`.
If every browser shares one cluster address, the per-address limit is shared too; the
per-sign-in limit still applies. The count is kept in memory on that app, so a restart
forgets it.

**Bill Payment's My bills and Billers**

| Method | Path | What |
|---|---|---|
| GET / POST | `/api/bills` | My bills (admins: everyone's, grouped by owner); add one (`{biller_id, nickname, customer_number, owner}`) |
| POST | `/api/bills/{id}/status`, `/api/bills/{id}/owner` | Freeze / unfreeze / close a bill; give it to someone else (admins) |
| GET | `/api/billers?q=`, `/api/billers/{id}` | Search the directory, to add a bill; one biller. A shared biller is visible to every signed-in customer. A private one is visible only to whoever added it, and to admins; anyone else gets 404 |
| GET | `/api/directory?q=&status=` | The Billers page: your billers waiting for review; admins all of it (`status=review`), bank details masked |
| POST | `/api/billers` | Add a biller (private; with bank details, admins: shared) |
| POST | `/api/billers/{id}`, `/clear`, `/merge` | Correct or retire a biller; clear it for electronic payment; merge it into shared biller `into` (admins) |

**Money** (`/money`)

| Method | Path | What |
|---|---|---|
| GET | `/api/overview` | A card per component, with its health and numbers |
| GET | `/api/activity?actor=` | Recent changes, with who made them |
| GET | `/api/ledger?as_of=` | The trial balance, in debits and credits, a block per currency |
| GET | `/api/ledger/lines?account=&from=&to=&before=` | A GL account's lines, newest first |
| GET | `/api/ledger/customers?kind=&as_of=` | The customer deposits or cards behind a row |
| GET | `/api/notices` | The signed-in person's notices, newest first (at most 100), and the unread count |
| POST | `/api/notices/read` | `{up_to}`: what the Notices page showed is read |
| GET | `/api/notices/unread` | The unread count, for every page's header |
| GET | `/summary.json` | The Bank's home-page numbers |

Settings: `INSTRUCTIONS_URL` / `DISBURSEMENTS_URL` / `BILL_PAYMENTS_URL` / `ACCOUNTS_URL` /
`EXTERNAL_ACCOUNTS_URL` / `SETTLEMENT_URL` (links; paths on the Bank by default) and
`INSTRUCTIONS_INTERNAL_URL` etc. (where it checks `/health`); the defaults suit
Kubernetes.

**Account Management** (`/accounts`)

| Method | Path | What |
|---|---|---|
| GET / POST | `/api/accounts` | The Bank's own accounts (admins: everyone's, grouped by owner) with the products offered; open a deposit or issue a card (`{kind, name, account_type, product_id, opening_source, opening_amount, credit_limit, owner}`) |
| GET | `/api/accounts/{id}` | One account's statement (a deposit's product and terms too, and its interest earned and not yet paid) |
| POST | `/api/accounts/{id}/status`, `/owner` | Freeze / unfreeze / close; give it to someone else (admins) |
| POST | `/api/accounts/{id}/deposit`, `/charge` | `{amount, text}`: a cash deposit or a card charge (admins) |
| POST | `/api/accounts/{id}/product` | `{version_id}`: move a deposit to other terms (admins) |
| GET | `/api/accounts/{id}/certificate` | A CD: what closing it now would pay |
| POST | `/api/accounts/{id}/certificate` | `{at_maturity, pay_out_to}`: renew or pay out at maturity |
| POST | `/api/accounts/{id}/certificate/close` | `{pay_to}`: close it early |
| GET / POST | `/api/products` | The deposit products (`?status=`; admins: retired ones, every version and its open accounts); add one (`{name, kind, apy, monthly_fee, fee_waiver, min_opening, overdraft, withdrawals}`, as typed: admins) |
| POST | `/api/products/{id}/versions`, `/status` | New terms (a new version), or `{status}`: retire / offer again (admins) |
| GET | `/api/days` | The closed days, newest first, with each month end's interest and fees (`?limit=`, default 62; admins) |
| POST | `/api/days/close` | Close the days missed, now: `Done` says which (admins) |
| GET | `/summary.json` | The Bank's home-page numbers |

**External accounts** (`/accounts/external`)

| Method | Path | What |
|---|---|---|
| GET / POST | `/api/accounts` | Outside accounts, masked (admins: everyone's); open one (`us_bank`, `uk_bank`, `eu_bank` or `other_bank`) |
| POST | `/api/accounts/{id}/status`, `/owner` | Freeze / unfreeze / close; give it to someone else (admins) |

**Settlement** (`/money/settlement`; admins only)

| Method | Path | What |
|---|---|---|
| GET | `/api/overview` | Pending per rail, instructions awaiting the bank, the latest batches, key status, the nostro check |
| POST | `/api/files` | `{rail}`: write that rail's file |
| POST | `/api/results/{id}` | `{status}`: `completed` or `failed`, for a check or ACH entry |
| GET | `/api/batches/{id}` | One batch: rail, status, file name and SHA-256, totals, and every entry (parties masked) |
| POST | `/api/batches/{id}/finish` | Finish a stuck batch by hand, with a reason |
