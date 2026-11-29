//! Settlement app: writes the transaction files sent to the banks. It's the only part
//! of the system that holds the private key (`SEAL_PRIVATE_KEY`), so it's the only place
//! account numbers and IBANs are ever decrypted, in memory, while a file
//! is being written.
//!
//! Like the other apps it talks only to the Broker, never to the database; its
//! settlement calls carry `SETTLEMENT_TOKEN`. Its pages are in `pages.rs`, the file
//! formats in `files/`, and finished files go to the outbox (`OUTBOX_DIR`), which keeps
//! them for `OUTBOX_KEEP_DAYS` (14 by default) and then deletes them. Batches left
//! claimed (a crash, or an upload whose fate wasn't known) are finished by `recover.rs`
//! (`RECOVER_STALE_MINUTES`, `RECOVER_SECONDS`).
//!
//! `settlement-app keygen` prints a fresh set of keys for the Broker and this app, and
//! `settlement-app certgen <dir>` writes the TLS certificates (see `certgen.rs`).

mod api;
mod certgen;
mod client;
mod correspondent;
mod files;
mod outbox;
mod pages;
mod reconcile;
mod recover;
mod reseal;

use std::{env, sync::Arc, time::Duration};

use common::webapp::{self, AppInfo, NavLink};
use zeroize::Zeroizing;

use crate::{
    client::SettlementClient,
    files::Originator,
    outbox::{DEFAULT_KEEP_DAYS, Outbox},
    pages::Settlement,
};

static APP: AppInfo = AppInfo {
    name: "Settlement",
    slug: "settlement",
    base: "/money/settlement",
    description: "Send instructions to the banks in transaction files.",
    nav: &[NavLink {
        label: "Settlement",
        href: "",
    }],
    broker_token: "SETTLEMENT_TOKEN",
    // It sends files for the whole Bank and sees every instruction, so it's for admins.
    admins_only: true,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match env::args().nth(1).as_deref() {
        Some("keygen") => {
            print_keys();
            return Ok(());
        }
        Some("certgen") => {
            let dir = env::args()
                .nth(2)
                .ok_or_else(|| anyhow::anyhow!("usage: settlement-app certgen <folder>"))?;
            return certgen::run(std::path::Path::new(&dir));
        }
        // An outbox file's plain contents on stdout, for whoever takes it to the bank.
        Some("open-file") => {
            let path = env::args().nth(2).ok_or_else(|| {
                anyhow::anyhow!(
                    "usage: settlement-app open-file <outbox file>.sealed  (needs SEAL_PRIVATE_KEY)"
                )
            })?;
            let key = env::var("SEAL_PRIVATE_KEY")
                .map(Zeroizing::new)
                .map_err(|_| {
                    anyhow::anyhow!("SEAL_PRIVATE_KEY must be set to open outbox files")
                })?;
            let key = sealing::OpeningKey::from_base64(&key)?;
            let plain = outbox::open_path(&key, std::path::Path::new(&path))?;
            use std::io::Write as _;
            let mut out = std::io::stdout().lock();
            out.write_all(&plain)?;
            out.flush()?;
            return Ok(());
        }
        _ => {}
    }
    // Before the outbox sweep below, so the files it deletes are logged.
    common::server::init_tracing();

    let secret = |name: &str| {
        env::var(name).map(Zeroizing::new).map_err(|_| {
            anyhow::anyhow!("{name} must be set (generate keys with `settlement-app keygen`)")
        })
    };
    let setting = |name: &str, default: &str| env::var(name).unwrap_or_else(|_| default.into());

    let opening_key = sealing::OpeningKey::from_base64(&secret("SEAL_PRIVATE_KEY")?)?;
    let token = secret("SETTLEMENT_TOKEN")?;
    let broker_url = setting("BROKER_URL", "http://localhost:8080");
    // The Bank's routing number: its ACH files come from it, as the originating bank.
    let bank = common::bank_identity::BankIdentity::from_env()?;
    let originator = Originator {
        name: setting("ORIGINATOR_NAME", "Payment System Test"),
        ach_odfi_routing: bank.routing_number.clone(),
        ach_odfi_name: setting("ACH_ODFI_NAME", "Test Bank"),
        ach_company_id: setting("ACH_COMPANY_ID", "1234567890"),
        // Payments abroad go through the correspondent bank, from the Bank's nostro
        // accounts there (test values, matching correspondent-mock's defaults).
        bacs_sun: setting("BACS_SUN", "123456"),
        bacs_sort_code: setting("BACS_SORT_CODE", "400000"),
        bacs_account: setting("BACS_ACCOUNT", "12345678"),
        sepa_iban: setting("SEPA_IBAN", "DE02120300000000202051"),
        correspondent_bic: setting("CORRESPONDENT_BIC", "MOCKUS33XXX"),
        nostro_id: setting("NOSTRO_ID", "PST-NOSTRO"),
    };
    let correspondent = if common::correspondent::configured() {
        let c = common::correspondent::CorrespondentClient::from_env()?;
        tracing::info!("correspondent bank at {}", c.base_url());
        Some(c)
    } else {
        tracing::warn!("no CORRESPONDENT_TOKEN: Bacs, SEPA and wire files can't be sent");
        None
    };
    let poll_every: u64 = setting("CORRESPONDENT_POLL_SECONDS", "15")
        .parse()
        .ok()
        .filter(|s| (1..=3600).contains(s))
        .ok_or_else(|| anyhow::anyhow!("CORRESPONDENT_POLL_SECONDS must be 1-3600"))?;
    let stale_minutes: i64 = setting(
        "RECOVER_STALE_MINUTES",
        &recover::DEFAULT_STALE_MINUTES.to_string(),
    )
    .parse()
    .ok()
    .filter(|m| (0..=100_000).contains(m))
    .ok_or_else(|| anyhow::anyhow!("RECOVER_STALE_MINUTES must be 0 (off) to 100000"))?;
    let recover_every: u64 = setting("RECOVER_SECONDS", "60")
        .parse()
        .ok()
        .filter(|s| (1..=3600).contains(s))
        .ok_or_else(|| anyhow::anyhow!("RECOVER_SECONDS must be 1-3600"))?;
    check_originator(&originator)?;
    let keep_days: u64 = setting("OUTBOX_KEEP_DAYS", &DEFAULT_KEEP_DAYS.to_string())
        .parse()
        .ok()
        .filter(|days| (1..=3650).contains(days))
        .ok_or_else(|| {
            anyhow::anyhow!("OUTBOX_KEEP_DAYS must be a whole number of days, 1-3650")
        })?;
    // The outbox seals its files to this app's own key (see outbox.rs).
    let outbox = Outbox::new(
        setting("OUTBOX_DIR", "/outbox"),
        keep_days,
        sealing::OpeningKey::from_base64(&secret("SEAL_PRIVATE_KEY")?)?,
    );
    outbox
        .prepare()
        .map_err(|e| anyhow::anyhow!("can't set up the outbox {}: {e}", outbox.root().display()))?;
    let outbox_id = outbox
        .id()
        .map_err(|e| anyhow::anyhow!("can't read the outbox's id: {e}"))?;
    tidy(&outbox).await;
    tracing::info!(dir = %outbox.root().display(), outbox = %outbox_id, keep_days, "outbox ready");
    let sweeper = outbox.clone();
    tokio::spawn(async move {
        let mut hourly = tokio::time::interval(Duration::from_secs(60 * 60));
        hourly.tick().await; // the first tick is immediate, and start-up just tidied
        loop {
            hourly.tick().await;
            tidy(&sweeper).await;
        }
    });

    let settlement = Arc::new(Settlement {
        client: SettlementClient::new(
            &broker_url,
            Zeroizing::new(token.trim().to_string()),
            outbox_id,
        )?,
        opening_key,
        outbox,
        originator,
        correspondent,
    });
    tokio::spawn(correspondent::run(
        settlement.clone(),
        Duration::from_secs(poll_every),
    ));
    // Batches a crash or a lost answer left claimed are finished in the background.
    if stale_minutes > 0 {
        tokio::spawn(recover::run(
            settlement.clone(),
            Duration::from_secs(recover_every),
            chrono::TimeDelta::minutes(stale_minutes),
        ));
    } else {
        tracing::warn!("RECOVER_STALE_MINUTES=0: batches left claimed aren't finished here");
    }
    // Numbers still sealed under an old reference are re-sealed in the background, once
    // the Broker answers.
    let resealer = settlement.clone();
    tokio::spawn(async move {
        loop {
            match reseal::run(&resealer.client, &resealer.opening_key).await {
                Ok(0) => break,
                Ok(count) => {
                    tracing::info!(
                        count,
                        "re-sealed account numbers under their new references"
                    );
                    break;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "re-sealing failed; trying again in a minute");
                    tokio::time::sleep(Duration::from_secs(60)).await;
                }
            }
        }
    });
    webapp::run_with_api(
        &APP,
        pages::routes(settlement.clone()),
        api::routes(settlement),
    )
    .await
}

/// Delete the outbox's expired files, logging each one; a failure is logged and retried
/// at the next sweep.
async fn tidy(outbox: &Outbox) {
    let swept = outbox.clone();
    match tokio::task::spawn_blocking(move || swept.tidy(std::time::SystemTime::now())).await {
        Ok(Ok(done)) => {
            for file in done.removed {
                tracing::info!(file, "outbox: deleted a file past its keep period");
            }
            for file in done.sealed {
                tracing::info!(file, "outbox: sealed a file left in plain text");
            }
        }
        Ok(Err(e)) => tracing::warn!(error = %e, "outbox: tidying failed"),
        Err(e) => tracing::warn!(error = %e, "outbox: tidying stopped"),
    }
}

/// Catch typos in the originator settings at startup rather than in the first file.
fn check_originator(o: &Originator) -> anyhow::Result<()> {
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    if common::account_rules::routing_number(&o.ach_odfi_routing).is_err() {
        anyhow::bail!("BANK_ROUTING_NUMBER must be a valid 9-digit routing number");
    }
    let iban = common::sensitive::Sensitive::new(o.sepa_iban.clone());
    match common::account_rules::iban(&iban) {
        Ok((compact, _)) if compact.expose() == o.sepa_iban => {}
        _ => anyhow::bail!("SEPA_IBAN must be a valid IBAN from a SEPA country, without spaces"),
    }
    if common::account_rules::bic(&o.correspondent_bic)
        .ok()
        .flatten()
        .as_deref()
        != Some(o.correspondent_bic.as_str())
    {
        anyhow::bail!("CORRESPONDENT_BIC must be a valid BIC, in capitals");
    }
    if o.nostro_id.is_empty()
        || o.nostro_id.len() > 30
        || !o
            .nostro_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        anyhow::bail!("NOSTRO_ID must be 1-30 letters, digits or '-'");
    }
    if o.ach_company_id.len() != 10 {
        anyhow::bail!("ACH_COMPANY_ID must be 10 characters");
    }
    if !digits(&o.bacs_sun, 6) || !digits(&o.bacs_sort_code, 6) || !digits(&o.bacs_account, 8) {
        anyhow::bail!("BACS_SUN and BACS_SORT_CODE must be 6 digits, BACS_ACCOUNT 8 digits");
    }
    Ok(())
}

fn print_keys() {
    let k = sealing::generate_keys();
    println!(
        "# Payment System keys, generated {}.\n\
         # The Broker gets the public key, the Settlement app the private key. Never give\n\
         # SEAL_PRIVATE_KEY to the Broker or any other service. A value that appears in two\n\
         # sections must be the same in both. People sign in at Identity (its own keys:\n\
         # `identity keygen`): create the first admin with `identity add-admin <name>`.\n\
         \n\
         # Broker (k8s/broker-keys.env)\n\
         SEAL_PUBLIC_KEY={}\n\
         FINGERPRINT_KEY={}\n\
         SETTLEMENT_TOKEN={}\n\
         APP_TOKEN={}\n\
         \n\
         # The components: Payments, Transfers, Accounts, Money and the rest (k8s/web-keys.env)\n\
         APP_TOKEN={}\n\
         \n\
         # Settlement app (k8s/settlement-keys.env)\n\
         SEAL_PRIVATE_KEY={}\n\
         SETTLEMENT_TOKEN={}\n\
         \n\
         # Postgres (k8s/secrets.env, or .env for Compose): the Broker's own login, which\n\
         # `broker migrate` sets up. Not the admin password (POSTGRES_PASSWORD).\n\
         BROKER_DB_PASSWORD={}\n\
         \n\
         # The correspondent bank (k8s/correspondent-keys.env): the Broker, the Settlement\n\
         # app and correspondent-mock all get the same token.\n\
         CORRESPONDENT_TOKEN={}",
        chrono::Utc::now().format("%Y-%m-%d"),
        k.seal_public_key,
        k.fingerprint_key.as_str(),
        k.settlement_token.as_str(),
        k.app_token.as_str(),
        k.app_token.as_str(),
        k.seal_private_key.as_str(),
        k.settlement_token.as_str(),
        k.broker_db_password.as_str(),
        k.correspondent_token.as_str(),
    );
}
