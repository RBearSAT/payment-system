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
//! all at once can't get past the limit before the first answers come back. Identity
//! keeps the counters in its database (`sign_in_name_strikes`, `sign_in_client_strikes`),
//! so a restart does not forget them. This module only decides; it holds nothing.

use std::time::Duration;

/// Wrong passwords in a row for one name, from one address, before the pause.
pub const NAME_TRIES: u32 = 5;
/// How long the pause is (and so how often one more guess is allowed after it).
pub const NAME_PAUSE: Duration = Duration::from_secs(60);
/// Attempts that aren't right, per address, in each [`CLIENT_WINDOW`].
pub const CLIENT_TRIES: u32 = 30;
pub const CLIENT_WINDOW: Duration = Duration::from_secs(60);
/// Entries not touched for this long are dropped once there are [`PRUNE_AT`] of them.
pub const FORGET_AFTER: Duration = Duration::from_secs(15 * 60);
pub const PRUNE_AT: i64 = 10_000;
/// Strikes are not stored past this. The pause still applies.
const COUNT_CAP: u32 = 1_000_000;

/// Strikes so far for one name from one address.
#[derive(Clone, Copy, Debug)]
pub struct NameStrikes {
    pub count: u32,
    /// How long since the latest attempt.
    pub last_ago: Duration,
}

/// Strikes so far for one address, across every name.
#[derive(Clone, Copy, Debug)]
pub struct ClientStrikes {
    pub count: u32,
    /// How long since this window started.
    pub since_ago: Duration,
    /// How long since the latest attempt.
    pub last_ago: Duration,
}

/// What to store when an attempt is let through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counted {
    pub name_count: u32,
    pub client_count: u32,
    /// The address window starts again. Otherwise its start is unchanged.
    pub client_window_reset: bool,
}

/// Let one attempt through, or say how long to wait. `name` and `client` are the counters
/// already stored (none, if this is the first). A right sign-in later clears the name and
/// gives the address one try back ([`credit`]).
pub fn admit(
    name: Option<NameStrikes>,
    client: Option<ClientStrikes>,
) -> Result<Counted, Duration> {
    let (client_count, since_ago, window_reset) = match client {
        Some(c) if c.since_ago >= CLIENT_WINDOW => (0, Duration::ZERO, true),
        Some(c) => (c.count, c.since_ago, false),
        None => (0, Duration::ZERO, true),
    };
    if client_count >= CLIENT_TRIES {
        return Err(CLIENT_WINDOW.saturating_sub(since_ago));
    }
    let name_count = name.map(|n| n.count).unwrap_or(0);
    let last_ago = name.map(|n| n.last_ago).unwrap_or(NAME_PAUSE);
    if name_count >= NAME_TRIES && last_ago < NAME_PAUSE {
        return Err(NAME_PAUSE.saturating_sub(last_ago));
    }
    Ok(Counted {
        name_count: name_count.saturating_add(1).min(COUNT_CAP),
        client_count: client_count.saturating_add(1).min(COUNT_CAP),
        client_window_reset: window_reset,
    })
}

/// Give one address attempt back after a sign-in that went through.
pub fn credit(client_count: u32) -> u32 {
    client_count.saturating_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: Duration = Duration::from_secs(1);

    struct Mem {
        name: Option<NameStrikes>,
        client: Option<ClientStrikes>,
    }

    impl Mem {
        fn new() -> Self {
            Self {
                name: None,
                client: None,
            }
        }

        fn elapse(&mut self, by: Duration) {
            if let Some(n) = &mut self.name {
                n.last_ago += by;
            }
            if let Some(c) = &mut self.client {
                c.last_ago += by;
                c.since_ago += by;
            }
        }

        fn admit(&mut self) -> Result<(), Duration> {
            self.record(self.name, true)
        }

        /// One try under a name this address has not used. The address counter still applies.
        fn admit_new_name(&mut self) -> Result<(), Duration> {
            self.record(None, false)
        }

        fn record(&mut self, name: Option<NameStrikes>, keep_name: bool) -> Result<(), Duration> {
            let since_ago = self.client.map(|c| c.since_ago).unwrap_or(Duration::ZERO);
            let counted = admit(name, self.client)?;
            if keep_name {
                self.name = Some(NameStrikes {
                    count: counted.name_count,
                    last_ago: Duration::ZERO,
                });
            }
            self.client = Some(ClientStrikes {
                count: counted.client_count,
                since_ago: if counted.client_window_reset {
                    Duration::ZERO
                } else {
                    since_ago
                },
                last_ago: Duration::ZERO,
            });
            Ok(())
        }

        fn credit(&mut self) {
            self.name = None;
            if let Some(c) = &mut self.client {
                c.count = credit(c.count);
            }
        }
    }

    #[test]
    fn a_name_pauses_after_five_wrong_tries_then_allows_one_a_minute() {
        let mut carol = Mem::new();
        for _ in 0..NAME_TRIES {
            assert!(carol.admit().is_ok());
        }
        assert_eq!(
            carol.admit().err(),
            Some(NAME_PAUSE),
            "the sixth waits a minute"
        );
        // Another address isn't held up by these guesses, nor is another name.
        let mut other_address = Mem::new();
        assert!(other_address.admit().is_ok());
        let mut dave = Mem::new();
        assert!(dave.admit().is_ok());
        // After the pause: one more try, then another pause.
        carol.elapse(NAME_PAUSE);
        assert!(carol.admit().is_ok());
        carol.elapse(SEC);
        assert!(carol.admit().is_err());
    }

    #[test]
    fn a_right_password_clears_the_wrong_tries() {
        let mut carol = Mem::new();
        for _ in 0..NAME_TRIES - 1 {
            carol.admit().unwrap();
        }
        carol.admit().unwrap();
        carol.credit();
        for _ in 0..NAME_TRIES {
            assert!(carol.admit().is_ok());
        }
    }

    #[test]
    fn an_address_gets_thirty_wrong_tries_a_minute_across_names() {
        let mut address = Mem::new();
        for _ in 0..CLIENT_TRIES {
            assert!(address.admit_new_name().is_ok());
        }
        assert!(address.admit_new_name().is_err());
        let mut other = Mem::new();
        assert!(other.admit().is_ok());
        address.elapse(CLIENT_WINDOW);
        assert!(address.admit_new_name().is_ok());
    }

    #[test]
    fn right_sign_ins_dont_use_up_an_address() {
        let mut address = Mem::new();
        for _ in 0..CLIENT_TRIES * 3 {
            address.admit().unwrap();
            address.credit();
        }
        assert!(address.admit().is_ok());
    }

    #[test]
    fn a_burst_is_counted_before_any_answer() {
        let mut carol = Mem::new();
        let mut allowed = 0;
        for _ in 0..100 {
            if carol.admit().is_ok() {
                allowed += 1;
            }
        }
        assert_eq!(allowed, NAME_TRIES);
    }
}
