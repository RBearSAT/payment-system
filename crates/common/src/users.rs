//! People: the rules for names and passwords that Identity applies, the roles, and who
//! is behind each Broker call.
//!
//! The users live in Identity's database, each with an argon2id hash of their password, a
//! role (`admin` or `user`) and whether they're active. Once someone has signed in, a
//! component runs each request as them ([`act_as_verified`]), and every Broker call made
//! meanwhile carries the identity token Identity signed for them ([`with_acting_user`]):
//! the Broker takes their name from it for its audit log.

use std::{collections::HashSet, fmt, sync::Arc};

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use serde::{Deserialize, Serialize};

/// Shortest password accepted.
pub const MIN_PASSWORD_LEN: usize = 16;
/// Longest password accepted (argon2 takes any length; this keeps requests small).
pub const MAX_PASSWORD_LEN: usize = 256;

tokio::task_local! {
    /// The person signed in for the request being handled (set by the session check).
    static SIGNED_IN: Acting;
}

/// Who a request is being handled for: their name, their role, and the identity token
/// Identity signed for them (for the Broker).
#[derive(Clone)]
struct Acting {
    user: Arc<str>,
    role: Role,
    token: Arc<str>,
}

/// Run `f` as `user` (with `role`), with the identity token Identity signed for them:
/// Broker calls made inside it carry the token, and the Broker takes the name and role
/// from it. The role here only decides what a page offers; the Broker decides what's
/// allowed.
pub async fn act_as_verified<F: Future>(
    user: Arc<str>,
    role: Role,
    token: Arc<str>,
    f: F,
) -> F::Output {
    SIGNED_IN.scope(Acting { user, role, token }, f).await
}

/// Who is signed in for the current request, if anyone.
pub fn acting_user() -> Option<Arc<str>> {
    SIGNED_IN.try_with(|a| Arc::clone(&a.user)).ok()
}

/// Whether the person signed in for the current request is an admin (false if no one is).
pub fn acting_is_admin() -> bool {
    SIGNED_IN
        .try_with(|a| a.role == Role::Admin)
        .unwrap_or(false)
}

/// Add who is signed in (if anyone) to a Broker call, for its audit log: the identity
/// token Identity signed for them. Every Broker client uses this.
pub fn with_acting_user(request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    match SIGNED_IN.try_with(|a| Arc::clone(&a.token)) {
        Ok(token) => request.header(crate::identity_token::HEADER, &*token),
        Err(_) => request,
    }
}

/// A user name: 1 to 64 letters, digits, `.`, `_`, `-` or `@`. That keeps names
/// unambiguous, safe in an HTTP header, and readable in the audit log.
pub fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-@".contains(&b))
}

/// Fewest different characters a password may have (case aside).
pub const MIN_DIFFERENT_CHARS: usize = 6;

/// Passwords and keyboard runs people reach for when told "at least 16 characters". A
/// new password may not contain any of them (case aside).
const COMMON: &[&str] = &[
    "password", "passw0rd", "qwerty", "asdfgh", "zxcvbn", "123456", "654321", "abcdef", "letmein",
    "welcome", "iloveyou", "changeme", "trustno1", "sunshine", "princess", "football", "baseball",
    "123123",
];

/// Why `password` isn't acceptable as a new password for `name`, if it isn't. `name` may
/// be empty when it isn't known yet (the Broker checks again with it).
///
/// The rules: 16 to 256 characters, no space at either end, at least 6 different
/// characters, not one piece repeated (`passwordpassword`), not containing the name, and
/// not containing a very common password or keyboard run.
pub fn check_new_password(name: &str, password: &str) -> Result<(), String> {
    let n = password.chars().count();
    if n < MIN_PASSWORD_LEN {
        return Err(format!(
            "a password must be at least {MIN_PASSWORD_LEN} characters"
        ));
    }
    if n > MAX_PASSWORD_LEN {
        return Err(format!(
            "a password must be at most {MAX_PASSWORD_LEN} characters"
        ));
    }
    if password.trim() != password {
        return Err("a password can't start or end with a space".into());
    }
    let lower = password.to_lowercase();
    if lower.chars().collect::<HashSet<_>>().len() < MIN_DIFFERENT_CHARS {
        return Err(format!(
            "a password needs at least {MIN_DIFFERENT_CHARS} different characters"
        ));
    }
    if repeated(&lower) {
        return Err("a password can't be one piece repeated".into());
    }
    if name.len() >= 3 && lower.contains(&name.to_lowercase()) {
        return Err("a password can't contain the user's name".into());
    }
    if let Some(common) = COMMON.iter().find(|c| lower.contains(*c)) {
        return Err(format!(
            "a password can't contain \"{common}\": it's one of the first things guessed"
        ));
    }
    Ok(())
}

/// Is `s` one shorter piece repeated (`abcabcabc`)?
fn repeated(s: &str) -> bool {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    (1..=n / 2).any(|k| {
        n.is_multiple_of(k) && {
            let mut pieces = chars.chunks(k);
            let first = pieces.next();
            pieces.all(|piece| Some(piece) == first)
        }
    })
}

/// An argon2id hash of `password` (the crate's defaults: 19 MiB, 2 passes), as a PHC
/// string. Slow on purpose: call it from a blocking task.
pub fn hash_password(password: &str) -> anyhow::Result<String> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| anyhow::anyhow!("can't hash the password: {e}"))
}

/// Whether `password` matches `hash`. Slow on purpose: call it from a blocking task.
pub fn verify_password(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| {
        Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// May also manage users (Identity's users pages).
    Admin,
    User,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::User => "user",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "admin" => Some(Self::Admin),
            "user" => Some(Self::User),
            _ => None,
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(valid_name("alice"));
        assert!(valid_name("a.lee-2@ops"));
        assert!(!valid_name(""));
        assert!(!valid_name("al ice"));
        assert!(!valid_name("alice:x"));
        assert!(!valid_name("élise"));
        assert!(!valid_name(&"a".repeat(65)));
    }

    #[test]
    fn new_passwords() {
        assert!(check_new_password("carol", "correct horse battery").is_ok());
        assert!(check_new_password("", "correct horse battery").is_ok());
        let refused = |name: &str, pw: &str| check_new_password(name, pw).unwrap_err();
        assert!(refused("carol", "short").contains("16"));
        assert!(refused("carol", " correct horse battery").contains("space"));
        assert!(refused("carol", &"x".repeat(257)).contains("256"));
        assert!(refused("carol", "aaaaaaaaaaaaaaaa").contains("different"));
        assert!(refused("carol", "abababababcdcdcdcd").contains("different"));
        assert!(refused("carol", "horsebatteryhorsebattery").contains("repeated"));
        assert!(refused("carol", "Carol's long horse battery").contains("name"));
        assert!(refused("carol", "MyPassword is long enough").contains("password"));
        assert!(refused("carol", "qwertyuiop[]asdf").contains("qwerty"));
        assert!(refused("carol", "my number 1234567890").contains("123456"));
        // A two-letter name would rule out too much; it's not checked.
        assert!(check_new_password("al", "correct horse battery al").is_ok());
    }

    #[test]
    fn hashes() {
        let h = hash_password("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password(&h, "correct horse battery"));
        assert!(!verify_password(&h, "correct horse batterY"));
        assert!(!verify_password("not a hash", "correct horse battery"));
    }
}
