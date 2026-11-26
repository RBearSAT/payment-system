# Payment System

A Payment Broker in front of a Postgres database, used by three web apps:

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
| `broker` | `services/broker/` | JSON API. The only service that talks to the database. Will manage payment instructions (payments, transfers, disbursements). |
| `payment-app` | `services/payment-app/` | Web interface for payments. |
| `transfer-app` | `services/transfer-app/` | Web interface for transfers. |
| `account-app` | `services/account-app/` | Web interface for accounts. |
| `common` | `crates/common/` | Shared code: server setup, the Broker client and its API types, and the web app shell. |

All of it is Rust (axum, sqlx, askama) in one Cargo workspace.

**Current stage: connectivity.** Each web app's home page checks the full path
(app → Broker → database) live and shows each hop as up or down, along with the pod
names, versions and timings. The same check is available as JSON at `/status`.

## Run on Kubernetes (Rancher Desktop)

```bash
cp k8s/secrets.env.example k8s/secrets.env   # first time only; then set a password
docker compose build                         # the cluster uses these locally built images
kubectl apply -k k8s/                        # create / update everything
kubectl -n payment-system get pods           # all five should be Running
```

Then open:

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

The apps are then at http://localhost:8001 (payments), :8002 (transfers) and :8003 (accounts).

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
| Add a Broker endpoint | `services/broker/src/` |
| Change a type the Broker returns | `crates/common/src/broker.rs` (shared by the Broker and the apps) |
| Call a new Broker endpoint from the apps | `crates/common/src/broker.rs` (`BrokerClient`) |
| Change the shared page or styles | `crates/common/templates/`, `crates/common/static/style.css` |
| Add pages to one app | its `services/<app>/src/main.rs` (give it its own router and templates) |
| Change Kubernetes settings | `k8s/` |

## Endpoints

**Broker** (internal, port 8080)

| Method | Path | What |
|---|---|---|
| GET | `/health` | Process is up (liveness and readiness probes) |
| GET | `/health/db` | 200 if the database answers, 503 if not |
| GET | `/status` | Broker identity plus a live database check (JSON; always 200) |

**Each web app** (port 3000 in the container)

| Method | Path | What |
|---|---|---|
| GET | `/` | Connectivity page |
| GET | `/status` | The same check as JSON |
| GET | `/health` | Process is up |
| GET | `/static/style.css` | Stylesheet (compiled into the binary) |
