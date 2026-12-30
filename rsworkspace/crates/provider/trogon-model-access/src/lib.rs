//! Model Access owns provider connections, validation and authorized Session execution.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

#[cfg(test)]
#[path = "../../../harness/trogonai-harness-wasmtime-host/tests/support/artifacts.rs"]
mod guest_artifacts;

#[cfg(test)]
#[path = "../../../credential/trogon-secrets-service/tests/support/session_lease_custody.rs"]
mod session_lease_custody;

#[cfg(any(test, feature = "test-support"))]
pub mod test_registration;

#[cfg(any(test, feature = "test-support"))]
pub mod test_gateway;

pub mod provider_connection;
