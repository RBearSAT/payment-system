//! How often one signed-in person, and one address, may start a payment.
//!
//! Kept in memory for this process. A restart forgets the counts, which only ever
//! allows a few more. With more than one copy of the app, each copy counts on its own.
//!
//! The defaults are [`PER_USER`] and [`PER_ADDRESS`] in each [`WINDOW`].
//! `PAYSYS_PACE_PER_USER` and `PAYSYS_PACE_PER_IP` replace them when set to a number
//! of 1 or more. Anything else leaves the default, so a bad setting does not turn the
//! limit off.

use std::{
    collections::HashMap,
    env,
    sync::Mutex,
    time::{Duration, Instant},
};

/// Payments one sign-in may start in each [`WINDOW`].
pub const PER_USER: u32 = 5;
/// Payments one address may start in each [`WINDOW`], whoever is signed in.
pub const PER_ADDRESS: u32 = 30;
/// How long a count covers.
pub const WINDOW: Duration = Duration::from_secs(60);

const FORGET_AFTER: Duration = Duration::from_secs(15 * 60);
const PRUNE_AT: usize = 10_000;

/// Counts of payments started, by sign-in and by address.
pub struct Pace {
    per_user: u32,
    per_address: u32,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    users: HashMap<String, Bucket>,
    addresses: HashMap<String, Bucket>,
}

struct Bucket {
    count: u32,
    since: Instant,
}

impl Pace {
    pub fn new(per_user: u32, per_address: u32) -> Self {
        Self {
            per_user,
            per_address,
            inner: Mutex::new(Inner::default()),
        }
    }

    /// The limits from the environment, or the defaults when those are unset or unusable.
    pub fn from_env() -> Self {
        Self::new(
            configured("PAYSYS_PACE_PER_USER", PER_USER),
            configured("PAYSYS_PACE_PER_IP", PER_ADDRESS),
        )
    }

    /// Count one payment started by `user` from `address` (none, if this app cannot see
    /// one). [`Err`] is how long to wait.
    pub fn allow(&self, user: &str, address: Option<&str>, now: Instant) -> Result<(), Duration> {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.prune(now);
        if let Some(wait) = blocked(&inner.users, user, self.per_user, now) {
            return Err(wait);
        }
        if let Some(address) = address
            && let Some(wait) = blocked(&inner.addresses, address, self.per_address, now)
        {
            return Err(wait);
        }
        take(&mut inner.users, user, now);
        if let Some(address) = address {
            take(&mut inner.addresses, address, now);
        }
        Ok(())
    }
}

/// `BEHIND_PROXY=true`: the address is the last `X-Forwarded-For` entry, which the Bank
/// sets. Otherwise it is the connection's own address.
pub fn behind_proxy() -> bool {
    static FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FLAG.get_or_init(|| env::var("BEHIND_PROXY").is_ok_and(|v| v == "true"))
}

fn configured(name: &str, default: u32) -> u32 {
    match env::var(name) {
        Ok(raw) => match raw.parse::<u32>() {
            Ok(n) if n >= 1 => n,
            _ => default,
        },
        Err(_) => default,
    }
}

fn elapsed(since: Instant, now: Instant) -> Duration {
    now.checked_duration_since(since).unwrap_or(Duration::ZERO)
}

fn fresh(bucket: &Bucket, now: Instant) -> bool {
    elapsed(bucket.since, now) < WINDOW
}

/// How long `key` must wait, if it is already at `limit`. Does not count this try.
fn blocked(map: &HashMap<String, Bucket>, key: &str, limit: u32, now: Instant) -> Option<Duration> {
    let bucket = map.get(key)?;
    if !fresh(bucket, now) || bucket.count < limit {
        return None;
    }
    Some(WINDOW.saturating_sub(elapsed(bucket.since, now)))
}

fn take(map: &mut HashMap<String, Bucket>, key: &str, now: Instant) {
    let bucket = map.entry(key.to_string()).or_insert(Bucket {
        count: 0,
        since: now,
    });
    if !fresh(bucket, now) {
        bucket.count = 0;
        bucket.since = now;
    }
    bucket.count = bucket.count.saturating_add(1);
}

impl Inner {
    fn prune(&mut self, now: Instant) {
        let keep = |b: &Bucket| elapsed(b.since, now) < FORGET_AFTER;
        if self.users.len() >= PRUNE_AT {
            self.users.retain(|_, b| keep(b));
        }
        if self.addresses.len() >= PRUNE_AT {
            self.addresses.retain(|_, b| keep(b));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sign_in_stops_at_five_and_another_sign_in_does_not() {
        let pace = Pace::new(PER_USER, PER_ADDRESS);
        let now = Instant::now();
        for _ in 0..PER_USER {
            assert!(pace.allow("ada", Some("203.0.113.5"), now).is_ok());
        }
        assert!(pace.allow("ada", Some("203.0.113.9"), now).is_err());
        assert!(pace.allow("bea", Some("203.0.113.5"), now).is_ok());
    }

    #[test]
    fn an_address_stops_at_thirty_across_sign_ins() {
        let pace = Pace::new(PER_USER, PER_ADDRESS);
        let now = Instant::now();
        for i in 0..PER_ADDRESS {
            assert!(
                pace.allow(&format!("user{i}"), Some("203.0.113.5"), now)
                    .is_ok()
            );
        }
        assert!(
            pace.allow("someone-else", Some("203.0.113.5"), now)
                .is_err()
        );
        assert!(pace.allow("someone-else", Some("203.0.113.9"), now).is_ok());
    }

    #[test]
    fn the_window_opens_again() {
        let pace = Pace::new(PER_USER, PER_ADDRESS);
        let now = Instant::now();
        for _ in 0..PER_USER {
            pace.allow("ada", None, now).unwrap();
        }
        assert!(pace.allow("ada", None, now).is_err());
        assert!(pace.allow("ada", None, now + WINDOW).is_ok());
    }

    #[test]
    fn a_missing_address_still_limits_the_sign_in() {
        let pace = Pace::new(PER_USER, PER_ADDRESS);
        let now = Instant::now();
        for _ in 0..PER_USER {
            assert!(pace.allow("ada", None, now).is_ok());
        }
        assert!(pace.allow("ada", None, now).is_err());
        assert!(pace.allow("bea", None, now).is_ok());
    }
}
