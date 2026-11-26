# Payment System

A Payment Broker in front of a Postgres database, used by four web apps, with a hub page
(**Money**, http://money.localhost) that links them all:

```
                 ┌────────────────┐
  browser ──────▶│ Payment app    │──┐
                 ├────────────────┤  │
  browser ──────▶│ Transfer app   │──┤     ┌────────────────┐     ┌──────────┐
                 ├────────────────┤  ├────▶│ Payment Broker │────▶│ Postgres │
  browser ──────▶│ Account app    │──┤     └────────────────┘     └──────────┘
                 ├────────────────┤  │       internal API          internal
  browser ──────▶│ Settlement app │──┘
                 └───────┬────────┘
                         └──▶ outbox: NACHA / Bacs / SEPA / card files for the banks
```

| Service | Folder | Role |
|---|---|---|
| `broker` | `services/broker/` | JSON API. The only service that talks to the database. Manages payment instructions (payments, transfers, disbursements) and accounts. |
| `payment-app` | `services/payment-app/` | Web interface for payments. |
| `transfer-app` | `services/transfer-app/` | Web interface for transfers. |
| `account-app` | `services/account-app/` | Web interface for accounts. |
| `settlement-app` | `services/settlement-app/` | Writes the transaction files sent to the banks. The only holder of the private key. |
| `money-app` | `services/money-app/` | **Money**, the hub: links every component with its live status and headline numbers. |
| `common` | `crates/common/` | Shared code: server setup, the Broker client and its API types, account rules, and the web app shell. |
| `sealing` | `crates/sealing/` | Encrypts ("seals") account numbers to a public key and opens them with the private key. |

All of it is Rust (axum, sqlx, askama) in one Cargo workspace.

**Start at Money** (http://money.localhost). It has a card for Payments, Transfers,
Accounts and Settlement, each with an up/down indicator, headline numbers (instruction
counts and completed volume per currency, account counts by status, or files written) and
a link to open it, plus the Broker and database status. Every app's "Payment System" header link leads back to it. If
the Broker is down the hub still loads, just without numbers.

**Current stage:** the Broker stores accounts (US, UK and EU bank accounts and test cards,
with their numbers encrypted) and payment instructions. The **Accounts** app opens them and
freezes, unfreezes or closes them. The **Payments** and **Transfers** apps create
instructions between accounts picked from a list; both are the same shared page
(`crates/common/src/instruction_pages.rs`) set up for their kind. The **Settlement** app
writes each rail's transaction file (NACHA, Bacs, SEPA, card batch) to its outbox; then
Complete / Fail in Payments or Transfers record the bank's answer.

Every app has a **Connectivity** page (`/connectivity`, linked in the header): the full path
(app → Broker → database), checked live, hop by hop, with pod names, versions and timings
(also as JSON at `/status`).

## Payment instructions

Every instruction moves money from a **debtor** account (money comes from) to a
**creditor** account (money goes to). `kind` says what it is:

| Kind | Example |
|---|---|
| `payment` | A customer paying a merchant |
| `transfer` | Moving money between two accounts |
| `disbursement` | Paying money out: refunds, payroll, loan payouts |

- **Amounts** are whole numbers of the currency's minor unit (`amount_minor: 12550` with
  `currency: "USD"` is $125.50), so there's no floating-point rounding.
- **Status:**

  ```
  pending ──(Settlement writes its file)──▶ submitted ──(bank's answer)──▶ completed / failed
     └──▶ cancelled   (only before its file is written)
  ```

  Only the Settlement app makes an instruction `submitted`. Complete / Fail are only
  accepted once its file is in the outbox. Final instructions can't change (409 Conflict).
- **Rail:** decided by the two accounts when the instruction is created: US↔US is
  **ACH**, UK↔UK **Bacs**, EU↔EU **SEPA**, and anything with a card on either side
  **Card**. There are no cross-border bank payments. Each rail has a maximum amount (ACH
  $99,999,999.99, Bacs £20m, SEPA €999,999,999.99).
- **No delete.** Financial records are cancelled, never removed.
- **Accounts are checked.** Both accounts must exist and be `active`; bank accounts must
  hold the instruction's currency (cards take any); cards mustn't have expired. This is
  checked when the instruction is created (400 otherwise) and again when its file is
  written: an instruction whose account was frozen or closed in between is left out and
  stays pending. The check runs in the same transaction as the change, with the accounts
  locked. Foreign keys back this up. Rules: `services/broker/src/account_checks.rs`.
- Rules live in `crates/common/src/instructions.rs` (shared with the web apps); the
  database has matching CHECK constraints as a backstop.
- The table is created by `services/broker/migrations/`, applied automatically when the
  Broker starts.

```bash
# Create
curl -X POST localhost:8080/instructions -H 'content-type: application/json' -d '{
  "kind": "payment", "amount_minor": 12550, "currency": "USD",
  "debtor_account": "ACC-00001001", "creditor_account": "ACC-00001002", "reference": "Invoice 42"
}'
# List (newest first; all filters optional)
curl 'localhost:8080/instructions?kind=payment&status=pending&limit=20'
# Once Settlement has written its file: record the bank's answer
curl -X PATCH localhost:8080/instructions/1 -H 'content-type: application/json' -d '{"status": "completed"}'
```

Errors are always JSON: `{"error": "..."}` with 400 (invalid input), 401 (settlement
endpoints without the token), 404, 409 (not allowed in its current state) or 503 (database
unavailable).

## Accounts

Every account has an **account reference** the Broker assigns (`ACC-00001001`). Every app,
URL, log line and instruction uses it; the account's own number is never used to refer to
it. References are unique but can have gaps (a refused open still uses one up).

| Kind | Encrypted, shown masked | Plain, shown in full | Checks | Currency |
|---|---|---|---|---|
| `us_bank` | account number (4–17 digits) | routing number and its bank, checking/savings | ABA checksum; in the [routing directory](#routing-directory) once it's loaded | USD |
| `uk_bank` | account number (8 digits) | sort code | format | GBP |
| `eu_bank` | IBAN | BIC (optional), country | length per SEPA country, mod-97 | EUR |
| `card` | card number | brand, expiry | Luhn, **published test cards only**, not expired | any |

- **Numbers are sealed.** When an account is opened, the Broker validates the number,
  encrypts it to the Settlement app's public key (HPKE: X25519, HKDF-SHA256,
  ChaCha20-Poly1305; see `crates/sealing`), and stores only that, a masked copy and a
  keyed fingerprint. **The Broker can't decrypt it:** only the Settlement app has the
  private key, and it decrypts only in memory, to write transaction files. A sealed number
  is bound to its account reference, so it can't be copied onto another account.
- **Masked everywhere:** all but the last 4 characters are X (`XXXXX6789`,
  `XXXX XXXX XXXX 4242`). API responses, pages and logs never carry a full number. A
  rejected Accounts form is shown again without the number.
- **No duplicates:** the same bank account or card can't be open twice (409, naming the
  open one), found through an HMAC fingerprint, since the encrypted values can't be compared.
- **Test cards only:** any card number not on the published test list
  (`crates/common/src/account_rules.rs`) is refused, even if it's valid. CVVs are never
  taken or stored.
- **Status:** `active` ⇄ `frozen`, and either can become `closed`, which is final. Other
  moves are refused with 409. No delete: accounts are closed, never removed.
- Rules live in `crates/common/src/accounts.rs` and `account_rules.rs`; the table is created
  by the migrations in `services/broker/migrations/`.

```bash
curl -X POST localhost:8080/accounts -H 'content-type: application/json' -d '{"name": "Jane Doe",
  "details": {"kind": "us_bank", "routing_number": "021000021", "account_number": "123456789", "account_type": "checking"}}'
# Other kinds' details:
#   {"kind": "uk_bank", "sort_code": "12-34-56", "account_number": "31415926"}
#   {"kind": "eu_bank", "iban": "DE89 3704 0044 0532 0130 00", "bic": "COBADEFFXXX"}
#   {"kind": "card", "card_number": "4242 4242 4242 4242", "exp_month": 12, "exp_year": 2030}  (+ "currency")
curl 'localhost:8080/accounts?status=active'
curl -X PATCH localhost:8080/accounts/1 -H 'content-type: application/json' -d '{"status": "frozen"}'
```

### Routing directory

US routing numbers are checked against the Federal Reserve's **FedACH Participant
directory**, kept in the `routing_directory` table. It isn't in this repository (the
Federal Reserve Banks publish it under their own terms of use) and starts empty. To load
it, download the fixed-width text file (`FedACHdir.txt`) from the E-Payments Routing
Directory at frbservices.org, then upload it on the Accounts app's **Routing directory**
page (http://accounts.localhost/routing), or:

```bash
curl -X PUT localhost:8080/routing-directory --data-binary @FedACHdir.txt
curl localhost:8080/routing-directory              # {"entries", "loaded_at", "latest_change"}
curl localhost:8080/routing-directory/021000021    # one routing number's bank, or 404
```

- **Empty:** routing numbers are only checked for their check digit, and accounts have no
  bank name (`details.bank_name` is `null`).
- **Loaded:** a new US account's routing number must be listed (400 otherwise), and one
  the Federal Reserve has replaced is refused with its successor named. The account stores
  the bank's name (`details.bank_name`), shown on the Accounts page.
- **Each load replaces the whole directory**, in one transaction: a file with any bad line
  (wrong length, bad check digit, duplicate, JSON instead of text) is refused with its
  line number and nothing changes. It then refreshes the bank name of every US account
  whose routing number is listed; accounts whose number dropped out keep theirs and stay
  open. Reload it now and then; the Federal Reserve updates it every business day.
- Parsing and the file layout: `crates/common/src/routing_directory.rs`; Broker side:
  `services/broker/src/routing_directory.rs`.

## Settlement (transaction files)

The Settlement app (http://settlement.localhost) shows how many instructions are pending
on each rail. **Write … file** then:

1. claims them from the Broker, which re-checks their accounts and moves them to
   `submitted` in a new batch (instructions that fail the check stay pending);
2. decrypts each party's number with the private key, in memory;
3. writes the file to the outbox (`$OUTBOX_DIR/<rail>/`, owner-only, written atomically);
4. reports the file name and SHA-256 to the Broker, or releases the batch (its
   instructions go back to pending) if anything failed.

| Rail | File | Notes |
|---|---|---|
| ACH | NACHA, 94-character records in blocks of 10 | a debit entry for the debtor and a credit for the creditor; PPD; entry hash and control totals |
| Bacs | Bacs Standard 18, 100-character records | debit (17) / credit (99) plus contra records; **header/trailer labels are simplified**, so check them against a bureau's spec before real use |
| SEPA | ISO 20022 `pain.001.001.09` XML | one credit transfer per instruction; SEPA character set |
| Card | CSV batch | both sides per row: card `charge` / `credit`, bank `debit` / `credit` |

The page shows batches, counts, totals and file hashes, never file contents. Our own
details at each scheme come from `ORIGINATOR_NAME`, `ACH_ODFI_ROUTING`, `ACH_ODFI_NAME`,
`ACH_COMPANY_ID`, `BACS_SUN`, `BACS_SORT_CODE` and `BACS_ACCOUNT` (test defaults in
`services/settlement-app/src/main.rs`).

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
| `SETTLEMENT_TOKEN` | both | guards the Broker's `/settlement` endpoints |

If the keys don't match, the Settlement page says so and won't write files. Losing the
private key means the stored numbers can't be decrypted again: keep a copy safe.

## Run on Kubernetes (Rancher Desktop)

```bash
cp k8s/secrets.env.example k8s/secrets.env   # first time only; then set a password
# First time only: generate keys and split them between the two files (see Keys above)
cargo run -p settlement-app -- keygen
cp k8s/broker-keys.env.example k8s/broker-keys.env          # paste the Broker section
cp k8s/settlement-keys.env.example k8s/settlement-keys.env  # paste the Settlement section
docker compose build                         # the cluster uses these locally built images
kubectl apply -k k8s/                        # create / update everything
kubectl -n payment-system get pods           # all seven should be Running
```

> **Upgrading an existing cluster:** the migration that adds bank and card accounts
> **deletes all existing accounts and instructions** and starts again (they had no bank
> details). It runs when the new Broker starts.

Then open:

- http://money.localhost (the hub)
- http://payments.localhost
- http://transfers.localhost
- http://accounts.localhost
- http://settlement.localhost

`*.localhost` always points at your own machine, so there's nothing to add to the hosts
file. The Broker and database have no Ingress: they're reachable only inside the cluster.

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

## Run with Docker Compose (no Kubernetes)

```bash
cp .env.example .env    # then set a password, and paste the keys from `keygen`
docker compose up -d --build
```

The apps are then at http://localhost:8000 (Money hub), :8001 (payments), :8002 (transfers),
:8003 (accounts) and :8004 (settlement). Compose gives the Broker only the public key and the
Settlement app only the private key.

## Run a service with `cargo run`

```bash
# Broker (needs a reachable Postgres, and SEAL_PUBLIC_KEY, FINGERPRINT_KEY, SETTLEMENT_TOKEN)
DATABASE_URL=postgres://payments:PASSWORD@localhost:5432/payments cargo run -p broker

# Settlement app (needs SEAL_PRIVATE_KEY and SETTLEMENT_TOKEN; writes to OUTBOX_DIR)
OUTBOX_DIR=./outbox PORT=3004 cargo run -p settlement-app

# A web app (Broker defaults to http://localhost:8080)
PORT=3001 cargo run -p payment-app
```

## Tests

```bash
cargo test --workspace         # unit tests (CI runs these, plus fmt and clippy)
python tests/regression.py     # end-to-end regression: about 260 checks, a few minutes (CI runs it too)
```

The regression test needs Docker, cargo and Python 3.9+ (no packages). It builds the
workspace, then starts a **throwaway** stack: its own Postgres container, every service,
and freshly generated keys. It never touches Compose or the cluster, and removes everything
when it's done. It covers:

- opening every account kind, and every validation rule and duplicate case;
- the routing directory: opening US accounts before and after it's loaded, refused files,
  lookups, replaced and unlisted routing numbers, bank names, and the upload page (made-up
  test banks, not real directory data);
- every rail, the rails' limits, and every instruction and account status change;
- the Settlement API (token, batch rules, concurrent claims) and each file format's
  structure and totals;
- skipped (frozen) accounts, a sealed number moved to another account, and a Settlement
  app with the wrong private key;
- the web pages and the hub;
- that full numbers appear in none of the database, the HTTP responses or the logs; only in
  the transaction files.

It prints each check and exits non-zero if any fail. `--keep` keeps the logs, keys and
outbox files for a look afterwards; `--no-build` skips the build. Postgres uses port 55433
(`REGRESSION_DB_PORT` to change it), and the services use 18181 and 13100–13105.

## Where things go

| To… | Edit |
|---|---|
| Add a Broker endpoint | `services/broker/src/` (instructions: `instructions.rs`) |
| Change the database schema | add a new file in `services/broker/migrations/` (never edit an applied one) |
| Change instruction rules | `crates/common/src/instructions.rs` |
| Change account rules | `crates/common/src/accounts.rs` (Broker side: `services/broker/src/accounts.rs`) |
| Change routing number / sort code / IBAN / BIC / card checks, or the test-card list | `crates/common/src/account_rules.rs` |
| Change masking | `crates/common/src/sensitive.rs` |
| Change how numbers are encrypted | `crates/sealing/src/lib.rs` |
| Change which accounts an instruction may use, or rail limits | `services/broker/src/account_checks.rs`, `Rail` in `crates/common/src/instructions.rs` |
| Change a transaction file format | `services/settlement-app/src/files/` (`nacha.rs`, `bacs.rs`, `sepa.rs`, `card.rs`) |
| Change how batches are claimed | `services/broker/src/settlement.rs` (types: `crates/common/src/settlement.rs`) |
| Change the Accounts page | `services/account-app/src/pages.rs`, `services/account-app/templates/accounts.html` |
| Change the routing directory (file parsing, the check on opening, its page) | `crates/common/src/routing_directory.rs`, `services/broker/src/routing_directory.rs`, `services/account-app/src/routing.rs` + `templates/routing.html` |
| Change the hub | `services/money-app/src/hub.rs`, `services/money-app/templates/hub.html`; its numbers come from `services/broker/src/summary.rs` |
| Change a type the Broker returns | `crates/common/src/broker.rs` (shared by the Broker and the apps) |
| Call a new Broker endpoint from the apps | `crates/common/src/broker.rs` (`BrokerClient`) |
| Change the shared layout, connectivity or error pages, or styles | `crates/common/templates/`, `crates/common/static/style.css` |
| Change how amounts are typed or shown | `crates/common/src/money.rs` |
| Change the payment / transfer pages (both at once) | `crates/common/src/instruction_pages.rs`, `crates/common/templates/instructions.html` |
| Change one app's wording (labels, placeholders) | the `PAGES` settings in its `src/main.rs` |
| Give an app pages of its own | add `src/pages.rs` + `templates/` and pass the routes to `webapp::run`. To extend the shared `base.html`, add an `askama.toml` with `[general] dirs = ["templates", "../../crates/common/templates"]` |
| Change Kubernetes settings | `k8s/` |
| Add an end-to-end check | `tests/regression.py` (one function per area; `check(name, condition)`) |

## Endpoints

**Broker** (internal, port 8080)

| Method | Path | What |
|---|---|---|
| GET | `/health` | Process is up (liveness and readiness probes) |
| GET | `/health/db` | 200 if the database answers, 503 if not |
| GET | `/status` | Broker identity plus a live database check (JSON; always 200) |
| POST | `/instructions` | Create an instruction (body above); 201 |
| GET | `/instructions` | List, newest first. Optional `?kind=`, `?status=`, `?limit=` (1–200, default 50) |
| GET | `/instructions/{id}` | Fetch one |
| PATCH | `/instructions/{id}` | `{"status": "cancelled"}` from `pending`; `"completed"` / `"failed"` from `submitted` |
| POST | `/accounts` | Open an account `{"name", "currency", "details": {"kind", …}}`; 201, or 409 if it's already open |
| GET | `/accounts` | List, newest first. Optional `?status=`, `?limit=` (1–200, default 50) |
| GET | `/accounts/{id}` | Fetch one |
| PATCH | `/accounts/{id}` | `{"status": "active" \| "frozen" \| "closed"}`; follows the lifecycle above |
| GET | `/routing-directory` | How many routing numbers are loaded, when, and the file's latest change date |
| PUT | `/routing-directory` | Replace the directory with a FedACH directory file (the raw file as the body, up to 32 MB) |
| GET | `/routing-directory/{routing_number}` | One routing number's bank; 404 if it isn't listed |
| GET | `/summary` | Counts of instructions (by kind and status) and accounts (by status), completed volume per kind and currency, and files written; used by the hub |
| GET | `/settlement` | Pending per rail and the latest batches. **All `/settlement` endpoints need `Authorization: Bearer $SETTLEMENT_TOKEN`** (401 otherwise) |
| POST | `/settlement/batches` | `{"rail": "ach"}`: claim pending instructions; returns them with sealed numbers |
| POST | `/settlement/batches/{id}/written` | `{"file_name", "file_sha256"}` |
| POST | `/settlement/batches/{id}/release` | `{"error"}`: its instructions go back to pending |

**Payments app** (http://payments.localhost) and **Transfers app** (http://transfers.localhost)

Same pages; `{kind}` is `payments` or `transfers`.

| Method | Path | What |
|---|---|---|
| GET | `/` | List (`?status=pending` etc.) and the new-instruction form |
| POST | `/{kind}` | Create one, then redirect to the list |
| POST | `/{kind}/{id}/status` | Cancel a pending one, or complete / fail a submitted one, then redirect |

**Money hub** (http://money.localhost)

| Method | Path | What |
|---|---|---|
| GET | `/` | The hub page |

Settings: `PAYMENTS_URL` / `TRANSFERS_URL` / `ACCOUNTS_URL` / `SETTLEMENT_URL` (links the browser follows) and
`PAYMENTS_INTERNAL_URL` etc. (where the hub checks `/health`); defaults suit Kubernetes. The
other apps' `HUB_URL` sets where their header link points.

**Accounts app** (http://accounts.localhost)

| Method | Path | What |
|---|---|---|
| GET | `/` | Account list (`?status=frozen` etc.) and the open-account form (`?new=us_bank` / `uk_bank` / `eu_bank` / `card`) |
| POST | `/accounts` | Open an account, then redirect to the list |
| POST | `/accounts/{id}/status` | Freeze / unfreeze / close, then redirect |
| GET | `/routing` | Routing directory: what's loaded, and a lookup (`?number=021000021`) |
| POST | `/routing/directory` | Upload a FedACH directory file (multipart, field `file`), then redirect |

**Settlement app** (http://settlement.localhost)

| Method | Path | What |
|---|---|---|
| GET | `/` | Pending per rail, write buttons, and the latest batches |
| POST | `/files` | `rail=ach` etc.: write that rail's file, then redirect |

**Every web app** (port 3000 in the container)

| Method | Path | What |
|---|---|---|
| GET | `/connectivity` | Connectivity page |
| GET | `/status` | The same check as JSON |
| GET | `/health` | Process is up |
| GET | `/static/style.css` | Stylesheet (compiled into the binary) |
