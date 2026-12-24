#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Trusted identity-probe executor for release-reviewed Connector providers.
//!
//! This crate is deliberately separate from Connector control and custody. It
//! opens staged access only inside the registered worker, calls the reviewed
//! provider identity endpoint once, and seals the resulting identity directly
//! to custody. It exposes no normal runtime credential route.

pub mod identity_probe;

pub use identity_probe::*;
