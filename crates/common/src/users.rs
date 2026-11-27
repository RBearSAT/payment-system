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
    collections::{HashMap, HashSet},
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

/// The header the web apps use to tell the Broker who is signed in.
pub const ACTING_USER_HEADER: &str = "x-acting-user";

/// Shortest password accepted.
pub const MIN_PASSWORD_LEN: usize = 16;
/// Longest password accepted (argon2 takes any length; this keeps requests small).
pub const MAX_PASSWORD_LEN: usize = 256;

tokio::task_local! {
    /// The person signed in for the request being handled (set by the session check).
    static SIGNED_IN: Acting;
}

/// Who a request is being handled for: their name, and the identity token Identity
/// signed for them (for the Broker), when the session check gave one.
#[derive(Clone)]
struct Acting {
    user: Arc<str>,
    token: Option<Arc<str>>,
}

/// Run `f` as `user`: Broker calls made inside it carry their name.
pub async fn act_as<F: Future>(user: Arc<str>, f: F) -> F::Output {
    SIGNED_IN.scope(Acting { user, token: None }, f).await
}

/// Run `f` as `user`, with the identity token Identity signed for them: Broker calls made
/// inside it carry both, and the Broker takes the name from the token.
pub async fn act_as_verified<F: Future>(user: Arc<str>, token: Arc<str>, f: F) -> F::Output {
    SIGNED_IN
        .scope(
            Acting {
                user,
                token: Some(token),
            },
            f,
        )
        .await
}

/// Who is signed in for the current request, if anyone.
pub fn acting_user() -> Option<Arc<str>> {
    SIGNED_IN.try_with(|a| Arc::clone(&a.user)).ok()
}

/// Add who is signed in (if anyone) to a Broker call, for its audit log: their name, and
/// their identity token when there is one. Every Broker client uses this.
pub fn with_acting_user(request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    match SIGNED_IN.try_with(Acting::clone) {
        Ok(Acting { user, token }) => {
            let request = request.header(ACTING_USER_HEADER, &*user);
            match token {
                Some(token) => request.header(crate::identity_token::HEADER, &*token),
                None => request,
            }
        }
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
    /// The browser's address, as the web app saw it: the Broker limits attempts per
    /// address. `None` when the app couldn't tell.
    #[serde(default)]
    pub client: Option<String>,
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

/// A web app's memory of recent correct sign-ins, keyed by an HMAC of name and password
/// under a random key made at start-up. The key never leaves the process, so the keys in
/// memory can't be used to test password guesses without it.
pub struct SignIns {
    key: zeroize::Zeroizing<[u8; 32]>,
    remembered: Mutex<Remembered>,
}

impl Default for SignIns {
    fn default() -> Self {
        let mut key = zeroize::Zeroizing::new([0u8; 32]);
        // Without randomness there's no safe key: better not to start.
        #[allow(clippy::expect_used)]
        getrandom::fill(&mut *key).expect("the OS random number generator failed");
        Self {
            key,
            remembered: Mutex::default(),
        }
    }
}

impl SignIns {
    fn key(&self, name: &str, password: &[u8]) -> [u8; 32] {
        #[allow(clippy::expect_used)]
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&*self.key).expect("HMAC takes a key of any length");
        mac.update(name.as_bytes());
        mac.update(&[0]);
        mac.update(password);
        mac.finalize().into_bytes().into()
    }

    /// The role of `name` if this name and password were correct within [`REMEMBER`].
    pub fn recall(&self, name: &str, password: &[u8]) -> Option<Role> {
        let now = Instant::now();
        let remembered = self.remembered.lock().unwrap();
        match remembered.get(&self.key(name, password)) {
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
            self.key(name, password),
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

    #[test]
    fn remembered_sign_ins_are_keyed_per_process() {
        let (a, b) = (SignIns::default(), SignIns::default());
        assert_eq!(a.key("carol", b"pw"), a.key("carol", b"pw"));
        assert_ne!(
            a.key("carol", b"pw"),
            b.key("carol", b"pw"),
            "a random key each"
        );
        assert_ne!(
            a.key("carol", b"pw"),
            a.key("caro", b"lpw"),
            "the name is separate"
        );
        a.remember("carol", b"pw", Role::User);
        assert_eq!(a.recall("carol", b"pw"), Some(Role::User));
        assert_eq!(a.recall("carol", b"wrong"), None);
        a.forget("carol");
        assert_eq!(a.recall("carol", b"pw"), None);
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
