//! Evaluation protobuf types (ADR 0072): rubrics and their bindings, the agent
//! candidates and proposals they judge, and who may give a verdict.

pub mod bindings;
#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "buffa-codegen emits each message's view module beside the message it views, so the generated tree is cyclic by construction and is not edited here"
    )
)]
mod r#gen;

pub use r#gen::trogonai::agents::{candidates, proposals};
pub use r#gen::trogonai::evaluation::rubrics;
pub use r#gen::trogonai::policy::verdict_authorities;
