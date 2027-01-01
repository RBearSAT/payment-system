//! `settlement-app certgen <dir>`: a private certificate authority and the certificates
//! the system's TLS needs, written into `<dir>`:
//!
//! | File                     | Who uses it                                                   |
//! |--------------------------|---------------------------------------------------------------|
//! | `ca.crt`                 | everyone that connects: the apps (`BROKER_CA`), the Broker (Postgres' `sslrootcert`), and your browser if you choose to trust it |
//! | `ca.key`                 | **only `certgen renew`**: the CA's private key. Never given to a service |
//! | `broker.crt`, `broker.key` | the Broker's HTTPS (`TLS_CERT`, `TLS_KEY`)                  |
//! | `db.crt`, `db.key`       | Postgres                                                      |
//! | `web.crt`, `web.key`     | the Kubernetes Ingress (bank.localhost, the old app hosts, and bank.home.arpa for a cluster on your home network) |
//! | `correspondent-mock.crt`, `.key` | the MOCK correspondent bank's HTTPS; the Broker and the Settlement app connect to it |
//! | `<app>.crt`, `<app>.key` | each web app's own HTTPS in Kubernetes and Compose (`instruction-app`, `external-account-app`, `account-app`, `money-app`, `settlement-app`, `identity`, `bank`, and `frontend`, the React frontend's nginx); the Bank, Traefik (to the Bank and the frontend) and the Money hub connect to them |
//!
//! The CA lasts ten years and its key is kept, so `certgen renew <dir> [name ...]` issues
//! the named certificates again (every one, if none is named) from the same CA: a new
//! service, a renewal (they last two years) or a leaked service key needs no new CA, and
//! a browser that trusts `ca.crt` keeps trusting it. Only a leaked `ca.key` needs a new
//! CA: `certgen` into an empty folder, and replace every file.

use std::{fs, io::Write, path::Path};

use chrono::{Datelike, Months, NaiveDate, Utc};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, PublicKeyData, date_time_ymd,
};

/// A key for a certificate, the CA's or a service's: ECDSA P-256, named here because rcgen's
/// own default changes (0.14.11 made it P-384).
fn new_key() -> Result<KeyPair, rcgen::Error> {
    KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
}

/// How long the service certificates last.
const VALID_MONTHS: u32 = 24;
/// How long the CA lasts (its key is kept, so it outlives several renewals).
const CA_VALID_MONTHS: u32 = 120;

/// The web apps, by Kubernetes Service name. Each gets its own certificate, so one app's
/// key can't impersonate another.
pub const APPS: [&str; 8] = [
    "instruction-app",
    "external-account-app",
    "account-app",
    "money-app",
    "settlement-app",
    "identity",
    "bank",
    "frontend",
];

/// The Bank's address on a home network, when the cluster runs on another computer
/// (k8s-lan/). The Ingress certificate (`web`) answers to it as well.
pub const LAN_HOST: &str = "bank.home.arpa";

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
    let mut web = [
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
    // The Bank on a home network (k8s-lan/): `home.arpa` is reserved for that
    // (RFC 8375), so the name can't belong to anyone else's site.
    web.push(LAN_HOST.to_string());
    let mut servers = vec![
        ("broker", service("broker")),
        ("db", service("db")),
        ("web", web),
        ("correspondent-mock", service("correspondent-mock")),
    ];
    servers.extend(APPS.map(|app| (app, service(app))));
    servers
}

/// Valid from `from` to `until`. Month and day always fit in a u8; checked rather than
/// cast.
fn set_dates(p: &mut CertificateParams, from: NaiveDate, until: NaiveDate) -> anyhow::Result<()> {
    let ymd = |d: NaiveDate| -> anyhow::Result<_> {
        Ok(date_time_ymd(
            d.year(),
            u8::try_from(d.month())?,
            u8::try_from(d.day())?,
        ))
    };
    p.not_before = ymd(from)?;
    p.not_after = ymd(until)?;
    Ok(())
}

/// From yesterday (so a clock a little behind doesn't reject a new certificate) for
/// `months`, but never past `cap` (the CA's own end).
fn validity(months: u32, cap: Option<NaiveDate>) -> (NaiveDate, NaiveDate) {
    let today = Utc::now().date_naive();
    let from = today.pred_opt().unwrap_or(today);
    let until = today
        .checked_add_months(Months::new(months))
        .unwrap_or(today);
    (from, cap.map_or(until, |c| until.min(c)))
}

/// `certgen <dir>`: a new CA, its key, and every certificate, into a folder that has
/// none of them.
pub fn run(dir: &Path) -> anyhow::Result<()> {
    let mut names = vec!["ca.crt".to_string(), "ca.key".to_string()];
    for (name, _) in servers() {
        names.push(format!("{name}.crt"));
        names.push(format!("{name}.key"));
    }
    if let Some(existing) = names.iter().find(|n| dir.join(n).exists()) {
        anyhow::bail!(
            "{} already exists: certgen never overwrites. To issue certificates again from \
             this CA, use `certgen renew {}`; for a new CA, use an empty folder.",
            dir.join(existing).display(),
            dir.display()
        );
    }
    fs::create_dir_all(dir)?;

    let (from, until) = validity(CA_VALID_MONTHS, None);
    let ca_key = new_key()?;
    let mut ca = CertificateParams::new(Vec::<String>::new())?;
    set_dates(&mut ca, from, until)?;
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
    write(dir, "ca.crt", &ca_cert.pem(), true, false)?;
    write(dir, "ca.key", &ca_key.serialize_pem(), true, true)?;
    let issuer = Issuer::new(ca, ca_key);

    let all: Vec<_> = servers().into_iter().map(|(n, _)| n).collect();
    let until_leaf = issue(dir, &issuer, until, &all, true)?;
    println!(
        "Wrote ca.crt and ca.key (the CA, valid until {until}), and a .crt/.key pair for the \
         Broker (broker), Postgres (db), the Ingress (web) and each web app, to {} (valid \
         until {until_leaf}).\n\
         The .key files are secrets: keep them out of git (certs/ and k8s/certs/ are \
         ignored). ca.key is for `certgen renew` only: never give it to a service.",
        dir.display()
    );
    Ok(())
}

/// `certgen renew <dir> [name ...]`: the named certificates (every one if none is named)
/// issued again from the CA in `dir`, replacing the old ones. `ca.crt` is untouched.
pub fn renew(dir: &Path, names: &[String]) -> anyhow::Result<()> {
    let (crt, key) = (dir.join("ca.crt"), dir.join("ca.key"));
    if !key.exists() {
        anyhow::bail!(
            "{} isn't there: this CA was made by an older certgen, which threw its key away. \
             Make a new CA with `certgen <empty folder>`, replace every file, and trust the \
             new ca.crt.",
            key.display()
        );
    }
    let ca_pem = fs::read_to_string(&crt)
        .map_err(|e| anyhow::anyhow!("can't read {}: {e}", crt.display()))?;
    let ca_key = KeyPair::from_pem(&fs::read_to_string(&key)?)
        .map_err(|e| anyhow::anyhow!("{} isn't a key: {e}", key.display()))?;
    let ca_until = check_ca(&ca_pem, &ca_key)?;
    let issuer = Issuer::from_ca_cert_pem(&ca_pem, ca_key)?;

    let known: Vec<_> = servers().into_iter().map(|(n, _)| n).collect();
    let chosen: Vec<&str> = if names.is_empty() {
        known.clone()
    } else {
        let mut chosen = Vec::new();
        for name in names {
            let Some(n) = known.iter().find(|k| **k == name.as_str()) else {
                anyhow::bail!(
                    "there's no certificate called {name}; they are: {}",
                    known.join(", ")
                );
            };
            if !chosen.contains(n) {
                chosen.push(*n);
            }
        }
        chosen
    };
    let until = issue(dir, &issuer, ca_until, &chosen, false)?;
    println!(
        "Issued again from the CA in {} (valid until {ca_until}): {} (valid until {until}).\n\
         ca.crt is unchanged: whoever trusts it trusts these. Restart (or, in Kubernetes, \
         re-apply) whatever uses them.",
        dir.display(),
        chosen.join(", ")
    );
    if until < validity(VALID_MONTHS, None).1 {
        println!(
            "The CA ends before the usual two years: make a new CA before {ca_until} \
             (`certgen <empty folder>`)."
        );
    }
    Ok(())
}

/// The CA's end date, once `ca.crt` is checked: a CA, still valid, and the certificate
/// of `key` (so what's signed chains to the `ca.crt` everyone trusts).
fn check_ca(pem: &str, key: &KeyPair) -> anyhow::Result<NaiveDate> {
    let (_, parsed) = x509_parser::pem::parse_x509_pem(pem.as_bytes())
        .map_err(|_| anyhow::anyhow!("ca.crt isn't a certificate"))?;
    let cert = parsed
        .parse_x509()
        .map_err(|_| anyhow::anyhow!("ca.crt isn't a certificate"))?;
    if !cert.is_ca() {
        anyhow::bail!("ca.crt isn't a CA certificate");
    }
    if cert.public_key().raw != key.subject_public_key_info().as_slice() {
        anyhow::bail!("ca.key isn't the key of ca.crt: they come from different certgen runs");
    }
    let end = cert.validity().not_after.timestamp();
    let end = chrono::DateTime::from_timestamp(end, 0)
        .ok_or_else(|| anyhow::anyhow!("ca.crt's end date can't be read"))?
        .date_naive();
    if end <= Utc::now().date_naive() {
        anyhow::bail!("the CA ended on {end}: make a new one with `certgen <empty folder>`");
    }
    Ok(end)
}

/// Issue each of `names` from `issuer`, never past `cap`. `fresh`: the files must not
/// exist yet; otherwise each replaces the old one (written beside it, then renamed in).
/// When they end.
fn issue(
    dir: &Path,
    issuer: &Issuer<'_, KeyPair>,
    cap: NaiveDate,
    names: &[&str],
    fresh: bool,
) -> anyhow::Result<NaiveDate> {
    let (from, until) = validity(VALID_MONTHS, Some(cap));
    for (name, sans) in servers().into_iter().filter(|(n, _)| names.contains(n)) {
        let key = new_key()?;
        let mut params = CertificateParams::new(sans.clone())?;
        set_dates(&mut params, from, until)?;
        params.distinguished_name.push(DnType::CommonName, &sans[0]);
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        let cert = params.signed_by(&key, issuer)?;
        write(
            dir,
            &format!("{name}.key"),
            &key.serialize_pem(),
            fresh,
            true,
        )?;
        write(dir, &format!("{name}.crt"), &cert.pem(), fresh, false)?;
    }
    Ok(until)
}

/// Write one file; keys are owner-only on Unix. `fresh`: it mustn't exist yet.
/// Otherwise it replaces the old one whole: written beside it, then renamed over it.
fn write(dir: &Path, name: &str, contents: &str, fresh: bool, secret: bool) -> anyhow::Result<()> {
    let target = dir.join(name);
    let path = if fresh {
        target.clone()
    } else {
        dir.join(format!(".{name}.tmp"))
    };
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(if secret { 0o600 } else { 0o644 });
    }
    #[cfg(not(unix))]
    let _ = secret;
    if !fresh {
        let _ = fs::remove_file(&path);
    }
    let mut f = options.open(&path)?;
    f.write_all(contents.as_bytes())?;
    f.sync_all()?;
    if !fresh {
        fs::rename(&path, &target)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("certgen-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn parse(dir: &Path, name: &str) -> (Vec<u8>, Vec<u8>, Vec<u8>, i64) {
        let pem = fs::read(dir.join(name)).unwrap();
        let (_, p) = x509_parser::pem::parse_x509_pem(&pem).unwrap();
        let c = p.parse_x509().unwrap();
        (
            c.issuer().as_raw().to_vec(),
            c.subject().as_raw().to_vec(),
            c.public_key().raw.to_vec(),
            c.validity().not_after.timestamp(),
        )
    }

    /// Whether `dir/name` is signed by the key in `dir/ca.crt`.
    fn signed_by_ca(dir: &Path, name: &str) -> bool {
        let ca_pem = fs::read(dir.join("ca.crt")).unwrap();
        let (_, ca) = x509_parser::pem::parse_x509_pem(&ca_pem).unwrap();
        let ca = ca.parse_x509().unwrap();
        let pem = fs::read(dir.join(name)).unwrap();
        let (_, p) = x509_parser::pem::parse_x509_pem(&pem).unwrap();
        let c = p.parse_x509().unwrap();
        c.verify_signature(Some(ca.public_key())).is_ok()
    }

    #[test]
    fn the_ingress_answers_on_the_home_network_too() {
        let web = servers().into_iter().find(|(n, _)| *n == "web").unwrap().1;
        assert_eq!(web[0], "bank.localhost", "the certificate's common name");
        assert!(web.iter().any(|n| n == LAN_HOST));
        let dir = folder("lan");
        run(&dir).unwrap();
        let pem = fs::read(dir.join("web.crt")).unwrap();
        let (_, p) = x509_parser::pem::parse_x509_pem(&pem).unwrap();
        let c = p.parse_x509().unwrap();
        let sans = c.subject_alternative_name().unwrap().unwrap();
        assert!(sans.value.general_names.iter().any(|g| matches!(
            g,
            x509_parser::extensions::GeneralName::DNSName(d) if *d == LAN_HOST
        )));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Whatever rcgen's default is, when they're made and when they're renewed.
    #[test]
    fn every_key_is_p256() {
        let dir = folder("p256");
        let check = || {
            let mut keys = 0;
            for f in fs::read_dir(&dir).unwrap() {
                let path = f.unwrap().path();
                if path.extension().is_some_and(|e| e == "key") {
                    let key = KeyPair::from_pem(&fs::read_to_string(&path).unwrap()).unwrap();
                    assert_eq!(key.algorithm(), &PKCS_ECDSA_P256_SHA256, "{path:?}");
                    keys += 1;
                }
            }
            assert!(keys > APPS.len(), "{keys} keys");
        };
        run(&dir).unwrap();
        check();
        renew(&dir, &[]).unwrap();
        check();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writes_every_file_once() {
        let dir = folder("test");
        run(&dir).unwrap();
        for f in [
            "ca.crt",
            "ca.key",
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
        assert!(signed_by_ca(&dir, "broker.crt"));
        let (_, _, _, ca_end) = parse(&dir, "ca.crt");
        let (_, _, _, leaf_end) = parse(&dir, "broker.crt");
        assert!(
            ca_end - leaf_end > 7 * 365 * 86_400,
            "the CA outlives its certificates"
        );
        let e = run(&dir).unwrap_err().to_string();
        assert!(
            e.contains("never overwrites") && e.contains("certgen renew"),
            "{e}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn renew_issues_again_from_the_same_ca() {
        let dir = folder("renew");
        run(&dir).unwrap();
        let ca_before = fs::read(dir.join("ca.crt")).unwrap();
        let (_, _, broker_key, _) = parse(&dir, "broker.crt");
        let db_before = fs::read(dir.join("db.crt")).unwrap();

        renew(&dir, &["broker".into(), "broker".into()]).unwrap();
        assert_eq!(
            fs::read(dir.join("ca.crt")).unwrap(),
            ca_before,
            "ca.crt unchanged"
        );
        let (issuer, _, new_key, _) = parse(&dir, "broker.crt");
        let (_, ca_subject, _, _) = parse(&dir, "ca.crt");
        assert_ne!(new_key, broker_key, "a new key");
        assert_eq!(issuer, ca_subject);
        assert!(
            signed_by_ca(&dir, "broker.crt"),
            "chains to the same ca.crt"
        );
        let key = KeyPair::from_pem(&fs::read_to_string(dir.join("broker.key")).unwrap()).unwrap();
        assert_eq!(
            key.subject_public_key_info(),
            new_key,
            "its .key is the new one"
        );
        assert_eq!(
            fs::read(dir.join("db.crt")).unwrap(),
            db_before,
            "only what was named"
        );

        renew(&dir, &[]).unwrap();
        assert_ne!(
            fs::read(dir.join("db.crt")).unwrap(),
            db_before,
            "none named: all"
        );
        assert!(signed_by_ca(&dir, "db.crt"));
        let left: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(left.is_empty(), "no temporary file left: {left:?}");

        let e = renew(&dir, &["nope".into()]).unwrap_err().to_string();
        assert!(
            e.contains("no certificate called nope") && e.contains("broker"),
            "{e}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn renew_refuses_a_ca_it_cant_use() {
        let (a, b) = (folder("ca-a"), folder("ca-b"));
        run(&a).unwrap();
        run(&b).unwrap();
        // Another run's key: what it signed wouldn't chain to this ca.crt.
        fs::copy(b.join("ca.key"), a.join("ca.key")).unwrap();
        let e = renew(&a, &[]).unwrap_err().to_string();
        assert!(e.contains("isn't the key of ca.crt"), "{e}");
        // An older certgen's folder: no key.
        fs::remove_file(a.join("ca.key")).unwrap();
        let e = renew(&a, &[]).unwrap_err().to_string();
        assert!(e.contains("older certgen"), "{e}");
        // A service certificate isn't a CA.
        fs::copy(b.join("broker.crt"), b.join("ca.crt")).unwrap();
        let e = renew(&b, &[]).unwrap_err().to_string();
        assert!(e.contains("isn't a CA"), "{e}");
        fs::remove_dir_all(&a).unwrap();
        fs::remove_dir_all(&b).unwrap();
    }

    #[test]
    fn certificates_never_outlast_the_ca() {
        let soon = Utc::now().date_naive() + chrono::Days::new(30);
        let (_, until) = validity(VALID_MONTHS, Some(soon));
        assert_eq!(until, soon);
        let (_, until) = validity(VALID_MONTHS, None);
        assert!(until > soon);
    }
}
