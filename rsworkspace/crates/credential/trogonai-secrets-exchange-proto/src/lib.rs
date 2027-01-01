#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Secrets exchange contract (trogonai.secrets.exchange.v1alpha1) that the release path
//! serves.

#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "buffa-codegen emits each message's view module beside the message it views, so the generated tree is cyclic by construction and is not edited here"
    )
)]
mod r#gen;

pub use r#gen::trogonai;
pub use trogonai::secrets::exchange::v1alpha1;

#[cfg(test)]
mod codec_tests;
