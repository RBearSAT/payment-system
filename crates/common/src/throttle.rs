//! Limits on sign-in attempts, so passwords can't be guessed quickly and a flood of
//! guesses can't take up the slow password checks everyone else is waiting for.
//!
//! - **Per name, from one address:** after [`NAME_TRIES`] wrong passwords in a row, one
//!   more try a minute ([`NAME_PAUSE`]). A right password clears it. It's per address
//!   too, so someone guessing elsewhere can't lock a person out.
//! - **Per address:** at most [`CLIENT_TRIES`] attempts that aren't right in a minute
//!   ([`CLIENT_WINDOW`]), whatever the names.
//!
//! An attempt counts as soon as it starts, and a right one is given back, so a burst sent
//! all at once can't get past the limit before the first answers come back. Kept in
//! memory: a restart forgets it, which only ever gives a few more tries.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

/// Wrong passwords in a row for one name, from one address, before the pause.
pub const NAME_TRIES: u32 = 5;
/// How long the pause is (and so how often one more guess is allowed after it).
pub const NAME_PAUSE: Duration = Duration::from_secs(60);
/// Attempts that aren't right, per address, in each [`CLIENT_WINDOW`].
pub const CLIENT_TRIES: u32 = 30;
pub const CLIENT_WINDOW: Duration = Duration::from_secs(60);
/// Entries not touched for this long are dropped once there are [`PRUNE_AT`] of them.
const FORGET_AFTER: Duration = Duration::from_secs(15 * 60);
const PRUNE_AT: usize = 10_000;

#[derive(Default)]
pub struct Throttle {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    names: HashMap<(String, String), Strikes>,
    clients: HashMap<String, Strikes>,
}

#[derive(Clone, Copy)]
struct Strikes {
    count: u32,
    /// When this window started (addresses) and the latest attempt (both).
    since: Instant,
    last: Instant,
}

impl Strikes {
    fn new(now: Instant) -> Self {
        Self {
            count: 0,
            since: now,
            last: now,
        }
    }
}

/// An attempt that has been let through; tell the throttle if it was right.
pub struct Attempt {
    name: String,
    client: String,
}

impl Throttle {
    /// Let an attempt through, or say how long to wait.
    pub fn start(&self, name: &str, client: &str, now: Instant) -> Result<Attempt, Duration> {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.prune(now);
        let key = (name.to_string(), client.to_string());

        let mut by_client = inner
            .clients
            .get(client)
            .copied()
            .unwrap_or(Strikes::new(now));
        if now.duration_since(by_client.since) >= CLIENT_WINDOW {
            by_client = Strikes::new(now);
        }
        if by_client.count >= CLIENT_TRIES {
            return Err(CLIENT_WINDOW.saturating_sub(now.duration_since(by_client.since)));
        }
        let mut by_name = inner.names.get(&key).copied().unwrap_or(Strikes::new(now));
        let since_last = now.duration_since(by_name.last);
        if by_name.count >= NAME_TRIES && since_last < NAME_PAUSE {
            return Err(NAME_PAUSE.saturating_sub(since_last));
        }

        by_client.count += 1;
        by_client.last = now;
        by_name.count += 1;
        by_name.last = now;
        inner.clients.insert(client.to_string(), by_client);
        inner.names.insert(key, by_name);
        Ok(Attempt {
            name: name.to_string(),
            client: client.to_string(),
        })
    }

    /// The attempt was right: clear the name's wrong tries and give the address its
    /// attempt back. (A wrong one needs no call: it stays counted.)
    pub fn succeeded(&self, attempt: Attempt) {
        self.forgive(&attempt.name, &attempt.client);
    }

    /// The same as [`succeeded`](Self::succeeded), for an attempt that was let through
    /// in an earlier request: a sign-in whose password came in one request and whose
    /// code came in the next.
    pub fn forgive(&self, name: &str, client: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.names.remove(&(name.to_string(), client.to_string()));
        if let Some(c) = inner.clients.get_mut(client) {
            c.count = c.count.saturating_sub(1);
        }
    }
}

impl Inner {
    fn prune(&mut self, now: Instant) {
        let fresh = |s: &Strikes| now.duration_since(s.last) < FORGET_AFTER;
        if self.names.len() >= PRUNE_AT {
            self.names.retain(|_, s| fresh(s));
        }
        if self.clients.len() >= PRUNE_AT {
            self.clients.retain(|_, s| fresh(s));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: Duration = Duration::from_secs(1);

    #[test]
    fn a_name_pauses_after_five_wrong_tries_then_allows_one_a_minute() {
        let t = Throttle::default();
        let now = Instant::now();
        for _ in 0..NAME_TRIES {
            assert!(t.start("carol", "10.0.0.1", now).is_ok());
        }
        let wait = t.start("carol", "10.0.0.1", now).err();
        assert_eq!(wait, Some(NAME_PAUSE), "the sixth waits a minute");
        // Another address isn't held up by these guesses, nor is another name.
        assert!(t.start("carol", "10.0.0.2", now).is_ok());
        assert!(t.start("dave", "10.0.0.1", now).is_ok());
        // After the pause: one more try, then another pause.
        let later = now + NAME_PAUSE;
        assert!(t.start("carol", "10.0.0.1", later).is_ok());
        assert!(t.start("carol", "10.0.0.1", later + SEC).is_err());
    }

    #[test]
    fn a_right_password_clears_the_wrong_tries() {
        let t = Throttle::default();
        let now = Instant::now();
        for _ in 0..NAME_TRIES - 1 {
            t.start("carol", "10.0.0.1", now).unwrap();
        }
        t.succeeded(t.start("carol", "10.0.0.1", now).unwrap());
        for _ in 0..NAME_TRIES {
            assert!(t.start("carol", "10.0.0.1", now).is_ok());
        }
    }

    #[test]
    fn forgiving_later_clears_the_name_as_succeeding_does() {
        let t = Throttle::default();
        let now = Instant::now();
        for _ in 0..NAME_TRIES {
            t.start("carol", "10.0.0.1", now).unwrap();
        }
        assert!(t.start("carol", "10.0.0.1", now).is_err());
        t.forgive("carol", "10.0.0.1");
        assert!(t.start("carol", "10.0.0.1", now).is_ok());
    }

    #[test]
    fn an_address_gets_thirty_wrong_tries_a_minute_across_names() {
        let t = Throttle::default();
        let now = Instant::now();
        for i in 0..CLIENT_TRIES {
            assert!(t.start(&format!("user{i}"), "10.0.0.1", now).is_ok());
        }
        assert!(t.start("someone-else", "10.0.0.1", now).is_err());
        assert!(t.start("someone-else", "10.0.0.2", now).is_ok());
        assert!(
            t.start("someone-else", "10.0.0.1", now + CLIENT_WINDOW)
                .is_ok()
        );
    }

    #[test]
    fn right_sign_ins_dont_use_up_an_address() {
        let t = Throttle::default();
        let now = Instant::now();
        for _ in 0..CLIENT_TRIES * 3 {
            t.succeeded(t.start("carol", "10.0.0.1", now).unwrap());
        }
        assert!(t.start("dave", "10.0.0.1", now).is_ok());
    }

    #[test]
    fn a_burst_is_counted_before_any_answer() {
        let t = Throttle::default();
        let now = Instant::now();
        let started: Vec<_> = (0..100)
            .filter_map(|_| t.start("carol", "10.0.0.1", now).ok())
            .collect();
        assert_eq!(started.len(), NAME_TRIES as usize);
    }
}
