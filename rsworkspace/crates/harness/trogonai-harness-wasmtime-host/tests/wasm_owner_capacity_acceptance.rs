//! Public owner cleanup, cancellation and bounded-admission regressions.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

#[path = "support/owner_context.rs"]
mod owner_context_tests;

#[path = "support/owner_artifacts.rs"]
mod owner_artifacts_tests;

#[path = "support/owner_process.rs"]
mod owner_process_tests;

#[path = "support/owner_mcp.rs"]
mod owner_mcp_tests;

#[path = "support/owner_epoch.rs"]
mod owner_epoch_tests;
