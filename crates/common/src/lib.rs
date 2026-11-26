//! Shared code for the Payment System services.
//!
//! - [`server`]: logging, ports, security headers and graceful shutdown for every service.
//! - [`accounts`]: accounts and their status rules.
//! - [`broker`]: the types the Broker returns and a typed client the web apps use to call it.
//! - [`instructions`]: payment instructions (payments, transfers, disbursements) and their rules.
//! - [`instruction_pages`]: ready-made list / create / status pages for one instruction kind.
//! - [`money`]: parsing and formatting amounts with each currency's decimals.
//! - [`webapp`]: the web app shell the Payment, Transfer and Account apps run on.

// Lets shared templates call `common::…` functions even when they're compiled inside
// this crate (e.g. base.html's `common::webapp::hub_url()`).
extern crate self as common;

/// Generates Display and FromStr for a status-like enum from its `ALL` list and `as_str`,
/// so each name is written once. Defined before the modules so they can all use it.
macro_rules! string_enum {
    ($t:ty, $what:literal) => {
        impl ::std::fmt::Display for $t {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl ::std::str::FromStr for $t {
            type Err = String;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::ALL
                    .into_iter()
                    .find(|v| v.as_str() == s)
                    .ok_or_else(|| {
                        let names: Vec<_> = Self::ALL.iter().map(|v| v.as_str()).collect();
                        format!(
                            "unknown {} {s:?} (expected one of: {})",
                            $what,
                            names.join(", ")
                        )
                    })
            }
        }
    };
}

pub mod accounts;
pub mod broker;
pub mod instruction_pages;
pub mod instructions;
pub mod money;
pub mod server;
pub mod webapp;
