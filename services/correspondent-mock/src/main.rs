//! **MOCK** correspondent bank, for testing only: it moves no money.
//!
//! It stands in for the bank abroad that pays the Bank's foreign payments (see
//! `common::correspondent` for the API): it quotes mid-market exchange rates, takes Bacs,
//! SEPA and wire files, reports each payment's result about `MOCK_RESULT_SECONDS` after
//! the upload, and keeps the Bank's nostro account in each currency, debited as payments
//! complete. Its page (`/`) shows those balances.
//!
//! Its beneficiary banks turn a payment down when the amount ends in .13 ("account
//! closed") or the beneficiary is called "REJECT ME" ("beneficiary bank rejected").
//!
//! A file with a beneficiary called "LOSE THE ANSWER" is taken, then answered with 503 as
//! if the reply were lost on the way back (every time it's sent): the Settlement app must
//! ask `GET /files?name=` before deciding it was never sent.
//!
//! With `MOCK_STATE_DIR` set, what it has taken is kept there (`state.json`, rewritten
//! whole after every change): the files, their results and the nostro accounts. A restart
//! picks up where it left off, so a file it took before is still found by name and still
//! answered. It holds no account numbers: only each payment's instruction, amount,
//! currency and beneficiary name. Without it, everything is in memory and a restart
//! forgets. The rates aren't kept: they start afresh. It's internal only (no Ingress), and
//! only the Broker and the Settlement app hold its token.
//!
//! Settings: `CORRESPONDENT_TOKEN` (required, 32+ characters), `MOCK_STATE_DIR`,
//! `MOCK_FX_FIXED` (`true` holds the rates still), `MOCK_RESULT_SECONDS` (default 30),
//! `MOCK_BIC` (default MOCKUS33XXX), `MOCK_BACS_SUN` (default 123456), `PORT`, and
//! `TLS_CERT` / `TLS_KEY`.

mod files;
mod rates;

use std::{
    collections::{BTreeMap, HashMap},
    env,
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use common::{
    correspondent::{
        Conversion, FileAccepted, FileResults, FileStatus, FileUpload, NostroAccount, NostroEntry,
        NostroStatement, PaymentResult,
    },
    fx::RateSheet,
    instructions::Rail,
    money, server,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{files::Payment, rates::Rates};

/// What each nostro account opens with, in major units.
const OPENING_MAJOR: i64 = 100_000_000;
/// The largest file it takes.
const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone)]
struct AppState {
    inner: Arc<Mutex<Inner>>,
    token: Arc<common::shared_token::SharedToken>,
    identity: Arc<files::Identity>,
    result_after: Duration,
    /// `MOCK_RECEIVED_DIR`: where to save a copy of each file taken, as
    /// `<rail>/<name>` (for tests: the Settlement app deletes its own copy once sent).
    received: Option<Arc<PathBuf>>,
    /// `MOCK_STATE_DIR`: where what it has taken is kept, if anywhere.
    state_dir: Option<Arc<PathBuf>>,
}

struct Inner {
    rates: Rates,
    files: HashMap<String, FileRecord>,
    /// SHA-256 of each file's contents → its id, so sending the same file again (a
    /// retry after a lost answer) gets the same id rather than paying twice.
    by_hash: HashMap<[u8; 32], String>,
    /// The name each file was sent under → its id (`GET /files?name=`).
    by_name: HashMap<String, String>,
    /// Instruction → the file that paid it.
    paid: HashMap<i64, String>,
    nostro: BTreeMap<String, Ledger>,
}

#[derive(Serialize, Deserialize)]
struct FileRecord {
    rail: Rail,
    uploaded: DateTime<Utc>,
    /// SHA-256 of its contents (the contents themselves aren't kept).
    sha256: [u8; 32],
    payments: Vec<Payment>,
    /// Filled in once the results are due.
    results: Option<Vec<PaymentResult>>,
    /// Answer every upload of it with 503 (the "LOSE THE ANSWER" trigger).
    lose_answer: bool,
}

#[derive(Serialize, Deserialize)]
struct Ledger {
    opened_at: DateTime<Utc>,
    opening_minor: i64,
    balance_minor: i64,
    entries: Vec<NostroEntry>,
}

/// What `MOCK_STATE_DIR/state.json` holds. The lookups by hash and by instruction are
/// rebuilt from the files.
#[derive(Serialize, Deserialize)]
struct Saved {
    files: HashMap<String, FileRecord>,
    by_name: HashMap<String, String>,
    nostro: BTreeMap<String, Ledger>,
}

const STATE_FILE: &str = "state.json";

impl Inner {
    fn new(rates: Rates, saved: Saved) -> Self {
        let by_hash = saved
            .files
            .iter()
            .map(|(id, f)| (f.sha256, id.clone()))
            .collect();
        let paid = saved
            .files
            .iter()
            .flat_map(|(id, f)| f.payments.iter().map(|p| (p.instruction_id, id.clone())))
            .collect();
        Self {
            rates,
            files: saved.files,
            by_hash,
            by_name: saved.by_name,
            paid,
            nostro: saved.nostro,
        }
    }

    /// Write everything it has taken to `dir`, whole: to a temporary file, then renamed
    /// over the old one, so a crash leaves one or the other.
    fn save(&self, dir: &FsPath) -> std::io::Result<()> {
        #[derive(Serialize)]
        struct SavedRef<'a> {
            files: &'a HashMap<String, FileRecord>,
            by_name: &'a HashMap<String, String>,
            nostro: &'a BTreeMap<String, Ledger>,
        }
        let json = serde_json::to_vec(&SavedRef {
            files: &self.files,
            by_name: &self.by_name,
            nostro: &self.nostro,
        })?;
        let tmp = dir.join(format!("{STATE_FILE}.tmp"));
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, dir.join(STATE_FILE))
    }

    /// Give every file that's been waiting long enough its results, debiting the nostro
    /// account for each payment that completes. True if any file got its results.
    fn settle_due(&mut self, after: Duration) -> bool {
        let now = Utc::now();
        let after = chrono::Duration::from_std(after).unwrap_or(chrono::Duration::MAX);
        let mut changed = false;
        for (id, file) in self.files.iter_mut() {
            if file.results.is_some() || now - file.uploaded < after {
                continue;
            }
            let mut results = Vec::with_capacity(file.payments.len());
            for p in &file.payments {
                let failure = p.failure();
                // What the currency cost the Bank: at its own mid-rate now (a real
                // correspondent adds its spread).
                let conversion = failure.is_none().then(|| conversion(&mut self.rates, p));
                if failure.is_none() {
                    let ledger = self
                        .nostro
                        .entry(p.currency.clone())
                        .or_insert_with(|| Ledger::open(&p.currency));
                    ledger.balance_minor -= p.amount_minor;
                    ledger.entries.push(NostroEntry {
                        at: now,
                        instruction_id: p.instruction_id,
                        amount_minor: -p.amount_minor,
                        file_id: id.clone(),
                        conversion: conversion.clone(),
                    });
                }
                results.push(PaymentResult {
                    instruction_id: p.instruction_id,
                    completed: failure.is_none(),
                    reason: failure.map(str::to_string),
                    conversion,
                });
            }
            tracing::info!(file = %id, rail = %file.rail, payments = results.len(), "results ready");
            file.results = Some(results);
            changed = true;
        }
        changed
    }
}

impl AppState {
    /// Keep what changed (`MOCK_STATE_DIR`). A failure is logged: the answer already given
    /// stands, and the next change writes it all again.
    fn persist(&self, inner: &Inner) {
        if let Some(dir) = &self.state_dir
            && let Err(e) = inner.save(dir)
        {
            tracing::error!("couldn't save the state to {}: {e}", dir.display());
        }
    }
}

/// What was kept in `dir` last time, or a fresh start.
fn load(dir: Option<&FsPath>) -> anyhow::Result<Saved> {
    let fresh = || Saved {
        files: HashMap::new(),
        by_name: HashMap::new(),
        nostro: ["USD", "GBP", "EUR", "CAD", "MXN", "CHF", "JPY", "AUD"]
            .into_iter()
            .map(|c| (c.to_string(), Ledger::open(c)))
            .collect(),
    };
    let Some(dir) = dir else {
        return Ok(fresh());
    };
    let path = dir.join(STATE_FILE);
    match std::fs::read(&path) {
        Ok(bytes) => {
            let saved: Saved = serde_json::from_slice(&bytes).map_err(|e| {
                anyhow::anyhow!(
                    "{} can't be read ({e}): move it aside to start afresh",
                    path.display()
                )
            })?;
            tracing::info!(
                files = saved.files.len(),
                "picked up the state kept in {}",
                dir.display()
            );
            Ok(saved)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::info!("no state kept in {} yet: starting afresh", dir.display());
            Ok(fresh())
        }
        Err(e) => Err(anyhow::anyhow!("{}: {e}", path.display())),
    }
}

/// What `p`'s currency costs in US dollars at the rate now.
fn conversion(rates: &mut Rates, p: &Payment) -> Conversion {
    let rate = rates
        .usd_to(&p.currency)
        .unwrap_or(rust_decimal::Decimal::ONE);
    let usd_minor = if p.currency == "USD" {
        p.amount_minor
    } else {
        common::fx::source_for(p.amount_minor, "USD", &p.currency, rate).unwrap_or(0)
    };
    Conversion {
        rate: rate.normalize().to_string(),
        usd_minor,
    }
}

impl Ledger {
    fn open(currency: &str) -> Self {
        let opening = OPENING_MAJOR * 10_i64.pow(money::decimals(currency));
        Self {
            opened_at: Utc::now(),
            opening_minor: opening,
            balance_minor: opening,
            entries: Vec::new(),
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    server::init_tracing();
    // With CORRESPONDENT_TOKEN_OLD too, while the Broker and Settlement app move to a
    // new one.
    let token = common::shared_token::SharedToken::from_env("CORRESPONDENT_TOKEN")?;
    let fixed = env::var("MOCK_FX_FIXED").is_ok_and(|v| v == "true");
    let seconds: u64 = env::var("MOCK_RESULT_SECONDS")
        .ok()
        .map(|v| v.parse())
        .transpose()
        .map_err(|_| anyhow::anyhow!("MOCK_RESULT_SECONDS must be a whole number of seconds"))?
        .unwrap_or(30);
    let identity = files::Identity {
        bic: env::var("MOCK_BIC").unwrap_or_else(|_| "MOCKUS33XXX".into()),
        bacs_sun: env::var("MOCK_BACS_SUN").unwrap_or_else(|_| "123456".into()),
    };
    if identity.bacs_sun.len() != 6 || !identity.bacs_sun.bytes().all(|b| b.is_ascii_digit()) {
        anyhow::bail!("MOCK_BACS_SUN must be 6 digits");
    }
    tracing::warn!(
        "MOCK correspondent bank: for testing only, no money moves (rates {}, results after {seconds}s)",
        if fixed { "fixed" } else { "drifting" }
    );

    let state_dir: Option<PathBuf> = env::var("MOCK_STATE_DIR")
        .ok()
        .filter(|d| !d.is_empty())
        .map(Into::into);
    let inner = Inner::new(Rates::new(fixed), load(state_dir.as_deref())?);
    // Written once now, so a folder it can't write to stops it here, not on the first file.
    if let Some(dir) = &state_dir {
        inner
            .save(dir)
            .map_err(|e| anyhow::anyhow!("MOCK_STATE_DIR {}: {e}", dir.display()))?;
    } else {
        tracing::warn!("MOCK_STATE_DIR isn't set: a restart forgets every file");
    }
    let state = AppState {
        inner: Arc::new(Mutex::new(inner)),
        token: Arc::new(token),
        identity: Arc::new(identity),
        result_after: Duration::from_secs(seconds),
        received: env::var("MOCK_RECEIVED_DIR")
            .ok()
            .filter(|d| !d.is_empty())
            .map(|d| Arc::new(d.into())),
        state_dir: state_dir.map(Arc::new),
    };
    let api = Router::new()
        .route("/rates", get(rates_handler))
        .route("/files", post(upload).get(find))
        .route("/files/{id}/results", get(results))
        .route("/nostro", get(nostro_handler))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_token))
        .layer(DefaultBodyLimit::max(MAX_FILE_BYTES));
    let router = Router::new()
        .route("/", get(page))
        .route("/health", get(|| async { "ok" }))
        .merge(api)
        .with_state(state);
    server::serve(
        server::security_headers(router),
        server::port_from_env(3000),
    )
    .await
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "error": message.into() }))).into_response()
}

async fn require_token(State(s): State<AppState>, request: Request, next: Next) -> Response {
    let given = server::bearer_token(request.headers());
    if !s.token.accepts(given.as_bytes()) {
        return error(
            StatusCode::UNAUTHORIZED,
            "a valid CORRESPONDENT_TOKEN is required",
        );
    }
    next.run(request).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RatesQuery {
    base: Option<String>,
}

async fn rates_handler(
    State(s): State<AppState>,
    query: Result<Query<RatesQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Query(q) = match query {
        Ok(q) => q,
        Err(e) => return error(StatusCode::BAD_REQUEST, e.body_text()),
    };
    let base = q.base.unwrap_or_else(|| "USD".into()).to_ascii_uppercase();
    let sheet: Option<RateSheet> = s
        .inner
        .lock()
        .expect("state lock")
        .rates
        .sheet(&base, Utc::now());
    match sheet {
        Some(sheet) => Json(sheet).into_response(),
        None => error(StatusCode::BAD_REQUEST, format!("no rates from {base}")),
    }
}

/// Keep a copy of a file taken (`MOCK_RECEIVED_DIR`), under its plain name only.
fn save_received(dir: &FsPath, rail: Rail, name: &str, contents: &str) {
    let plain = !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    if !plain {
        tracing::warn!(%name, "not saving a received file with that name");
        return;
    }
    let folder = dir.join(rail.as_str());
    if let Err(e) =
        std::fs::create_dir_all(&folder).and_then(|_| std::fs::write(folder.join(name), contents))
    {
        tracing::warn!(%name, "couldn't save the received file: {e}");
    }
}

async fn upload(
    State(s): State<AppState>,
    body: Result<Json<FileUpload>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Json(file) = match body {
        Ok(b) => b,
        Err(e) => return error(StatusCode::BAD_REQUEST, e.body_text()),
    };
    let hash: [u8; 32] = Sha256::digest(file.contents.as_bytes()).into();
    let mut inner = s.inner.lock().expect("state lock");
    if let Some(id) = inner.by_hash.get(&hash).cloned() {
        let payments = inner.files[&id].payments.len();
        tracing::info!(file = %id, "the same file again: same id");
        if inner.files[&id].lose_answer {
            return error(StatusCode::SERVICE_UNAVAILABLE, "the answer was lost");
        }
        if !inner.by_name.contains_key(&file.file_name) {
            inner.by_name.insert(file.file_name.clone(), id.clone());
            s.persist(&inner);
        }
        return (
            StatusCode::OK,
            Json(FileAccepted {
                file_id: id.clone(),
                payments,
            }),
        )
            .into_response();
    }
    let payments = {
        let rates = &inner.rates;
        match files::parse(file.rail, &file.contents, &s.identity, |c| {
            rates.supports(c)
        }) {
            Ok(p) => p,
            Err(reason) => {
                tracing::warn!(rail = %file.rail, name = %file.file_name, %reason, "file refused");
                return error(StatusCode::BAD_REQUEST, reason);
            }
        }
    };
    if let Some((id, earlier)) = payments.iter().find_map(|p| {
        inner
            .paid
            .get(&p.instruction_id)
            .map(|f| (p.instruction_id, f))
    }) {
        return error(
            StatusCode::BAD_REQUEST,
            format!("instruction {id} was already sent in file {earlier}"),
        );
    }
    let id = new_id();
    for p in &payments {
        inner.paid.insert(p.instruction_id, id.clone());
    }
    let count = payments.len();
    let lose_answer = payments
        .iter()
        .any(|p| p.beneficiary.trim().eq_ignore_ascii_case("LOSE THE ANSWER"));
    inner.by_hash.insert(hash, id.clone());
    inner.by_name.insert(file.file_name.clone(), id.clone());
    inner.files.insert(
        id.clone(),
        FileRecord {
            rail: file.rail,
            uploaded: Utc::now(),
            sha256: hash,
            payments,
            results: None,
            lose_answer,
        },
    );
    s.persist(&inner);
    tracing::info!(file = %id, rail = %file.rail, payments = count, "file accepted");
    if let Some(dir) = &s.received {
        save_received(dir, file.rail, &file.file_name, &file.contents);
    }
    if lose_answer {
        tracing::warn!(file = %id, "taken, but answering 503 as if the answer were lost");
        return error(StatusCode::SERVICE_UNAVAILABLE, "the answer was lost");
    }
    (
        StatusCode::CREATED,
        Json(FileAccepted {
            file_id: id,
            payments: count,
        }),
    )
        .into_response()
}

#[derive(Deserialize)]
struct FindQuery {
    name: Option<String>,
    /// Instead of `name`: every file whose name starts so.
    prefix: Option<String>,
}

/// The file it took under that name, if any.
async fn find(State(s): State<AppState>, Query(q): Query<FindQuery>) -> Response {
    let inner = s.inner.lock().expect("state lock");
    let name = match (q.name, q.prefix) {
        (Some(name), None) => name,
        (None, Some(prefix)) if !prefix.is_empty() => {
            let mut files: Vec<_> = inner
                .by_name
                .iter()
                .filter(|(n, _)| n.starts_with(&prefix))
                .map(|(n, id)| common::correspondent::FoundFile {
                    file_name: n.clone(),
                    file_id: id.clone(),
                })
                .collect();
            files.sort_by(|a, b| a.file_name.cmp(&b.file_name));
            return Json(common::correspondent::FoundFiles { files }).into_response();
        }
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                "give name or prefix (not empty), not both",
            );
        }
    };
    match inner.by_name.get(&name) {
        Some(id) => Json(FileAccepted {
            file_id: id.clone(),
            payments: inner.files[id].payments.len(),
        })
        .into_response(),
        None => error(StatusCode::NOT_FOUND, "no file by that name"),
    }
}

async fn results(State(s): State<AppState>, Path(id): Path<String>) -> Response {
    let mut inner = s.inner.lock().expect("state lock");
    if inner.settle_due(s.result_after) {
        s.persist(&inner);
    }
    let Some(file) = inner.files.get(&id) else {
        return error(StatusCode::NOT_FOUND, format!("no file {id}"));
    };
    Json(FileResults {
        file_id: id,
        status: if file.results.is_some() {
            FileStatus::Done
        } else {
            FileStatus::Processing
        },
        payments: file.results.clone().unwrap_or_default(),
    })
    .into_response()
}

fn statement(s: &AppState) -> NostroStatement {
    let mut inner = s.inner.lock().expect("state lock");
    if inner.settle_due(s.result_after) {
        s.persist(&inner);
    }
    NostroStatement {
        accounts: inner
            .nostro
            .iter()
            .map(|(c, l)| NostroAccount {
                currency: c.clone(),
                opened_at: Some(l.opened_at),
                opening_minor: l.opening_minor,
                balance_minor: l.balance_minor,
                entries: l.entries.iter().rev().cloned().collect(),
            })
            .collect(),
    }
}

async fn nostro_handler(State(s): State<AppState>) -> Json<NostroStatement> {
    Json(statement(&s))
}

/// The nostro balances, for whoever runs the tests. It holds no account numbers.
async fn page(State(s): State<AppState>) -> Html<String> {
    let st = statement(&s);
    let files = s.inner.lock().expect("state lock").files.len();
    let mut rows = String::new();
    for a in &st.accounts {
        let paid = a.opening_minor - a.balance_minor;
        rows.push_str(&format!(
            "<tr><td>{}</td><td class=n>{}</td><td class=n>{}</td><td class=n>{}</td><td class=n>{}</td></tr>",
            a.currency,
            money::format_amount(a.opening_minor, &a.currency),
            money::format_amount(paid, &a.currency),
            a.entries.len(),
            money::format_amount(a.balance_minor, &a.currency),
        ));
    }
    Html(format!(
        r#"<!doctype html><html lang=en><head><meta charset=utf-8><meta name=viewport content="width=device-width, initial-scale=1"><title>Correspondent (MOCK)</title>
<style>body{{font:15px system-ui,sans-serif;margin:2rem auto;max-width:52rem;padding:0 1rem;color:#1d2433;background:#fff}}
.mock{{background:#b42318;color:#fff;font-weight:700;padding:.5rem 1rem;border-radius:6px;letter-spacing:.05em}}
table{{border-collapse:collapse;width:100%;margin-top:1rem}}td,th{{padding:.4rem .6rem;border-bottom:1px solid #d8dde6;text-align:left}}.n{{text-align:right;font-variant-numeric:tabular-nums}}
@media (prefers-color-scheme:dark){{body{{background:#14171f;color:#e4e7ee}}td,th{{border-color:#2e3442}}}}</style></head>
<body><p class=mock>MOCK — a test stand-in for the correspondent bank. No money moves.</p>
<h1>The Bank's nostro accounts</h1><p>{files} file(s) received. Results come {secs} s after upload.</p>
<table><thead><tr><th>Currency</th><th class=n>Opened with</th><th class=n>Paid out</th><th class=n>Payments</th><th class=n>Balance</th></tr></thead><tbody>{rows}</tbody></table></body></html>"#,
        secs = s.result_after.as_secs(),
    ))
}

/// A file id: "F-" and 16 random hex digits.
fn new_id() -> String {
    let n = getrandom::u64().expect("the OS random number generator");
    format!("F-{n:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_it_keeps_comes_back() {
        let dir = env::temp_dir().join(format!("mock-state-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut saved = load(None).unwrap();
        saved.files.insert(
            "F-1".into(),
            FileRecord {
                rail: Rail::Sepa,
                uploaded: Utc::now(),
                sha256: [7; 32],
                payments: vec![Payment {
                    instruction_id: 42,
                    amount_minor: 1_500,
                    currency: "EUR".into(),
                    beneficiary: "Jane Doe".into(),
                }],
                results: None,
                lose_answer: false,
            },
        );
        saved.by_name.insert("sepa-1.xml".into(), "F-1".into());
        let mut inner = Inner::new(Rates::new(true), saved);
        assert!(inner.settle_due(Duration::ZERO), "its results come due");
        inner.save(&dir).unwrap();
        assert!(!dir.join("state.json.tmp").exists());

        let back = Inner::new(Rates::new(true), load(Some(&dir)).unwrap());
        assert_eq!(back.by_name["sepa-1.xml"], "F-1");
        assert_eq!(back.by_hash[&[7; 32]], "F-1");
        assert_eq!(
            back.paid[&42], "F-1",
            "a payment it took is still refused again"
        );
        let results = back.files["F-1"].results.as_ref().unwrap();
        assert!(results[0].completed);
        assert_eq!(
            back.nostro["EUR"].balance_minor,
            inner.nostro["EUR"].balance_minor
        );
        assert_eq!(back.nostro["EUR"].entries.len(), 1);

        std::fs::write(dir.join(STATE_FILE), "not json").unwrap();
        assert!(
            load(Some(&dir)).is_err(),
            "a broken file stops it, not a fresh start"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
