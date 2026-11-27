//! People: who may sign in to the web apps, and who is behind each change.
//!
//! The users live in the Broker's database (table `users`), each with an argon2id hash of
//! their password, a role (`admin` or `user`) and whether they're active. The web apps
//! never see a hash: they send the name and password a browser gave them to the Broker
//! (`POST /auth/sign-in`), which checks them, and remember a correct answer for a
//! minute ([`SignIns`]). Admins manage users in the Users app; anyone can change their own
//! password from the "Password" page in every app.
//!
//! Once someone has signed in, the web app sends their name with every Broker call
//! (`X-Acting-User`, see [`with_acting_user`]), and the Broker records it in its audit log
//! next to each change.

use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The header the web apps use to tell the Broker who is signed in.
pub const ACTING_USER_HEADER: &str = "x-acting-user";

/// Shortest password accepted.
pub const MIN_PASSWORD_LEN: usize = 16;
/// Longest password accepted (argon2 takes any length; this keeps requests small).
pub const MAX_PASSWORD_LEN: usize = 256;

tokio::task_local! {
    /// The person signed in for the request being handled (set by the sign-in check).
    static SIGNED_IN: Arc<str>;
}

/// Run `f` as `user`: Broker calls made inside it carry their name.
pub async fn act_as<F: Future>(user: Arc<str>, f: F) -> F::Output {
    SIGNED_IN.scope(user, f).await
}

/// Who is signed in for the current request, if anyone.
pub fn acting_user() -> Option<Arc<str>> {
    SIGNED_IN.try_with(Arc::clone).ok()
}

/// Add who is signed in (if anyone) to a Broker call, for its audit log. Every Broker
/// client uses this.
pub fn with_acting_user(request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    match acting_user() {
        Some(user) => request.header(ACTING_USER_HEADER, &*user),
        None => request,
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

/// Why a new password isn't acceptable, if it isn't.
pub fn check_new_password(password: &str) -> Result<(), String> {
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
    Ok(())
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
    /// May also use the Users app.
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

/// A user as the Broker shows them (never the password hash).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub role: Role,
    pub active: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub password_changed_at: DateTime<Utc>,
}

/// `POST /auth/sign-in`.
#[derive(Serialize, Deserialize)]
pub struct SignInRequest {
    pub name: String,
    pub password: String,
}

/// The Broker's answer to a correct sign-in.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedIn {
    pub name: String,
    pub role: Role,
}

/// `POST /auth/password`: the signed-in person changes their own password.
#[derive(Serialize, Deserialize)]
pub struct PasswordChange {
    pub current_password: String,
    pub new_password: String,
}

/// `POST /users` (admins only).
#[derive(Serialize, Deserialize)]
pub struct NewUser {
    pub name: String,
    pub password: String,
    pub role: Role,
}

/// `POST /users/{id}` (admins only): change the role, or disable or re-enable someone.
#[derive(Default, Serialize, Deserialize)]
pub struct UserChange {
    pub role: Option<Role>,
    pub active: Option<bool>,
}

/// `POST /users/{id}/password` (admins only): set someone's password.
#[derive(Serialize, Deserialize)]
pub struct PasswordReset {
    pub password: String,
}

/// How long a web app remembers a correct sign-in, so a browser (which sends the name
/// and password with every request) doesn't cost an argon2 check at the Broker each
/// time. A disabled user, or a changed password, takes effect within this long in the
/// other apps (at once for changes: the Broker checks the person on each one).
pub const REMEMBER: Duration = Duration::from_secs(60);

type Remembered = HashMap<[u8; 32], (Arc<str>, Role, Instant)>;

/// A web app's memory of recent correct sign-ins, keyed by a hash of name and password.
#[derive(Default)]
pub struct SignIns {
    remembered: Mutex<Remembered>,
}

impl SignIns {
    fn key(name: &str, password: &[u8]) -> [u8; 32] {
        Sha256::new()
            .chain_update(name.as_bytes())
            .chain_update([0])
            .chain_update(password)
            .finalize()
            .into()
    }

    /// The role of `name` if this name and password were correct within [`REMEMBER`].
    pub fn recall(&self, name: &str, password: &[u8]) -> Option<Role> {
        let now = Instant::now();
        let remembered = self.remembered.lock().unwrap();
        match remembered.get(&Self::key(name, password)) {
            Some((_, role, until)) if *until > now => Some(*role),
            _ => None,
        }
    }

    pub fn remember(&self, name: &str, password: &[u8], role: Role) {
        let now = Instant::now();
        let mut remembered = self.remembered.lock().unwrap();
        if remembered.len() > 1000 {
            remembered.retain(|_, (_, _, until)| *until > now);
        }
        remembered.insert(
            Self::key(name, password),
            (name.into(), role, now + REMEMBER),
        );
    }

    /// Forget everything remembered for `name` (after their password changes).
    pub fn forget(&self, name: &str) {
        self.remembered
            .lock()
            .unwrap()
            .retain(|_, (n, _, _)| &**n != name);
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
        assert!(check_new_password("correct horse battery").is_ok());
        assert!(check_new_password("short").is_err());
        assert!(check_new_password(" correct horse battery").is_err());
        assert!(check_new_password(&"x".repeat(257)).is_err());
    }

    #[test]
    fn hashes() {
        let h = hash_password("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password(&h, "correct horse battery"));
        assert!(!verify_password(&h, "correct horse batterY"));
        assert!(!verify_password("not a hash", "correct horse battery"));
    }

    #[test]
    fn remembering() {
        let s = SignIns::default();
        assert_eq!(s.recall("alice", b"pw-one"), None);
        s.remember("alice", b"pw-one", Role::Admin);
        s.remember("bob", b"pw-two", Role::User);
        assert_eq!(s.recall("alice", b"pw-one"), Some(Role::Admin));
        assert_eq!(s.recall("alice", b"pw-two"), None);
        s.forget("alice");
        assert_eq!(s.recall("alice", b"pw-one"), None);
        assert_eq!(s.recall("bob", b"pw-two"), Some(Role::User));
    }
}
