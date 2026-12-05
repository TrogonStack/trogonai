mod api;
mod config;
mod exec;
mod operations;
mod profile;
mod provider;
mod worker;

pub use config::{CelestoConfig, CelestoSize};
pub use profile::capability_profile;
pub use worker::serve;

const PROVIDER: trogon_sandbox_contract::ProviderKind = trogon_sandbox_contract::ProviderKind::Celesto;
