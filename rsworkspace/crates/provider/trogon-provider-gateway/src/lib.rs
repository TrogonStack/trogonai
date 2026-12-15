#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

#[cfg(test)]
#[path = "../../../harness/trogonai-harness-wasmtime-host/tests/support/artifacts.rs"]
mod guest_artifacts;

#[cfg(test)]
mod test_registration;

mod health;
mod http;
pub mod provider_connection;
mod readiness;

pub use health::Health;
pub use http::router;
pub use readiness::Readiness;
