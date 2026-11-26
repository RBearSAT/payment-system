# Payment System

A Payment Broker in front of a Postgres database, used by three web apps, with a hub page
(**Money**, http://money.localhost) that links them all:

```
                 ┌──────────────┐
  browser ──────▶│ Payment app  │──┐
                 ├──────────────┤  │     ┌────────────────┐     ┌──────────┐
  browser ──────▶│ Transfer app │──┼────▶│ Payment Broker │────▶│ Postgres │
                 ├──────────────┤  │     └────────────────┘     └──────────┘
  browser ──────▶│ Account app  │──┘       internal API          internal
                 └──────────────┘
```

| Service | Folder | Role |
|---|---|---|
| `broker` | `services/broker/` | JSON API. The only service that talks to the database. Manages payment instructions (payments, transfers, disbursements) and accounts. |
| `payment-app` | `services/payment-app/` | Web interface for payments. |
| `transfer-app` | `services/transfer-app/` | Web interface for transfers. |
| `account-app` | `services/account-app/` | Web interface for accounts. |
| `money-app` | `services/money-app/` | **Money**, the hub: links every component with its live status and headline numbers. |
| `common` | `crates/common/` | Shared code: server setup, the Broker client and its API types, and the web app shell. |

All of it is Rust (axum, sqlx, askama) in one Cargo workspace.

**Start at Money** (http://money.localhost). It has a card for Payments, Transfers and
Accounts, each with an up/down indicator, headline numbers (pending/completed counts and
completed volume per currency, or account counts by status) and a link to open it, plus the
Broker and database status. Every app's "Payment System" header link leads back to it. If
the Broker is down the hub still loads, just without numbers.

**Current stage:** the Broker stores and manages payment instructions (see below). The
**Payments** and **Transfers** apps each have a list with status tabs, a form to create one,
and Complete / Fail / Cancel buttons for pending ones. Both are the same shared page
(`crates/common/src/instruction_pages.rs`) set up for their kind, and each only sees and
changes its own kind. The **Accounts** app lists accounts with status tabs, opens new ones, and
freezes, unfreezes or closes them (closing asks for confirmation).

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
- **Status:** every instruction starts `pending` and moves once to `completed`, `failed`
  or `cancelled`. Final instructions can't change (409 Conflict).
- **No delete.** Financial records are cancelled, never removed.
- **Accounts are checked.** Both accounts must exist, be `active`, and hold the
  instruction's currency, both when it's created (400 otherwise) and when it's completed
  (409: an account may have been frozen or closed in between). Failing or cancelling is
  always allowed. The check runs in the same transaction as the change, with the accounts
  locked, so they can't change halfway through. Foreign keys in the database back this up
  for new instructions. Rules: `services/broker/src/account_checks.rs`.
- Rules live in `crates/common/src/instructions.rs` (shared with the web apps); the
  database has matching CHECK constraints as a backstop.
- The table is created by `services/broker/migrations/`, applied automatically when the
  Broker starts.

```bash
# Create
curl -X POST localhost:8080/instructions -H 'content-type: application/json' -d '{
  "kind": "payment", "amount_minor": 12550, "currency": "USD",
  "debtor_account": "ACC-1", "creditor_account": "MERCHANT-9", "reference": "Invoice 42"
}'
# List (newest first; all filters optional)
curl 'localhost:8080/instructions?kind=payment&status=pending&limit=20'
# Complete it
curl -X PATCH localhost:8080/instructions/1 -H 'content-type: application/json' -d '{"status": "completed"}'
```

Errors are always JSON: `{"error": "..."}` with 400 (invalid input), 404, 409 (already final)
or 503 (database unavailable).

## Accounts

An account has a unique **number** (the identifier payments and transfers use as their
debtor/creditor account), a holder **name** and a **currency**.

- **Status:** `active` ⇄ `frozen`, and either can become `closed`, which is final. Other
  moves are refused with 409. No delete: accounts are closed, never removed.
- Rules live in `crates/common/src/accounts.rs`; the table is created by a migration in
  `services/broker/migrations/`.
- Instructions are checked against accounts (see below).

```bash
curl -X POST localhost:8080/accounts -H 'content-type: application/json'   -d '{"number": "ACC-1001", "name": "Jane Doe", "currency": "USD"}'
curl 'localhost:8080/accounts?status=active'
curl -X PATCH localhost:8080/accounts/1 -H 'content-type: application/json' -d '{"status": "frozen"}'
```

## Run on Kubernetes (Rancher Desktop)

```bash
cp k8s/secrets.env.example k8s/secrets.env   # first time only; then set a password
docker compose build                         # the cluster uses these locally built images
kubectl apply -k k8s/                        # create / update everything
kubectl -n payment-system get pods           # all six should be Running
```

Then open:

- http://money.localhost (the hub)
- http://payments.localhost
- http://transfers.localhost
- http://accounts.localhost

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
cp .env.example .env    # then set a password
docker compose up -d --build
```

The apps are then at http://localhost:8000 (Money hub), :8001 (payments), :8002 (transfers) and :8003 (accounts).

## Run a service with `cargo run`

```bash
# Broker (needs a reachable Postgres)
DATABASE_URL=postgres://payments:PASSWORD@localhost:5432/payments cargo run -p broker

# A web app (Broker defaults to http://localhost:8080)
PORT=3001 cargo run -p payment-app
```

## Where things go

| To… | Edit |
|---|---|
| Add a Broker endpoint | `services/broker/src/` (instructions: `instructions.rs`) |
| Change the database schema | add a new file in `services/broker/migrations/` (never edit an applied one) |
| Change instruction rules | `crates/common/src/instructions.rs` |
| Change account rules | `crates/common/src/accounts.rs` (Broker side: `services/broker/src/accounts.rs`) |
| Change which accounts an instruction may use | `services/broker/src/account_checks.rs` |
| Change the Accounts page | `services/account-app/src/pages.rs`, `services/account-app/templates/accounts.html` |
| Change the hub | `services/money-app/src/hub.rs`, `services/money-app/templates/hub.html`; its numbers come from `services/broker/src/summary.rs` |
| Change a type the Broker returns | `crates/common/src/broker.rs` (shared by the Broker and the apps) |
| Call a new Broker endpoint from the apps | `crates/common/src/broker.rs` (`BrokerClient`) |
| Change the shared layout, connectivity or error pages, or styles | `crates/common/templates/`, `crates/common/static/style.css` |
| Change how amounts are typed or shown | `crates/common/src/money.rs` |
| Change the payment / transfer pages (both at once) | `crates/common/src/instruction_pages.rs`, `crates/common/templates/instructions.html` |
| Change one app's wording (labels, placeholders) | the `PAGES` settings in its `src/main.rs` |
| Give an app pages of its own | add `src/pages.rs` + `templates/` and pass the routes to `webapp::run`. To extend the shared `base.html`, add an `askama.toml` with `[general] dirs = ["templates", "../../crates/common/templates"]` |
| Change Kubernetes settings | `k8s/` |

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
| PATCH | `/instructions/{id}` | `{"status": "completed" \| "failed" \| "cancelled"}`; only from `pending` |
| POST | `/accounts` | Open an account `{"number", "name", "currency"}`; 201, or 409 if the number exists |
| GET | `/accounts` | List, newest first. Optional `?status=`, `?limit=` (1–200, default 50) |
| GET | `/accounts/{id}` | Fetch one |
| GET | `/summary` | Counts of instructions (by kind and status) and accounts (by status), plus completed volume per kind and currency; used by the hub |
| PATCH | `/accounts/{id}` | `{"status": "active" \| "frozen" \| "closed"}`; follows the lifecycle above |

**Payments app** (http://payments.localhost) and **Transfers app** (http://transfers.localhost)

Same pages; `{kind}` is `payments` or `transfers`.

| Method | Path | What |
|---|---|---|
| GET | `/` | List (`?status=pending` etc.) and the new-instruction form |
| POST | `/{kind}` | Create one, then redirect to the list |
| POST | `/{kind}/{id}/status` | Complete / fail / cancel a pending one, then redirect |

**Money hub** (http://money.localhost)

| Method | Path | What |
|---|---|---|
| GET | `/` | The hub page |

Settings: `PAYMENTS_URL` / `TRANSFERS_URL` / `ACCOUNTS_URL` (links the browser follows) and
`PAYMENTS_INTERNAL_URL` etc. (where the hub checks `/health`); defaults suit Kubernetes. The
other apps' `HUB_URL` sets where their header link points.

**Accounts app** (http://accounts.localhost)

| Method | Path | What |
|---|---|---|
| GET | `/` | Account list (`?status=frozen` etc.) and the open-account form |
| POST | `/accounts` | Open an account, then redirect to the list |
| POST | `/accounts/{id}/status` | Freeze / unfreeze / close, then redirect |

**Every web app** (port 3000 in the container)

| Method | Path | What |
|---|---|---|
| GET | `/connectivity` | Connectivity page |
| GET | `/status` | The same check as JSON |
| GET | `/health` | Process is up |
| GET | `/static/style.css` | Stylesheet (compiled into the binary) |
