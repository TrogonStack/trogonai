//! Enroute hook receiver that publishes verified Git ref changes to NATS JetStream.

pub mod config;
pub mod constants;
pub mod endpoint;
pub mod hook_key;
pub mod proto;
pub mod server;
pub mod signature;

pub use config::EnrouteConfig;
pub use endpoint::EnrouteEndpoint;
pub use hook_key::EnrouteHookKey;
pub use server::{provision, router};

#[cfg(test)]
pub(crate) mod test_support;
