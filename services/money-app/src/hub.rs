//! The hub page (`GET /`).
//!
//! Each component card needs two addresses: the path on the Bank the browser opens (e.g.
//! /money/instructions) and the **internal** one the hub uses to check it's up (e.g.
//! http://instruction-app:3000 inside the cluster). Both come from environment variables,
//! with defaults for Kubernetes:
//!
//! | Component | Link (`*_URL`)      | Health check (`*_INTERNAL_URL`) |
//! |-----------|---------------------|---------------------------------|
//! | Instructions | `/money/instructions` | `http://instruction-app:3000` |
//! | Disbursements | `/money/disbursements` | `http://disbursement-app:3000` |
//! | Bill payments | `/money/bill-payments` | `http://bill-payment-app:3000` |
//! | Accounts  | `/accounts`         | `http://account-app:3000`       |
//! | External accounts | `/money/accounts` | `http://external-account-app:3000` |
//! | Settlement | `/money/settlement` | `http://settlement-app:3000`   |
//!
//! `GET /money/summary.json` gives the Bank's home page Money's headline numbers.
//!
//! Everything is fetched in parallel, and each part degrades on its own: if the Broker is
//! down the cards still show and link, just without numbers.

use std::{
    env,
    sync::Arc,
    time::{Duration, Instant},
};

use askama::Template;
use axum::{Json, Router, extract::State, response::Html, routing::get};
use common::{
    accounts::{AccountFamily, AccountStatus},
    broker::{BrokerStatus, Summary},
    instructions::{InstructionKind, InstructionStatus},
    money,
    webapp::{AppContext, AppInfo, HomeLine, HomeSummary, PageError, render},
};

/// One component the hub links to.
struct Component {
    name: &'static str,
    /// CSS theme, so each card has its app's colour.
    slug: &'static str,
    description: &'static str,
    public_url: String,
    health_url: String,
    /// What the card's numbers are about.
    shows: Shows,
}

enum Shows {
    /// Instructions of these kinds (payments and transfers share the Instructions card).
    Instructions(&'static [InstructionKind]),
    /// Accounts of these families (EXT- and BIL- share the External accounts card).
    Accounts(&'static [AccountFamily]),
    Settlement,
}

struct Hub {
    /// Instructions, Disbursements, Bill payments, Accounts, External accounts,
    /// Settlement: in that order.
    components: [Component; 6],
    http: reqwest::Client,
}

pub fn routes() -> anyhow::Result<Router<AppContext>> {
    let setting = |name: &str, default: &str| env::var(name).unwrap_or_else(|_| default.into());
    let component =
        |name, slug, description, prefix: &str, public: &str, internal: &str, shows| Component {
            name,
            slug,
            description,
            public_url: setting(&format!("{prefix}_URL"), public),
            health_url: format!(
                "{}/health",
                setting(&format!("{prefix}_INTERNAL_URL"), internal).trim_end_matches('/')
            ),
            shows,
        };
    let components = [
        component(
            "Instructions",
            "instructions",
            "Pay someone or move money between your own accounts.",
            "INSTRUCTIONS",
            "/money/instructions",
            "http://instruction-app:3000",
            Shows::Instructions(&[InstructionKind::Payment, InstructionKind::Transfer]),
        ),
        component(
            "Disbursements",
            "disbursements",
            "Pay money out: refunds, payroll, loan payouts.",
            "DISBURSEMENTS",
            "/money/disbursements",
            "http://disbursement-app:3000",
            Shows::Instructions(&[InstructionKind::Disbursement]),
        ),
        component(
            "Bill payments",
            "bill-payments",
            "Pay bills from the Bank's own accounts.",
            "BILL_PAYMENTS",
            "/money/bill-payments",
            "http://bill-payment-app:3000",
            Shows::Instructions(&[InstructionKind::BillPayment]),
        ),
        component(
            "Accounts",
            "accounts",
            "Open and manage accounts.",
            "ACCOUNTS",
            "/accounts",
            "http://account-app:3000",
            Shows::Accounts(&[AccountFamily::Bank]),
        ),
        component(
            "External accounts",
            "external-accounts",
            "Accounts at other banks, bills and billers.",
            "EXTERNAL_ACCOUNTS",
            "/money/accounts",
            "http://external-account-app:3000",
            Shows::Accounts(&[AccountFamily::External, AccountFamily::Billing]),
        ),
        component(
            "Settlement",
            "settlement",
            "Send instructions to the banks in transaction files.",
            "SETTLEMENT",
            "/money/settlement",
            "http://settlement-app:3000",
            Shows::Settlement,
        ),
    ];
    let hub = Arc::new(Hub {
        http: health_client(&components)?,
        components,
    });
    for c in &hub.components {
        tracing::info!(
            "hub links {} at {} (health: {})",
            c.name,
            c.public_url,
            c.health_url
        );
    }
    Ok(Router::new()
        .route("/", get(move |State(ctx)| page(hub.clone(), ctx)))
        .route("/summary.json", get(summary_json)))
}

/// Money's headline numbers for its card on the Bank's home page.
async fn summary_json(State(ctx): State<AppContext>) -> Result<Json<HomeSummary>, PageError> {
    let s = ctx.broker.summary().await?;
    let lines = [
        (
            "Awaiting a file",
            s.status_count(InstructionStatus::Pending),
        ),
        ("At the bank", s.status_count(InstructionStatus::Submitted)),
        ("Completed", s.status_count(InstructionStatus::Completed)),
    ];
    Ok(Json(HomeSummary {
        lines: lines
            .into_iter()
            .map(|(label, n)| HomeLine {
                label: label.into(),
                value: n.to_string(),
            })
            .collect(),
    }))
}

// ---- View model ----

#[derive(Template)]
#[template(path = "hub.html")]
struct HubPage {
    app: &'static AppInfo,
    cards: Vec<Card>,
    broker: Option<BrokerStatus>,
    /// Set when the Broker couldn't give us numbers.
    broker_error: Option<String>,
}

struct Card {
    name: &'static str,
    slug: &'static str,
    description: &'static str,
    url: String,
    up: bool,
    /// e.g. "Up · 3 ms" or "Not responding".
    health: String,
    /// Headline numbers, e.g. ("Pending", "2"). Empty when the Broker is unavailable.
    stats: Vec<(&'static str, String)>,
    /// Completed volume per currency, e.g. "1,234.50 USD".
    volumes: Vec<String>,
}

async fn page(hub: Arc<Hub>, ctx: AppContext) -> Result<Html<String>, PageError> {
    // Ask everything at once: the health checks, the Broker's numbers and its status.
    let [c1, c2, c3, c4, c5, c6] = &hub.components;
    let (h1, h2, h3, h4, h5, h6, summary, status) = tokio::join!(
        health(&hub.http, &c1.health_url),
        health(&hub.http, &c2.health_url),
        health(&hub.http, &c3.health_url),
        health(&hub.http, &c4.health_url),
        health(&hub.http, &c5.health_url),
        health(&hub.http, &c6.health_url),
        ctx.broker.summary(),
        ctx.broker.status(),
    );

    let (summary, broker_error) = match summary {
        Ok(s) => (Some(s), None),
        Err(e) => {
            tracing::warn!("hub couldn't load the summary: {e}");
            (
                None,
                Some("The Payment Broker isn't responding, so numbers aren't shown.".into()),
            )
        }
    };

    // Settlement is for admins only, so only they get its card.
    let admin = common::users::acting_is_admin();
    let cards = hub
        .components
        .iter()
        .zip([h1, h2, h3, h4, h5, h6])
        .filter(|(c, _)| admin || !matches!(c.shows, Shows::Settlement))
        .map(|(c, h)| card(c, h, summary.as_ref()))
        .collect();

    render(HubPage {
        app: ctx.app,
        cards,
        broker: status.ok(),
        broker_error,
    })
}

fn card(c: &Component, health: Option<Duration>, summary: Option<&Summary>) -> Card {
    let (stats, volumes) = match (summary, &c.shows) {
        (Some(s), Shows::Instructions(kinds)) => {
            let count = |statuses: &[InstructionStatus]| -> String {
                kinds
                    .iter()
                    .flat_map(|k| statuses.iter().map(|st| s.count(*k, *st)))
                    .sum::<i64>()
                    .to_string()
            };
            // Completed volume per currency, the kinds added together.
            let mut volumes: std::collections::BTreeMap<&str, i64> = Default::default();
            for v in kinds.iter().flat_map(|k| s.volumes(*k)) {
                *volumes.entry(v.currency.as_str()).or_default() += v.amount_minor;
            }
            (
                vec![
                    ("Pending", count(&[InstructionStatus::Pending])),
                    ("Submitted", count(&[InstructionStatus::Submitted])),
                    ("Completed", count(&[InstructionStatus::Completed])),
                    (
                        "Failed / cancelled",
                        count(&[InstructionStatus::Failed, InstructionStatus::Cancelled]),
                    ),
                ],
                volumes
                    .into_iter()
                    .map(|(currency, amount)| {
                        format!("{} {currency}", money::format_amount(amount, currency))
                    })
                    .collect(),
            )
        }
        (Some(s), Shows::Accounts(families)) => {
            let count = |status| -> i64 {
                families
                    .iter()
                    .map(|f| s.account_count(Some(*f), status))
                    .sum()
            };
            (
                vec![
                    ("Active", count(AccountStatus::Active).to_string()),
                    ("Frozen", count(AccountStatus::Frozen).to_string()),
                    ("Closed", count(AccountStatus::Closed).to_string()),
                ],
                Vec::new(),
            )
        }
        (Some(s), Shows::Settlement) => (
            vec![
                (
                    "Awaiting file",
                    s.status_count(InstructionStatus::Pending).to_string(),
                ),
                (
                    "At the bank",
                    s.status_count(InstructionStatus::Submitted).to_string(),
                ),
                ("Files written", s.files_written.to_string()),
            ],
            Vec::new(),
        ),
        (None, _) => (Vec::new(), Vec::new()),
    };
    Card {
        name: c.name,
        slug: c.slug,
        description: c.description,
        url: c.public_url.clone(),
        up: health.is_some(),
        health: match health {
            Some(d) if d < Duration::from_millis(1) => "Up · <1 ms".into(),
            Some(d) => format!("Up · {} ms", d.as_millis()),
            None => "Not responding".into(),
        },
        stats,
        volumes,
    }
}

/// The client for the apps' `/health`. When their internal URLs are `https://` (as in
/// Kubernetes), it trusts only the internal CA (`BROKER_CA`) and checks each app's name.
fn health_client(components: &[Component]) -> anyhow::Result<reqwest::Client> {
    let https = components
        .iter()
        .filter(|c| c.health_url.starts_with("https://"))
        .count();
    if https != 0 && https != components.len() {
        anyhow::bail!("the *_INTERNAL_URL settings must all be https://, or all http://");
    }
    if https == 0 {
        tracing::warn!("the apps' *_INTERNAL_URL are plain HTTP: health checks aren't encrypted");
    }
    common::broker::internal_http_client("*_INTERNAL_URL", https != 0, Duration::from_secs(2))
}

/// How long `url` took to answer 2xx, or `None` if it didn't.
async fn health(http: &reqwest::Client, url: &str) -> Option<Duration> {
    let started = Instant::now();
    match http.get(url).send().await {
        Ok(r) if r.status().is_success() => Some(started.elapsed()),
        Ok(r) => {
            tracing::warn!("{url} answered {}", r.status());
            None
        }
        Err(e) => {
            tracing::warn!("{url} didn't answer: {e}");
            None
        }
    }
}
