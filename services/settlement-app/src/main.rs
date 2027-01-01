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
//! `settlement-app certgen <dir>` writes the TLS certificates, and `certgen renew <dir>
//! [name ...]` issues them again from the same CA (see `certgen.rs`).

mod api;
mod certgen;
mod client;
mod correspondent;
mod files;
mod finish;
mod outbox;
mod pages;
mod reconcile;
mod recover;
mod reseal;
mod rotate;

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
        admin_only: false,
    }],
    broker_token: "SETTLEMENT_TOKEN",
    // It sends files for the whole Bank and sees every instruction, so it's for admins.
    admins_only: true,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match env::args().nth(1).as_deref() {
        Some("keygen") if env::args().nth(2).as_deref() == Some("--rotate") => {
            print_rotation_keys()?;
            return Ok(());
        }
        Some("keygen") => {
            print_keys();
            return Ok(());
        }
        Some("certgen") => {
            let usage = "usage: settlement-app certgen <empty folder>   (a new CA and every \
                         certificate)\n       settlement-app certgen renew <folder> [name ...]   \
                         (issued again from its CA; all if none is named)";
            let args: Vec<String> = env::args().skip(2).collect();
            return match args.as_slice() {
                [renew, dir, names @ ..] if renew == "renew" => {
                    certgen::renew(std::path::Path::new(dir), names)
                }
                [dir] if dir != "renew" => certgen::run(std::path::Path::new(dir)),
                _ => anyhow::bail!("{usage}"),
            };
        }
        // An outbox file's plain contents on stdout, for whoever takes it to the bank.
        Some("open-file") => {
            let path = env::args().nth(2).ok_or_else(|| {
                anyhow::anyhow!(
                    "usage: settlement-app open-file <outbox file>.sealed  (needs SEAL_PRIVATE_KEY)"
                )
            })?;
            let key = load_opening_key()?;
            let plain = outbox::open_path(&key, std::path::Path::new(&path))?;
            use std::io::Write as _;
            let mut out = std::io::stdout().lock();
            out.write_all(&plain)?;
            out.flush()?;
            return Ok(());
        }
        // A fingerprint key lost for good: every fingerprint made again (see rotate.rs).
        Some("recover-fingerprints") => return recover_fingerprints().await,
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

    let opening_key = load_opening_key()?;
    let fingerprints = fingerprint_keys()?;
    if !opening_key.retired_key_ids().is_empty() || fingerprints.is_some() {
        tracing::info!(
            seal_key = %opening_key.sealing_key().key_id_hex(),
            retired = ?opening_key.retired_key_ids(),
            fingerprint_key = ?fingerprints.as_ref().map(|f| f.key_id().to_string()),
            "key rotation: retired keys are held until everything uses the current ones"
        );
    }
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
        load_opening_key()?,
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

    let binder = sealing::Binder::from_env().map_err(|e| anyhow::anyhow!(e))?;
    tracing::info!(binding_key = %binder.key_id_hex(), retired = binder.retired(), "binding key");
    let settlement = Arc::new(Settlement {
        client: SettlementClient::new(
            &broker_url,
            Zeroizing::new(token.trim().to_string()),
            outbox_id,
        )?,
        opening_key,
        fingerprints,
        outbox,
        originator,
        correspondent,
        binder,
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
    // Numbers and fingerprints still on retired keys move to the current ones in the
    // background (see rotate.rs), until none are left.
    tokio::spawn(rotate_until_done(settlement.clone()));
    webapp::run_api(&APP, api::routes(settlement)).await
}

/// Rotation rounds until nothing uses a retired key. A failure (the Broker not up yet, a
/// change meanwhile) is retried in a minute.
async fn rotate_until_done(s: Arc<Settlement>) {
    loop {
        let id = common::request_id::generate();
        let span = tracing::info_span!("round", request_id = %id);
        let round = rotate::run(&s.client, &s.opening_key, s.fingerprints.as_ref());
        let round =
            common::request_id::scope(id.into(), tracing::Instrument::instrument(round, span))
                .await;
        match round {
            Ok(r) if r == rotate::Round::default() => {
                if !s.opening_key.retired_key_ids().is_empty() || s.fingerprints.is_some() {
                    tracing::info!(
                        "key rotation: nothing left on a retired key (the outbox's files are \
                         sealed again when it's tidied)"
                    );
                }
                return;
            }
            Ok(r) => tracing::info!(
                resealed = r.resealed,
                fingerprints = r.fingerprinted,
                moved = r.moved,
                "key rotation: moved to the current keys"
            ),
            Err(e) => {
                tracing::warn!(error = %e, "key rotation failed; trying again in a minute");
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        }
    }
}

/// `settlement-app recover-fingerprints`: with the Broker started with
/// `FINGERPRINT_KEY_LOST`, every fingerprint is made again with `FINGERPRINT_KEY` (the
/// Broker's) from the sealed numbers. Uses this app's own settings (`SEAL_PRIVATE_KEY`,
/// `SETTLEMENT_TOKEN`, `BROKER_URL`), so it's run where the app runs.
async fn recover_fingerprints() -> anyhow::Result<()> {
    let key = env::var("FINGERPRINT_KEY")
        .map(Zeroizing::new)
        .ok()
        .filter(|k| !k.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("recover-fingerprints needs FINGERPRINT_KEY: the Broker's own")
        })?;
    let fingerprints = sealing::Fingerprinter::from_base64(&key)?;
    let token = env::var("SETTLEMENT_TOKEN")
        .map(Zeroizing::new)
        .map_err(|_| anyhow::anyhow!("SETTLEMENT_TOKEN must be set"))?;
    let broker_url = env::var("BROKER_URL").unwrap_or_else(|_| "http://localhost:8080".into());
    let client = SettlementClient::new(
        &broker_url,
        Zeroizing::new(token.trim().to_string()),
        "recover-fingerprints".into(),
    )?;
    let done = rotate::recover_all(&client, &load_opening_key()?, &fingerprints)
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
    println!(
        "{} fingerprints made again with key {} (key {} was lost); {} numbers sealed again.\n\
         Now remove FINGERPRINT_KEY_LOST from the Broker's settings (and FINGERPRINT_KEY from \
         this app's, if it isn't rotating) and restart it.",
        done.fingerprinted, done.key, done.lost, done.resealed
    );
    Ok(())
}

/// `SEAL_PRIVATE_KEY`, also holding the retired keys in `SEAL_PRIVATE_KEY_OLD` (one, or
/// several separated by commas) during a rotation.
fn load_opening_key() -> anyhow::Result<sealing::OpeningKey> {
    let key = env::var("SEAL_PRIVATE_KEY")
        .map(Zeroizing::new)
        .map_err(|_| {
            anyhow::anyhow!(
                "SEAL_PRIVATE_KEY must be set (generate keys with `settlement-app keygen`)"
            )
        })?;
    let retired = keys_in("SEAL_PRIVATE_KEY_OLD")
        .iter()
        .map(|k| sealing::OpeningKey::from_base64(k))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| anyhow::anyhow!("SEAL_PRIVATE_KEY_OLD isn't a valid key"))?;
    Ok(sealing::OpeningKey::from_base64(&key)?.with_retired(retired))
}

/// Only during a fingerprint rotation: `FINGERPRINT_KEY` (the Broker's new key) with
/// `FINGERPRINT_KEY_OLD`. Neither set: none. One without the other is refused.
fn fingerprint_keys() -> anyhow::Result<Option<sealing::Fingerprinter>> {
    let current = env::var("FINGERPRINT_KEY")
        .ok()
        .map(Zeroizing::new)
        .filter(|k| !k.trim().is_empty());
    let retired = keys_in("FINGERPRINT_KEY_OLD");
    match (current, retired.is_empty()) {
        (None, true) => Ok(None),
        (Some(key), false) => {
            let retired = retired
                .iter()
                .map(|k| sealing::Fingerprinter::from_base64(k))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| anyhow::anyhow!("FINGERPRINT_KEY_OLD isn't a valid key"))?;
            Ok(Some(
                sealing::Fingerprinter::from_base64(&key)?.with_retired(retired),
            ))
        }
        _ => anyhow::bail!(
            "a fingerprint rotation needs both FINGERPRINT_KEY (the Broker's new key) and \
             FINGERPRINT_KEY_OLD; otherwise set neither"
        ),
    }
}

/// The keys in setting `name`, separated by commas (none if it's unset or empty).
fn keys_in(name: &str) -> Vec<Zeroizing<String>> {
    env::var(name)
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .map(|k| Zeroizing::new(k.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// `settlement-app keygen --rotate`: new seal, fingerprint and binding keys for each
/// service, with the current ones (`SEAL_PRIVATE_KEY`, `FINGERPRINT_KEY` and
/// `BINDING_KEY`, from the environment) carried as `*_OLD`.
fn print_rotation_keys() -> anyhow::Result<()> {
    let current = |name: &str| {
        env::var(name).map(Zeroizing::new).map_err(|_| {
            anyhow::anyhow!(
                "keygen --rotate needs the current SEAL_PRIVATE_KEY, FINGERPRINT_KEY and \
                 BINDING_KEY set"
            )
        })
    };
    let old_private = current("SEAL_PRIVATE_KEY")?;
    let old_fingerprint = current("FINGERPRINT_KEY")?;
    let old_binding = current("BINDING_KEY")?;
    // Checked, so a typo doesn't become a rotation no one can finish.
    let old = sealing::OpeningKey::from_base64(&old_private)?;
    let old_fp = sealing::Fingerprinter::from_base64(&old_fingerprint)?;
    let old_bind = sealing::Binder::from_base64(&old_binding)?;
    let k = sealing::generate_keys();
    let new_fp = sealing::Fingerprinter::from_base64(&k.fingerprint_key)?;
    let new_seal = sealing::OpeningKey::from_base64(&k.seal_private_key)?;
    let new_bind = sealing::Binder::from_base64(&k.binding_key)?;
    println!(
        "# Key rotation, generated {date}: seal key {old_seal} -> {new_seal_id}, fingerprint\n\
         # key {old_fp_id} -> {new_fp_id}, binding key {old_bind_id} -> {new_bind_id}.\n\
         # Change the settings, then restart the Broker first (at start-up it binds everything\n\
         # again with the new binding key), then the Settlement app: it moves every number and\n\
         # fingerprint to the new keys and its page says when it's done. Then remove every\n\
         # *_OLD line and restart both again.\n\
         \n\
         # Broker (k8s/broker-keys.env): replace SEAL_PUBLIC_KEY, FINGERPRINT_KEY and\n\
         # BINDING_KEY, add\n\
         SEAL_PUBLIC_KEY={public}\n\
         FINGERPRINT_KEY={fp}\n\
         FINGERPRINT_KEY_OLD={old_fp_key}\n\
         BINDING_KEY={bind}\n\
         BINDING_KEY_OLD={old_bind_key}\n\
         \n\
         # Settlement app (k8s/settlement-keys.env): replace SEAL_PRIVATE_KEY and\n\
         # BINDING_KEY, add\n\
         SEAL_PRIVATE_KEY={private}\n\
         SEAL_PRIVATE_KEY_OLD={old_private_key}\n\
         FINGERPRINT_KEY={fp}\n\
         FINGERPRINT_KEY_OLD={old_fp_key}\n\
         BINDING_KEY={bind}\n\
         BINDING_KEY_OLD={old_bind_key}",
        date = chrono::Utc::now().format("%Y-%m-%d"),
        old_seal = old.sealing_key().key_id_hex(),
        new_seal_id = new_seal.sealing_key().key_id_hex(),
        old_fp_id = old_fp.key_id(),
        new_fp_id = new_fp.key_id(),
        old_bind_id = old_bind.key_id_hex(),
        new_bind_id = new_bind.key_id_hex(),
        bind = k.binding_key.as_str(),
        old_bind_key = old_binding.trim(),
        public = k.seal_public_key,
        fp = k.fingerprint_key.as_str(),
        old_fp_key = old_fingerprint.trim(),
        private = k.seal_private_key.as_str(),
        old_private_key = old_private.trim(),
    );
    Ok(())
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
            for file in done.resealed {
                tracing::info!(file, "outbox: sealed a file again with the current key");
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
         INSTRUCTION_TOKEN={}\n\
         ACCOUNT_TOKEN={}\n\
         EXTERNAL_ACCOUNT_TOKEN={}\n\
         MONEY_TOKEN={}\n\
         BINDING_KEY={}\n\
         \n\
         # The web apps (k8s/web-keys.env). Each app is given only its own token:\n\
         # instruction-app, account-app, external-account-app, money-app.\n\
         INSTRUCTION_TOKEN={}\n\
         ACCOUNT_TOKEN={}\n\
         EXTERNAL_ACCOUNT_TOKEN={}\n\
         MONEY_TOKEN={}\n\
         \n\
         # Settlement app (k8s/settlement-keys.env)\n\
         SEAL_PRIVATE_KEY={}\n\
         SETTLEMENT_TOKEN={}\n\
         BINDING_KEY={}\n\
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
        k.instruction_token.as_str(),
        k.account_token.as_str(),
        k.external_account_token.as_str(),
        k.money_token.as_str(),
        k.binding_key.as_str(),
        k.instruction_token.as_str(),
        k.account_token.as_str(),
        k.external_account_token.as_str(),
        k.money_token.as_str(),
        k.seal_private_key.as_str(),
        k.settlement_token.as_str(),
        k.binding_key.as_str(),
        k.broker_db_password.as_str(),
        k.correspondent_token.as_str(),
    );
}
