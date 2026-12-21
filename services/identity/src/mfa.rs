//! The second step of signing in: a code from an authenticator app.
//!
//! - **Codes** are TOTP (RFC 6238): HMAC-SHA-256 over 30-second steps, 6 digits, from
//!   `totp-rs`. A code is accepted one step either side of now, for clocks that drift, and
//!   only once: each person's last accepted step is kept, and a code for that step or an
//!   earlier one is refused.
//! - **Secrets** are 32 random bytes, sealed in the database with XChaCha20-Poly1305
//!   under `IDENTITY_TOTP_KEY` ([`SealKey`]), with the user's id as associated data, so a
//!   sealed secret copied onto another user won't open, and a copy of the database or a
//!   backup can't make codes.
//! - **Setup codes** (from an admin, or `identity setup-code`) and **recovery codes** are
//!   16 random characters from a 32-letter alphabet (80 bits), shown once and kept only as
//!   SHA-256. A setup code works for [`SETUP_VALID_DAYS`]; issuing one resets the person's
//!   authenticator. Each recovery code works once.
//!
//! Nothing here says whether a password was right: see `web.rs` for how sign-in keeps
//! the two answers together.

use std::time::{SystemTime, UNIX_EPOCH};

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use totp_rs::{Algorithm, Builder, Totp};
use zeroize::Zeroizing;

/// The issuer an authenticator app shows beside the account name.
pub const ISSUER: &str = "Mock National Bank";
/// How long a setup code works.
pub const SETUP_VALID_DAYS: i64 = 7;
/// Recovery codes made at setup (and each time new ones are made).
pub const RECOVERY_CODES: usize = 10;
/// Length of a new secret.
const SECRET_BYTES: usize = 32;
const STEP_SECONDS: u64 = 30;
/// The letters and digits codes are made of, leaving out the easily confused 0/O and
/// 1/I: 32 of them, so each random byte's low 5 bits pick one without bias.
const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
/// Characters in a setup or recovery code, without its dashes.
pub const CODE_CHARS: usize = 16;
/// The sealed format's first byte.
const SEALED_V1: u8 = 1;

/// Why a sealed secret couldn't be used.
#[derive(Debug)]
pub struct Unsealable;

impl std::fmt::Display for Unsealable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the authenticator secret can't be opened with IDENTITY_TOTP_KEY")
    }
}

/// Identity's key for sealing authenticator secrets in the database.
pub struct SealKey(XChaCha20Poly1305);

impl SealKey {
    /// From `IDENTITY_TOTP_KEY`: 32 bytes, base64url (as `identity keygen` prints it).
    pub fn from_base64(value: &str) -> anyhow::Result<Self> {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let bytes = Zeroizing::new(URL_SAFE_NO_PAD.decode(value.trim()).map_err(|_| {
            anyhow::anyhow!(
                "IDENTITY_TOTP_KEY isn't base64url (generate one with `identity keygen`)"
            )
        })?);
        let cipher = XChaCha20Poly1305::new_from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("IDENTITY_TOTP_KEY must be 32 bytes"))?;
        Ok(Self(cipher))
    }

    fn aad(user_id: i64) -> Vec<u8> {
        let mut aad = b"paysys-totp-v1:".to_vec();
        aad.extend_from_slice(&user_id.to_be_bytes());
        aad
    }

    /// Seal `secret` for `user_id`: version ‖ 24-byte random nonce ‖ ciphertext and tag.
    pub fn seal(&self, user_id: i64, secret: &[u8]) -> Result<Vec<u8>, Unsealable> {
        let mut nonce = [0u8; 24];
        getrandom::fill(&mut nonce).map_err(|_| Unsealable)?;
        let aad = Self::aad(user_id);
        let sealed = self
            .0
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: secret,
                    aad: &aad,
                },
            )
            .map_err(|_| Unsealable)?;
        let mut out = Vec::with_capacity(1 + nonce.len() + sealed.len());
        out.push(SEALED_V1);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    /// Open what [`seal`](Self::seal) made for the same `user_id`.
    pub fn open(&self, user_id: i64, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, Unsealable> {
        let (&version, rest) = sealed.split_first().ok_or(Unsealable)?;
        if version != SEALED_V1 || rest.len() < 24 + 16 {
            return Err(Unsealable);
        }
        let (nonce, ciphertext) = rest.split_at(24);
        let nonce: [u8; 24] = nonce.try_into().map_err(|_| Unsealable)?;
        let aad = Self::aad(user_id);
        self.0
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: ciphertext,
                    aad: &aad,
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| Unsealable)
    }
}

/// A fresh secret for an authenticator.
pub fn new_secret() -> Zeroizing<Vec<u8>> {
    let mut bytes = Zeroizing::new(vec![0u8; SECRET_BYTES]);
    getrandom::fill(&mut bytes).expect("the operating system's random numbers");
    bytes
}

fn totp(secret: &[u8], account: &str) -> Result<Totp, String> {
    Builder::new()
        .with_algorithm(Algorithm::SHA256)
        .with_digits(6)
        .with_skew(1)
        .with_step_duration(STEP_SECONDS)
        .with_secret(secret)
        .with_issuer(Some(ISSUER))
        .with_account_name(account)
        .build()
        .map_err(|e| e.to_string())
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// The step a 6-digit `code` is right for, near `at` (seconds since 1970), if any.
pub fn check_at(secret: &[u8], code: &str, at: u64) -> Option<i64> {
    if !is_six_digits(code) {
        return None;
    }
    // The account name isn't part of the code: any valid one will do here.
    let totp = totp(secret, "x").ok()?;
    totp.check(code, at)
        .and_then(|step| i64::try_from(step).ok())
}

/// The step a 6-digit `code` is right for now, if any.
pub fn check_now(secret: &[u8], code: &str) -> Option<i64> {
    check_at(secret, code, now_seconds())
}

/// What an app scans: `otpauth://totp/…` for `account`, with the secret, SHA256, 6 digits
/// and 30 seconds spelled out.
pub fn otpauth_url(secret: &[u8], account: &str) -> Result<String, String> {
    totp(secret, account)?.to_url().map_err(|e| e.to_string())
}

/// The secret in base32 (RFC 4648, no padding), in groups of four, for typing in.
pub fn secret_for_typing(secret: &[u8]) -> String {
    let plain = base32_no_pad(secret);
    plain
        .as_bytes()
        .chunks(4)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

fn base32_no_pad(bytes: &[u8]) -> String {
    const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let (mut buffer, mut bits) = (0u32, 0u32);
    for &b in bytes {
        buffer = (buffer << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(B32[((buffer >> bits) & 31) as usize]));
        }
    }
    if bits > 0 {
        out.push(char::from(B32[((buffer << (5 - bits)) & 31) as usize]));
    }
    out
}

/// The QR code of `url`, as an inline `<svg>` (no XML declaration), sized by CSS.
pub fn qr_svg(url: &str) -> Result<String, String> {
    use qrcode::{EcLevel, QrCode, render::svg};
    let code = QrCode::with_error_correction_level(url.as_bytes(), EcLevel::M)
        .map_err(|e| e.to_string())?;
    let svg = code
        .render::<svg::Color>()
        .min_dimensions(220, 220)
        .quiet_zone(true)
        .build();
    let start = svg.find("<svg").ok_or("no <svg> in the QR code")?;
    Ok(svg[start..].replacen(
        "<svg ",
        r#"<svg class="qr" role="img" aria-label="QR code to scan" "#,
        1,
    ))
}

fn is_six_digits(s: &str) -> bool {
    s.len() == 6 && s.bytes().all(|b| b.is_ascii_digit())
}

/// A code as typed, tidied: spaces and dashes dropped, letters uppercased. Anything over
/// 64 characters isn't a code at all.
pub fn normalize(typed: &str) -> Option<String> {
    if typed.chars().count() > 64 {
        return None;
    }
    let tidy: String = typed
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (!tidy.is_empty()).then_some(tidy)
}

/// What kind of code a tidied one could be.
#[derive(Debug, PartialEq, Eq)]
pub enum Shape {
    /// Six digits: from the app.
    Totp,
    /// Sixteen of [`ALPHABET`]: a setup or recovery code.
    Long,
    Neither,
}

pub fn shape(tidy: &str) -> Shape {
    if is_six_digits(tidy) {
        Shape::Totp
    } else if tidy.len() == CODE_CHARS && tidy.bytes().all(|b| ALPHABET.contains(&b)) {
        Shape::Long
    } else {
        Shape::Neither
    }
}

/// A new setup or recovery code, as shown: `ABCD-EFGH-JKMN-PQRS`.
pub fn new_long_code() -> Zeroizing<String> {
    let mut bytes = Zeroizing::new([0u8; CODE_CHARS]);
    getrandom::fill(&mut *bytes).expect("the operating system's random numbers");
    let chars: Vec<char> = bytes
        .iter()
        .map(|b| char::from(ALPHABET[usize::from(b & 31)]))
        .collect();
    Zeroizing::new(
        chars
            .chunks(4)
            .map(|c| c.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("-"),
    )
}

/// What's kept of a setup or recovery code (tidied first, so dashes and case don't matter).
pub fn long_code_hash(code: &str) -> Vec<u8> {
    let tidy = normalize(code).unwrap_or_default();
    let mut h = Sha256::new();
    h.update(b"paysys-code-v1:");
    h.update(tidy.as_bytes());
    h.finalize().to_vec()
}

/// Codes may be used again: for the regression suite only, which signs the same people
/// in many times a minute. Only a debug build reads `IDENTITY_TOTP_ALLOW_REUSE=1`; a
/// release build never allows it.
pub fn reuse_allowed() -> bool {
    #[cfg(debug_assertions)]
    {
        std::env::var("IDENTITY_TOTP_ALLOW_REUSE").is_ok_and(|v| v == "1")
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

// ---- The database ----

/// One person's second factors, as sign-in needs them.
#[derive(sqlx::FromRow)]
pub struct Factors {
    pub totp_secret: Option<Vec<u8>>,
    pub setup_code_hash: Option<Vec<u8>>,
    /// The setup code hasn't expired.
    pub setup_live: bool,
}

pub async fn factors(
    conn: &mut PgConnection,
    user_id: i64,
) -> Result<Option<Factors>, sqlx::Error> {
    sqlx::query_as::<_, Factors>(
        "SELECT totp_secret, setup_code_hash,
                COALESCE(setup_code_expires > now(), false) AS setup_live
         FROM users WHERE id = $1",
    )
    .bind(user_id)
    .fetch_optional(conn)
    .await
}

/// Use step `step` of `user_id`'s authenticator: false when it (or a later one) was
/// already used, unless [`reuse_allowed`].
pub async fn use_step(
    conn: &mut PgConnection,
    user_id: i64,
    step: i64,
) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query(
        "UPDATE users SET totp_last_step = GREATEST(COALESCE(totp_last_step, 0), $2)
         WHERE id = $1 AND totp_secret IS NOT NULL
           AND ($3 OR totp_last_step IS NULL OR totp_last_step < $2)",
    )
    .bind(user_id)
    .bind(step)
    .bind(reuse_allowed())
    .execute(conn)
    .await?
    .rows_affected()
        == 1)
}

/// The unused recovery code of `user_id`'s with this hash, if any (nothing is changed).
pub async fn find_recovery(
    conn: &mut PgConnection,
    user_id: i64,
    hash: &[u8],
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM recovery_codes WHERE user_id = $1 AND code_hash = $2 AND used_at IS NULL",
    )
    .bind(user_id)
    .bind(hash)
    .fetch_optional(conn)
    .await
}

/// Use recovery code `id`: false if it was used meanwhile. Returns how many are left.
pub async fn use_recovery(conn: &mut PgConnection, id: i64) -> Result<Option<i64>, sqlx::Error> {
    let user: Option<i64> = sqlx::query_scalar(
        "UPDATE recovery_codes SET used_at = now() WHERE id = $1 AND used_at IS NULL
         RETURNING user_id",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    match user {
        Some(user_id) => Ok(Some(recovery_left(conn, user_id).await?)),
        None => Ok(None),
    }
}

pub async fn recovery_left(conn: &mut PgConnection, user_id: i64) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT count(*) FROM recovery_codes WHERE user_id = $1 AND used_at IS NULL")
        .bind(user_id)
        .fetch_one(conn)
        .await
}

/// Replace `user_id`'s recovery codes with [`RECOVERY_CODES`] new ones, returned as shown.
pub async fn new_recovery_codes(
    conn: &mut PgConnection,
    user_id: i64,
) -> Result<Vec<Zeroizing<String>>, sqlx::Error> {
    sqlx::query("DELETE FROM recovery_codes WHERE user_id = $1")
        .bind(user_id)
        .execute(&mut *conn)
        .await?;
    let mut codes = Vec::with_capacity(RECOVERY_CODES);
    for _ in 0..RECOVERY_CODES {
        let code = new_long_code();
        sqlx::query("INSERT INTO recovery_codes (user_id, code_hash) VALUES ($1, $2)")
            .bind(user_id)
            .bind(long_code_hash(&code))
            .execute(&mut *conn)
            .await?;
        codes.push(code);
    }
    Ok(codes)
}

/// Reset `user_id`'s authenticator and give them a new setup code (returned as shown):
/// their secret and recovery codes are gone, and any sign-in of theirs that's waiting
/// is cancelled. The caller ends their sessions and writes the audit row. Also returns
/// when the code stops working (UTC, for people).
pub async fn issue_setup_code(
    conn: &mut PgConnection,
    user_id: i64,
) -> Result<(Zeroizing<String>, String), sqlx::Error> {
    let code = new_long_code();
    let until: String = sqlx::query_scalar(
        "UPDATE users SET totp_secret = NULL, totp_since = NULL, totp_last_step = NULL,
             setup_code_hash = $2,
             setup_code_expires = now() + make_interval(days => $3::int),
             updated_at = now()
         WHERE id = $1
         RETURNING to_char(setup_code_expires AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI \"UTC\"')",
    )
    .bind(user_id)
    .bind(long_code_hash(&code))
    .bind(i32::try_from(SETUP_VALID_DAYS).unwrap_or(7))
    .fetch_one(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM recovery_codes WHERE user_id = $1")
        .bind(user_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM pending_sign_ins WHERE user_id = $1")
        .bind(user_id)
        .execute(&mut *conn)
        .await?;
    Ok((code, until))
}

/// Finish setting up: the sealed secret becomes `user_id`'s, `step` counts as used, the
/// setup code (`setup_hash`, which must still be theirs and unexpired) is spent, and new
/// recovery codes are made and returned. `None` if the setup code or their password (set at
/// `as_of`) changed meanwhile, or they were disabled.
pub async fn finish_setup(
    conn: &mut PgConnection,
    user_id: i64,
    sealed: &[u8],
    setup_hash: &[u8],
    step: i64,
    as_of: chrono::DateTime<chrono::Utc>,
) -> Result<Option<Vec<Zeroizing<String>>>, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE users SET totp_secret = $2, totp_since = now(), totp_last_step = $4,
             setup_code_hash = NULL, setup_code_expires = NULL, updated_at = now()
         WHERE id = $1 AND setup_code_hash = $3 AND setup_code_expires > now()
           AND active AND password_changed_at = $5",
    )
    .bind(user_id)
    .bind(sealed)
    .bind(setup_hash)
    .bind(step)
    .bind(as_of)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        == 1;
    if !done {
        return Ok(None);
    }
    Ok(Some(new_recovery_codes(conn, user_id).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> SealKey {
        SealKey::from_base64("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8").unwrap()
    }

    #[test]
    fn sealed_secrets_open_only_for_their_user() {
        let k = key();
        let secret = new_secret();
        let sealed = k.seal(7, &secret).unwrap();
        assert_eq!(*k.open(7, &sealed).unwrap(), *secret);
        assert!(k.open(8, &sealed).is_err(), "bound to the user");
        let mut bent = sealed.clone();
        let last = bent.len() - 1;
        bent[last] ^= 1;
        assert!(k.open(7, &bent).is_err(), "tampering is found");
        assert!(k.open(7, &[]).is_err());
        assert_ne!(
            k.seal(7, &secret).unwrap(),
            sealed,
            "a fresh nonce each time"
        );
        let other = SealKey::from_base64("ERERERERERERERERERERERERERERERERERERERERERE").unwrap();
        assert!(other.open(7, &sealed).is_err(), "another key can't open it");
    }

    #[test]
    fn keys_must_be_32_bytes_of_base64url() {
        assert!(SealKey::from_base64("short").is_err());
        assert!(SealKey::from_base64("not base64 at all!").is_err());
    }

    // RFC 6238 appendix B, SHA-256: the 32-byte seed "12345678901234567890123456789012".
    // Its 8-digit codes end in these 6 digits.
    #[test]
    fn rfc_6238_sha256_vectors() {
        let seed = b"12345678901234567890123456789012";
        for (time, code) in [
            (59u64, "119246"),
            (1_111_111_109, "084774"),
            (1_234_567_890, "819424"),
            (2_000_000_000, "698825"),
        ] {
            assert_eq!(
                check_at(seed, code, time),
                Some((time / 30) as i64),
                "at {time}"
            );
        }
    }

    #[test]
    fn a_code_is_good_one_step_either_side_and_no_further() {
        let seed = b"12345678901234567890123456789012";
        // 119246 is the code for step 1 (59 s).
        assert_eq!(check_at(seed, "119246", 59), Some(1));
        assert_eq!(check_at(seed, "119246", 59 + 30), Some(1));
        assert_eq!(check_at(seed, "119246", 0), Some(1));
        assert_eq!(check_at(seed, "119246", 59 + 60), None);
        assert_eq!(check_at(seed, "119247", 59), None);
        assert_eq!(check_at(seed, "11924", 59), None);
        assert_eq!(check_at(seed, "1192466", 59), None);
        assert_eq!(check_at(seed, "abcdef", 59), None);
    }

    #[test]
    fn long_codes() {
        let a = new_long_code();
        let b = new_long_code();
        assert_ne!(*a, *b);
        assert_eq!(a.len(), CODE_CHARS + 3);
        let tidy = normalize(&a).unwrap();
        assert_eq!(shape(&tidy), Shape::Long);
        // Dashes, spaces and case don't matter.
        let typed = a.to_lowercase().replace('-', " ");
        assert_eq!(long_code_hash(&typed), long_code_hash(&a));
        assert_ne!(long_code_hash(&a), long_code_hash(&b));
        assert_eq!(long_code_hash(&a).len(), 32);
    }

    #[test]
    fn shapes() {
        assert_eq!(shape(&normalize(" 123 456 ").unwrap()), Shape::Totp);
        assert_eq!(shape("12345"), Shape::Neither);
        assert_eq!(shape("ABCDEFGHJKLMNPQR"), Shape::Long);
        assert_eq!(
            shape("ABCDEFGHJKLMNPQ0"),
            Shape::Neither,
            "0 isn't in the alphabet"
        );
        assert_eq!(normalize(""), None);
        assert_eq!(normalize(&"1".repeat(65)), None);
    }

    #[test]
    fn the_alphabet_has_32_different_letters() {
        let mut seen = ALPHABET.to_vec();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), 32);
    }

    #[test]
    fn base32_matches_rfc_4648() {
        assert_eq!(base32_no_pad(b"foobar"), "MZXW6YTBOI");
        assert_eq!(base32_no_pad(b"f"), "MY");
        assert_eq!(secret_for_typing(b"foobar"), "MZXW 6YTB OI");
    }

    #[test]
    fn the_url_says_sha256() {
        let url = otpauth_url(&new_secret(), "alice").unwrap();
        assert!(url.starts_with("otpauth://totp/"), "{url}");
        assert!(url.contains("algorithm=SHA256"), "{url}");
        assert!(url.contains("alice"), "{url}");
        let svg = qr_svg(&url).unwrap();
        assert!(svg.starts_with("<svg class=\"qr\""), "{}", &svg[..40]);
        assert!(!svg.contains("<?xml") && !svg.contains("style="));
    }
}
