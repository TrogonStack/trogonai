//! Rex adapter contract (trogonai.rex.v1) protobuf types. The Rex WebSocket and NATS runtime live in the rex-nats crate.

#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "buffa-codegen emits each message's view module beside the message it views, so the generated tree is cyclic by construction and is not edited here"
    )
)]
mod r#gen;

pub use r#gen::trogonai::rex::v1;
