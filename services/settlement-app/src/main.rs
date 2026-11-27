//! Settlement app: writes the transaction files sent to the banks. It's the only part
//! of the system that holds the private key (`SEAL_PRIVATE_KEY`), so it's the only place
//! account numbers, IBANs and card numbers are ever decrypted, in memory, while a file
//! is being written.
//!
//! Like the other apps it talks only to the Broker, never to the database; its
//! settlement calls carry `SETTLEMENT_TOKEN`. Its pages are in `pages.rs`, the file
//! formats in `files/`, and finished files go to the outbox (`OUTBOX_DIR`).
//!
//! `settlement-app keygen` prints a fresh set of keys for the Broker and this app, and
//! `settlement-app certgen <dir>` writes the TLS certificates (see `certgen.rs`).

mod certgen;
mod client;
mod files;
mod outbox;
mod pages;

use std::{env, sync::Arc};

use common::webapp::{self, AppInfo, NavLink};
use zeroize::Zeroizing;

use crate::{client::SettlementClient, files::Originator, outbox::Outbox, pages::Settlement};

static APP: AppInfo = AppInfo {
    name: "Settlement",
    slug: "settlement",
    description: "Send instructions to the banks in transaction files.",
    nav: &[NavLink {
        label: "Settlement",
        href: "/",
    }],
    broker_token: "SETTLEMENT_TOKEN",
    admins_only: false,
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
        _ => {}
    }

    let secret = |name: &str| {
        env::var(name).map(Zeroizing::new).map_err(|_| {
            anyhow::anyhow!("{name} must be set (generate keys with `settlement-app keygen`)")
        })
    };
    let setting = |name: &str, default: &str| env::var(name).unwrap_or_else(|_| default.into());

    let opening_key = sealing::OpeningKey::from_base64(&secret("SEAL_PRIVATE_KEY")?)?;
    let token = secret("SETTLEMENT_TOKEN")?;
    let broker_url = setting("BROKER_URL", "http://localhost:8080");
    let originator = Originator {
        name: setting("ORIGINATOR_NAME", "Payment System Test"),
        ach_odfi_routing: setting("ACH_ODFI_ROUTING", "091000019"),
        ach_odfi_name: setting("ACH_ODFI_NAME", "Test Bank"),
        ach_company_id: setting("ACH_COMPANY_ID", "1234567890"),
        bacs_sun: setting("BACS_SUN", "123456"),
        bacs_sort_code: setting("BACS_SORT_CODE", "400000"),
        bacs_account: setting("BACS_ACCOUNT", "12345678"),
    };
    check_originator(&originator)?;
    let outbox = Outbox::new(setting("OUTBOX_DIR", "/outbox"));

    let settlement = Arc::new(Settlement {
        client: SettlementClient::new(&broker_url, Zeroizing::new(token.trim().to_string()))?,
        opening_key,
        outbox,
        originator,
    });
    webapp::run(&APP, pages::routes(settlement)).await
}

/// Catch typos in the originator settings at startup rather than in the first file.
fn check_originator(o: &Originator) -> anyhow::Result<()> {
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    if common::account_rules::routing_number(&o.ach_odfi_routing).is_err() {
        anyhow::bail!("ACH_ODFI_ROUTING must be a valid 9-digit routing number");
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
         # sections must be the same in both. People sign in with their own name and\n\
         # password: create the first admin with `broker add-admin <name>`.\n\
         \n\
         # Broker (k8s/broker-keys.env)\n\
         SEAL_PUBLIC_KEY={}\n\
         FINGERPRINT_KEY={}\n\
         SETTLEMENT_TOKEN={}\n\
         APP_TOKEN={}\n\
         ADMIN_TOKEN={}\n\
         \n\
         # Payments, Transfers, Accounts and Money apps (k8s/web-keys.env)\n\
         APP_TOKEN={}\n\
         \n\
         # Users app (k8s/users-keys.env)\n\
         ADMIN_TOKEN={}\n\
         \n\
         # Settlement app (k8s/settlement-keys.env)\n\
         SEAL_PRIVATE_KEY={}\n\
         SETTLEMENT_TOKEN={}\n\
         \n\
         # Postgres (k8s/secrets.env, or .env for Compose): the Broker's own login, which\n\
         # `broker migrate` sets up. Not the admin password (POSTGRES_PASSWORD).\n\
         BROKER_DB_PASSWORD={}",
        chrono::Utc::now().format("%Y-%m-%d"),
        k.seal_public_key,
        k.fingerprint_key.as_str(),
        k.settlement_token.as_str(),
        k.app_token.as_str(),
        k.admin_token.as_str(),
        k.app_token.as_str(),
        k.admin_token.as_str(),
        k.seal_private_key.as_str(),
        k.settlement_token.as_str(),
        k.broker_db_password.as_str(),
    );
}
