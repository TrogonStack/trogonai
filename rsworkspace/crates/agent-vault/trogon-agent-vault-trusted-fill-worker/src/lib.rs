//! The Agent Vault trusted-fill worker (ADR#0119).
//!
//! It answers the service's `agent_vault.processor.trusted_fill.Execute`
//! requests: it checks the agent's browser page is on the login's allowed
//! origin, reads the password from the Secret Store into a zeroizing buffer,
//! and drives the page over the Chrome DevTools Protocol to fill the username
//! and password and submit. The password is only ever sent as the text of an
//! `Input.insertText` command, never inside a script.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        constant_outside_constants_module,
        reason = "these constants are part of the worker's existing public and private API"
    )
)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        inline_module_block,
        reason = "the worker keeps focused unit tests beside the implementation they exercise"
    )
)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "the worker builds dynamic Chrome DevTools Protocol payloads"
    )
)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        error_type_naming,
        reason = "FillFailure is the established public domain error name"
    )
)]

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
