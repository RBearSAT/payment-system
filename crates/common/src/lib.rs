//! Shared code for the Payment System services.
//!
//! - [`server`]: logging, ports, security headers and graceful shutdown for every service.
//! - [`accounts`]: accounts (US, UK and EU bank accounts and cards) and their rules.
//! - [`account_rules`]: checks for routing numbers, sort codes, IBANs, BICs and cards.
//! - [`billers`]: the biller directory, and how each biller is paid (check or ACH).
//! - [`certificates`]: certificates of deposit (term deposits): their terms and penalty.
//! - [`broker`]: the types the Broker returns and a typed client the web apps use to call it.
//! - [`dates`]: payment dates, weekdays, and when a payment can no longer change.
//! - [`instructions`]: payment instructions (payments, transfers, disbursements) and their rules.
//! - [`instruction_pages`] and [`instruction_api`]: the list / create / cancel API for one
//!   collection of instructions.
//! - [`html`]: the few pages still drawn on the server (sign-in, errors).
//! - [`request_id`]: one ID per browser request, carried to every service it reaches.
//! - [`money`]: parsing and formatting amounts with each currency's decimals.
//! - [`products`]: deposit products and their versioned terms.
//! - [`sensitive`]: [`sensitive::Sensitive`] for plain-text numbers, and masking.
//! - [`settlement`]: what the Broker and the Settlement app exchange to write
//!   transaction files.
//! - [`webapp`] and [`webapi`]: the shell every web component runs on, and its JSON API.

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

pub mod account_rules;
pub mod accounts;
pub mod bank_identity;
pub mod billers;
pub mod broker;
pub mod certificates;
pub mod correspondent;
pub mod dates;
pub mod deposit_days;
pub mod fx;
pub mod gl;
pub mod html;
pub mod identity_token;
pub mod instruction_api;
pub mod instruction_pages;
pub mod instructions;
pub mod ledger;
pub mod money;
pub mod notices;
pub mod owner_groups;
pub mod pace;
pub mod products;
pub mod request_id;
pub mod sensitive;
pub mod server;
pub mod session;
pub mod settlement;
pub mod shared_token;
pub mod statements;
pub mod throttle;
pub mod users;
pub mod webapi;
pub mod webapp;
