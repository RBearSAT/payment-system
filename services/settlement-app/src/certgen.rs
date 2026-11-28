//! `settlement-app certgen <dir>`: a private certificate authority and the certificates
//! the system's TLS needs, written into `<dir>`:
//!
//! | File                     | Who uses it                                                   |
//! |--------------------------|---------------------------------------------------------------|
//! | `ca.crt`                 | everyone that connects: the apps (`BROKER_CA`), the Broker (Postgres' `sslrootcert`), and your browser if you choose to trust it |
//! | `broker.crt`, `broker.key` | the Broker's HTTPS (`TLS_CERT`, `TLS_KEY`)                  |
//! | `db.crt`, `db.key`       | Postgres                                                      |
//! | `web.crt`, `web.key`     | the Kubernetes Ingress (bank.localhost and the old app hosts) |
//! | `correspondent-mock.crt`, `.key` | the MOCK correspondent bank's HTTPS; the Broker and the Settlement app connect to it |
//! | `<app>.crt`, `<app>.key` | each web app's own HTTPS in Kubernetes (`instruction-app`, `disbursement-app`, `bill-payment-app`, `external-account-app`, `account-app`, `money-app`, `settlement-app`, `identity`, `bank`, and `frontend`, the React frontend's nginx); the Bank, Traefik (to the Bank and the frontend) and the Money hub connect to them |
//!
//! The CA's private key is never written: it signs these certificates and is gone. To
//! renew (they last two years), or if a key leaks, run `certgen` again and replace every
//! file, `ca.crt` included.

use std::{fs, io::Write, path::Path};

use chrono::{Datelike, Months, Utc};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, date_time_ymd,
};

/// How long the certificates last.
const VALID_MONTHS: u32 = 24;

/// The web apps, by Kubernetes Service name. Each gets its own certificate, so one app's
/// key can't impersonate another.
pub const APPS: [&str; 10] = [
    "instruction-app",
    "disbursement-app",
    "bill-payment-app",
    "external-account-app",
    "account-app",
    "money-app",
    "settlement-app",
    "identity",
    "bank",
    "frontend",
];

/// The names each server certificate answers to: Compose and Kubernetes service names,
/// and localhost for `cargo run` and the regression test.
fn servers() -> Vec<(&'static str, Vec<String>)> {
    let service = |name: &str| {
        let mut names: Vec<String> = [
            name.to_string(),
            format!("{name}.payment-system"),
            format!("{name}.payment-system.svc"),
            format!("{name}.payment-system.svc.cluster.local"),
        ]
        .into();
        names.extend(["localhost", "127.0.0.1", "::1"].map(String::from));
        names
    };
    let web = [
        "bank",
        "money",
        "payments",
        "transfers",
        "accounts",
        "settlement",
        "users",
    ]
    .map(|app| format!("{app}.localhost"))
    .to_vec();
    let mut servers = vec![
        ("broker", service("broker")),
        ("db", service("db")),
        ("web", web),
        ("correspondent-mock", service("correspondent-mock")),
    ];
    servers.extend(APPS.map(|app| (app, service(app))));
    servers
}

pub fn run(dir: &Path) -> anyhow::Result<()> {
    let mut names = vec!["ca.crt".to_string()];
    for (name, _) in servers() {
        names.push(format!("{name}.crt"));
        names.push(format!("{name}.key"));
    }
    if let Some(existing) = names.iter().find(|n| dir.join(n).exists()) {
        anyhow::bail!(
            "{} already exists: certgen never overwrites. Use an empty folder, or delete the old files first.",
            dir.join(existing).display()
        );
    }
    fs::create_dir_all(dir)?;

    let today = Utc::now().date_naive();
    // Valid from yesterday, so a clock a little behind doesn't reject a new certificate.
    let from = today.pred_opt().unwrap_or(today);
    let until = today
        .checked_add_months(Months::new(VALID_MONTHS))
        .unwrap_or(today);
    // Month and day always fit in a u8; checked rather than cast all the same.
    let ymd = |d: chrono::NaiveDate| -> anyhow::Result<_> {
        Ok(date_time_ymd(
            d.year(),
            u8::try_from(d.month())?,
            u8::try_from(d.day())?,
        ))
    };
    let (not_before, not_after) = (ymd(from)?, ymd(until)?);
    let dated = |mut p: CertificateParams| {
        p.not_before = not_before;
        p.not_after = not_after;
        p
    };

    let ca_key = KeyPair::generate()?;
    let mut ca = dated(CertificateParams::new(Vec::<String>::new())?);
    ca.distinguished_name
        .push(DnType::CommonName, "Payment System internal CA");
    // It may sign server certificates, but no further CAs.
    ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    let ca_cert = ca.self_signed(&ca_key)?;
    write(dir, "ca.crt", &ca_cert.pem(), false)?;
    let issuer = Issuer::new(ca, ca_key);

    for (name, sans) in servers() {
        let key = KeyPair::generate()?;
        let mut params = dated(CertificateParams::new(sans.clone())?);
        params.distinguished_name.push(DnType::CommonName, &sans[0]);
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        let cert = params.signed_by(&key, &issuer)?;
        write(dir, &format!("{name}.crt"), &cert.pem(), false)?;
        write(dir, &format!("{name}.key"), &key.serialize_pem(), true)?;
    }

    println!(
        "Wrote ca.crt, and a .crt/.key pair for the Broker (broker), Postgres (db), the Ingress \
         (web) and each web app, to {} (valid until {until}).\n\
         The .key files are secrets: keep them out of git (certs/ and k8s/certs/ are ignored).",
        dir.display()
    );
    Ok(())
}

/// Write one file; keys are owner-only on Unix.
fn write(dir: &Path, name: &str, contents: &str, secret: bool) -> anyhow::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(if secret { 0o600 } else { 0o644 });
    }
    #[cfg(not(unix))]
    let _ = secret;
    options
        .open(dir.join(name))?
        .write_all(contents.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_every_file_once() {
        let dir = std::env::temp_dir().join(format!("certgen-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        run(&dir).unwrap();
        for f in [
            "ca.crt",
            "broker.crt",
            "broker.key",
            "db.crt",
            "db.key",
            "web.crt",
            "web.key",
            "instruction-app.crt",
            "instruction-app.key",
            "settlement-app.crt",
            "settlement-app.key",
            "identity.crt",
            "identity.key",
            "bank.crt",
            "bank.key",
            "frontend.crt",
            "frontend.key",
            "correspondent-mock.crt",
            "correspondent-mock.key",
        ] {
            let text = fs::read_to_string(dir.join(f)).unwrap();
            assert!(text.starts_with("-----BEGIN "), "{f}");
        }
        assert!(run(&dir).is_err(), "never overwrites");
        fs::remove_dir_all(&dir).unwrap();
    }
}
