//! Protobuf identifiers and references that other domains use to name a session.
//!
//! The contracts of the session domain itself are generated separately.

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
pub use trogonai::session::sessions;
