//! The Agent Vault trusted-fill worker (ADR#0116).
//!
//! It answers the service's `agent_vault.processor.trusted_fill.Execute`
//! requests: it checks the agent's browser page is on the login's allowed
//! origin, reads the password from the Secret Store into a zeroizing buffer,
//! and drives the page over the Chrome DevTools Protocol to fill the username
//! and password and submit. The password is only ever sent as the text of an
//! `Input.insertText` command, never inside a script.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

pub mod cdp;
pub mod directory;
pub mod driver;
pub mod failure;
pub mod kv_ledger;
pub mod ledger;
pub mod origin;
pub mod passwords;
pub mod request;
pub mod serve;
pub mod worker;

pub use failure::FillFailure;
pub use worker::TrustedFillWorker;

/// The subject the worker answers on, the same the service's adapter asks on.
pub use trogon_agent_vault_service::adapters::trusted_fill::TRUSTED_FILL_SUBJECT;
