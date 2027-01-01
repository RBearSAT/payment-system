//! A shared token a service checks its callers by (`INSTRUCTION_TOKEN`, `ACCOUNT_TOKEN`,
//! `EXTERNAL_ACCOUNT_TOKEN`, `MONEY_TOKEN`, `SETTLEMENT_TOKEN`,
//! `SESSION_CHECK_TOKEN`, `CORRESPONDENT_TOKEN`), with room for a change of token.
//!
//! While a token is being replaced, the service checking it also accepts the one it
//! replaces, given as `NAME_OLD` (one, or several separated by commas). So the callers
//! can move to the new token one at a time, in any order, with none refused meanwhile.
//! Callers only ever send `NAME`. Once all of them have the new one, `NAME_OLD` goes.
//! README: "Rotating tokens".

use std::env;

use zeroize::Zeroizing;

use crate::server::secrets_match;

/// The shortest token accepted.
pub const MIN_LEN: usize = 32;

pub struct SharedToken {
    name: String,
    current: Zeroizing<String>,
    old: Vec<Zeroizing<String>>,
}

impl SharedToken {
    /// `name` from the environment (required), with `name_OLD` if it's set.
    pub fn from_env(name: &str) -> anyhow::Result<Self> {
        let current = env::var(name)
            .map(Zeroizing::new)
            .map_err(|_| anyhow::anyhow!("{name} must be set"))?;
        let old = env::var(format!("{name}_OLD")).map(Zeroizing::new).ok();
        Self::new(name, &current, old.as_deref().map(String::as_str))
    }

    /// `current`, and the retired ones in `old` (separated by commas; empty for none).
    pub fn new(name: &str, current: &str, old: Option<&str>) -> anyhow::Result<Self> {
        let current = Zeroizing::new(current.trim().to_string());
        if current.len() < MIN_LEN {
            anyhow::bail!("{name} must be at least {MIN_LEN} characters");
        }
        let old: Vec<_> = old
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| Zeroizing::new(t.to_string()))
            .collect();
        if old.iter().any(|t| t.len() < MIN_LEN) {
            anyhow::bail!("{name}_OLD must be at least {MIN_LEN} characters");
        }
        if old.contains(&current) {
            anyhow::bail!("{name}_OLD is the same as {name}: give {name} the new token");
        }
        Ok(Self {
            name: name.to_string(),
            current,
            old,
        })
    }

    /// Whether `given` is the token or one it's replacing. Every one is compared in
    /// full, so the time taken doesn't say which matched.
    pub fn accepts(&self, given: &[u8]) -> bool {
        self.old
            .iter()
            .fold(secrets_match(given, self.current.as_bytes()), |found, t| {
                secrets_match(given, t.as_bytes()) | found
            })
    }

    /// The token itself (to tell it apart from another, say).
    pub fn current(&self) -> &str {
        &self.current
    }

    /// Whether `other` shares a token with this one (the current or a retired one).
    pub fn overlaps(&self, other: &SharedToken) -> bool {
        let mine = std::iter::once(&self.current).chain(&self.old);
        mine.into_iter().any(|t| {
            std::iter::once(&other.current)
                .chain(&other.old)
                .any(|u| u == t)
        })
    }

    /// How many retired tokens are still accepted.
    pub fn retired(&self) -> usize {
        self.old.len()
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

impl std::fmt::Debug for SharedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedToken")
            .field("name", &self.name)
            .field("retired", &self.old.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccccccc";

    #[test]
    fn accepts_the_token_and_the_ones_it_replaces() {
        let t = SharedToken::new("T", A, None).unwrap();
        assert!(t.accepts(A.as_bytes()));
        assert!(!t.accepts(B.as_bytes()));
        assert_eq!(t.retired(), 0);

        let t = SharedToken::new("T", B, Some(&format!(" {A} , {C} "))).unwrap();
        for ok in [A, B, C] {
            assert!(t.accepts(ok.as_bytes()));
        }
        assert!(!t.accepts(b"something else entirely, also long enough"));
        assert!(!t.accepts(b""));
        assert_eq!((t.current(), t.retired()), (B, 2));
        assert_eq!(SharedToken::new("T", B, Some("")).unwrap().retired(), 0);
    }

    #[test]
    fn refuses_short_or_repeated_tokens() {
        assert!(SharedToken::new("T", "short", None).is_err());
        assert!(SharedToken::new("T", A, Some("short")).is_err());
        let e = SharedToken::new("T", A, Some(A)).unwrap_err().to_string();
        assert!(e.contains("T_OLD is the same as T"), "{e}");
    }

    #[test]
    fn overlap_counts_retired_tokens() {
        let app = SharedToken::new("APP", A, Some(B)).unwrap();
        assert!(app.overlaps(&SharedToken::new("S", B, None).unwrap()));
        assert!(app.overlaps(&SharedToken::new("S", C, Some(A)).unwrap()));
        assert!(!app.overlaps(&SharedToken::new("S", C, None).unwrap()));
    }

    #[test]
    fn debug_shows_no_token() {
        let t = SharedToken::new("T", A, Some(B)).unwrap();
        let shown = format!("{t:?}");
        assert!(!shown.contains(A) && !shown.contains(B), "{shown}");
    }
}
