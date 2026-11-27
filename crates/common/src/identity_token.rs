//! Identity tokens: Identity's signed word for who is acting.
//!
//! When a component checks a session, Identity answers with a short-lived token naming
//! the person and their role, signed with its private key. The component passes it on
//! with every change it asks of the Broker, which checks it with Identity's **public**
//! key. A component can therefore act for the person signed in to it, but can't make up
//! a name: it has no key to sign one with.
//!
//! The format is PASETO v4.public: Ed25519 signatures, one fixed algorithm, so there's
//! no "alg" field to tamper with. A token carries `iss` = `identity`, `sub` = the user,
//! `aud` = who it's for, `role`, and `iat`, `nbf` and `exp` [`LIFETIME`] apart.
//!
//! Keys come from `identity keygen`: `IDENTITY_SIGNING_KEY` (Identity only) and
//! `IDENTITY_PUBLIC_KEY` (whoever checks tokens).

use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use chrono::{DateTime, Utc};
use pasetors::{
    Public,
    claims::{Claims, ClaimsValidationRules},
    keys::{AsymmetricKeyPair, AsymmetricPublicKey, AsymmetricSecretKey, Generate},
    public,
    token::UntrustedToken,
    version4::V4,
};
use zeroize::Zeroizing;

use crate::users::{Role, valid_name};

/// How long a token is good for: long enough for one request to reach the Broker,
/// short enough that a disabled user's token is soon useless.
pub const LIFETIME: Duration = Duration::from_secs(60);
/// Allowance for clocks that disagree a little.
const CLOCK_SKEW: Duration = Duration::from_secs(5);
/// Every token's issuer.
pub const ISSUER: &str = "identity";
/// The audience of tokens meant for the Broker.
pub const BROKER: &str = "broker";
/// The header a token travels in.
pub const HEADER: &str = "x-identity-token";

/// Who a token says is acting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub user: String,
    pub role: Role,
}

/// Identity's private key, for signing.
pub struct Signer {
    key: AsymmetricSecretKey<V4>,
}

impl Signer {
    /// From `IDENTITY_SIGNING_KEY`: base64 of the 64-byte Ed25519 key (seed, then public key).
    pub fn from_base64(encoded: &str) -> anyhow::Result<Self> {
        let bytes = Zeroizing::new(
            BASE64
                .decode(encoded.trim())
                .map_err(|_| anyhow::anyhow!("IDENTITY_SIGNING_KEY isn't base64"))?,
        );
        let key = AsymmetricSecretKey::<V4>::from(&bytes)
            .map_err(|_| anyhow::anyhow!("IDENTITY_SIGNING_KEY isn't a 64-byte Ed25519 key"))?;
        // The second half must be the first half's public key, or every token it signs
        // would fail to verify.
        let public = AsymmetricPublicKey::<V4>::try_from(&key)
            .map_err(|_| anyhow::anyhow!("IDENTITY_SIGNING_KEY isn't a valid Ed25519 key"))?;
        if public.as_bytes() != &bytes[32..] {
            anyhow::bail!("IDENTITY_SIGNING_KEY's two halves don't belong together");
        }
        Ok(Self { key })
    }

    /// The matching public key, base64 (what `IDENTITY_PUBLIC_KEY` must be).
    pub fn public_key_base64(&self) -> String {
        AsymmetricPublicKey::<V4>::try_from(&self.key)
            .map(|p| BASE64.encode(p.as_bytes()))
            .unwrap_or_default()
    }

    /// A token saying `who` is acting, for `audience`, good for [`LIFETIME`].
    pub fn sign(&self, who: &Identity, audience: &str) -> anyhow::Result<String> {
        let err = |e: pasetors::errors::Error| anyhow::anyhow!("can't sign an identity token: {e}");
        let mut claims = Claims::new_expires_in(&LIFETIME).map_err(err)?;
        claims.issuer(ISSUER).map_err(err)?;
        claims.subject(&who.user).map_err(err)?;
        claims.audience(audience).map_err(err)?;
        claims
            .add_additional("role", who.role.as_str())
            .map_err(err)?;
        public::sign(&self.key, &claims, None, None).map_err(err)
    }
}

/// Identity's public key, for checking tokens meant for one audience.
pub struct Verifier {
    key: AsymmetricPublicKey<V4>,
    audience: String,
}

impl Verifier {
    /// From `IDENTITY_PUBLIC_KEY`: base64 of the 32-byte Ed25519 public key.
    pub fn from_base64(encoded: &str, audience: &str) -> anyhow::Result<Self> {
        let bytes = BASE64
            .decode(encoded.trim())
            .map_err(|_| anyhow::anyhow!("IDENTITY_PUBLIC_KEY isn't base64"))?;
        let key = AsymmetricPublicKey::<V4>::from(&bytes)
            .map_err(|_| anyhow::anyhow!("IDENTITY_PUBLIC_KEY isn't a 32-byte Ed25519 key"))?;
        Ok(Self {
            key,
            audience: audience.to_string(),
        })
    }

    /// Who `token` says is acting, if Identity signed it for this audience and it hasn't
    /// expired. The error says why not, in words safe to log (never the token).
    pub fn verify(&self, token: &str) -> Result<Identity, String> {
        self.verify_at(token, Utc::now())
    }

    fn verify_at(&self, token: &str, now: DateTime<Utc>) -> Result<Identity, String> {
        let untrusted = UntrustedToken::<Public, V4>::try_from(token)
            .map_err(|_| "not an identity token".to_string())?;
        let mut rules = ClaimsValidationRules::new();
        rules.validate_issuer_with(ISSUER);
        rules.validate_audience_with(&self.audience);
        // Checks the signature, then iss, aud, iat, nbf and exp.
        let trusted = public::verify(&self.key, &untrusted, &rules, None, None).map_err(|_| {
            "identity token refused: bad signature, wrong audience or expired".to_string()
        })?;
        let claims = trusted
            .payload_claims()
            .ok_or_else(|| "identity token has no claims".to_string())?;
        let text = |name: &str| claims.get_claim(name).and_then(|v| v.as_str());

        // A token that would outlive LIFETIME wasn't made by Identity's own signer.
        let expires = text("exp")
            .and_then(|e| DateTime::parse_from_rfc3339(e).ok())
            .ok_or_else(|| "identity token has no expiry".to_string())?;
        let longest = chrono::Duration::from_std(LIFETIME + CLOCK_SKEW).unwrap_or_default();
        if expires.with_timezone(&Utc) - now > longest {
            return Err("identity token lasts longer than Identity issues them".into());
        }
        let user = text("sub")
            .filter(|u| valid_name(u))
            .ok_or_else(|| "identity token names no valid user".to_string())?;
        let role = text("role")
            .and_then(Role::parse)
            .ok_or_else(|| "identity token has no valid role".to_string())?;
        Ok(Identity {
            user: user.to_string(),
            role,
        })
    }
}

/// Body of Identity's `POST /internal/sessions/validate`: the token from a browser's
/// `__Host-session` cookie.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionCheck {
    pub session: String,
}

/// Identity's answer for a usable session (anything else is 401).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CheckedSession {
    pub user: String,
    pub role: Role,
    /// When the session ends unless it's used again: cache the answer no longer.
    pub expires_at: DateTime<Utc>,
    /// An identity token for the Broker, good for [`LIFETIME`].
    pub token: String,
}

/// A fresh key pair, base64: (`IDENTITY_SIGNING_KEY`, `IDENTITY_PUBLIC_KEY`).
pub fn generate_keys() -> anyhow::Result<(Zeroizing<String>, String)> {
    let pair = AsymmetricKeyPair::<V4>::generate()
        .map_err(|e| anyhow::anyhow!("can't generate an Ed25519 key: {e}"))?;
    Ok((
        Zeroizing::new(BASE64.encode(pair.secret.as_bytes())),
        BASE64.encode(pair.public.as_bytes()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Signer, Verifier) {
        let (secret, public) = generate_keys().unwrap();
        (
            Signer::from_base64(&secret).unwrap(),
            Verifier::from_base64(&public, BROKER).unwrap(),
        )
    }

    fn alice() -> Identity {
        Identity {
            user: "alice".into(),
            role: Role::Admin,
        }
    }

    #[test]
    fn round_trip() {
        let (signer, verifier) = pair();
        let token = signer.sign(&alice(), BROKER).unwrap();
        assert!(token.starts_with("v4.public."));
        assert_eq!(verifier.verify(&token), Ok(alice()));
        let (secret, public) = generate_keys().unwrap();
        assert_eq!(
            Signer::from_base64(&secret).unwrap().public_key_base64(),
            public
        );
    }

    #[test]
    fn refuses_another_key() {
        let (signer, _) = pair();
        let (_, other) = pair();
        let token = signer.sign(&alice(), BROKER).unwrap();
        assert!(other.verify(&token).is_err());
    }

    #[test]
    fn refuses_another_audience() {
        let (signer, verifier) = pair();
        let token = signer.sign(&alice(), "somebody-else").unwrap();
        assert!(verifier.verify(&token).is_err());
    }

    #[test]
    fn refuses_a_token_that_lives_too_long() {
        let (signer, verifier) = pair();
        let token = signer.sign(&alice(), BROKER).unwrap();
        // Seen from two minutes earlier, a 60-second token would have three minutes to
        // run: longer than Identity ever issues, so it's refused. (Expiry itself is
        // checked by pasetors against the real clock.)
        let earlier = Utc::now() - chrono::Duration::minutes(2);
        assert!(verifier.verify_at(&token, earlier).is_err());
    }

    #[test]
    fn refuses_tampering() {
        let (signer, verifier) = pair();
        let token = signer.sign(&alice(), BROKER).unwrap();
        let mut bytes = token.into_bytes();
        let i = bytes.len() / 2;
        bytes[i] = if bytes[i] == b'A' { b'B' } else { b'A' };
        assert!(verifier.verify(&String::from_utf8(bytes).unwrap()).is_err());
        assert!(verifier.verify("v4.public.garbage").is_err());
        assert!(verifier.verify("").is_err());
    }

    #[test]
    fn refuses_bad_keys() {
        assert!(Signer::from_base64("not base64!").is_err());
        assert!(Signer::from_base64(&BASE64.encode([1u8; 64])).is_err());
        assert!(Verifier::from_base64(&BASE64.encode([1u8; 31]), BROKER).is_err());
    }
}
