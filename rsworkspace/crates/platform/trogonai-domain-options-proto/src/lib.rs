//! The protobuf options `protoc-gen-trogon-domain` reads at build time: the domain
//! annotations and the `buf.validate` rules (ADR 0064). No wire type refers to them.

#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "buffa-codegen emits each message's view module beside the message it views, so the generated tree is cyclic by construction and is not edited here"
    )
)]
mod r#gen;

pub use r#gen::{buf::validate, trogonai::domain::v1alpha1 as options};
