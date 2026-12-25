//! Agent Vault application service (ADR#0119).
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        inline_module_block,
        reason = "the service keeps focused unit tests beside the implementation they exercise"
    )
)]

pub mod adapters;
pub mod address;
pub mod authorization;
pub mod claims;
pub mod config_admins;
pub mod constants;
pub mod error;
#[cfg(feature = "fake-processors")]
pub mod fake_processors;
pub mod host;
pub mod kv_profiles;
pub mod kv_project_administration;
pub mod memory;
pub mod plaintext;
pub mod ports;
pub mod processors;
mod projection;
pub mod query;
pub mod request;
pub mod secret_store;
pub mod serve;
pub mod service;
mod snapshot;
pub mod store;
pub mod subjects;
mod tail;
pub mod topology;
pub mod wire;
