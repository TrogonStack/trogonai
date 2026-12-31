#![cfg_attr(
    any(test, feature = "test-support"),
    allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)
)]
//! Protobuf types that several TrogonAI domains share.
//!
//! `.config/buf/proto-crates.toml` decides which packages live here. Every
//! generated crate depends on this one, so it holds only packages that change
//! rarely.

#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "buffa-codegen emits each message's view module beside the message it views, so the generated tree is cyclic by construction and is not edited here"
    )
)]
mod r#gen;

#[cfg(feature = "chrono")]
mod constants;
#[cfg(feature = "chrono")]
pub mod convert;
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(serde_json_macro, reason = "assertions compare arbitrary messages with literal JSON")
)]
pub mod test_support;

pub use r#gen::{google, trogon, trogonai};

#[cfg(test)]
mod codec_conformance_tests;
