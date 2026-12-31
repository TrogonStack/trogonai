#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Files domain contracts (ADR#0108).

#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "buffa-codegen emits each message's view module beside the message it views, so the generated tree is cyclic by construction and is not edited here"
    )
)]
mod r#gen;
pub mod imports;

pub use r#gen::trogonai::files::downloads::v1alpha1 as downloads_v1alpha1;
pub use trogonai_identity_proto::trogonai::files::types::v1alpha1 as types_v1alpha1;
