//! Shared code for the Payment System services.
//!
//! - [`server`]: logging, ports, security headers and graceful shutdown for every service.
//! - [`broker`]: the types the Broker returns and a typed client the web apps use to call it.
//! - [`webapp`]: the web app shell the Payment, Transfer and Account apps run on.

pub mod broker;
pub mod server;
pub mod webapp;
