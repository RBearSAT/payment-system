//! Shared code for the Payment System services.
//!
//! - [`server`]: logging, ports, security headers and graceful shutdown for every service.
//! - [`broker`]: the types the Broker returns and a typed client the web apps use to call it.
//! - [`instructions`]: payment instructions (payments, transfers, disbursements) and their rules.
//! - [`instruction_pages`]: ready-made list / create / status pages for one instruction kind.
//! - [`money`]: parsing and formatting amounts with each currency's decimals.
//! - [`webapp`]: the web app shell the Payment, Transfer and Account apps run on.

pub mod broker;
pub mod instruction_pages;
pub mod instructions;
pub mod money;
pub mod server;
pub mod webapp;
