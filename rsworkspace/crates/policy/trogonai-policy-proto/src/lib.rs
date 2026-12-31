//! Policy protobuf types: agent budgets and rate limits, connection and delegation
//! permissions, holds, and model ceilings. Types only, so a gateway can read policy
//! without linking the decider runtime.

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
pub use trogonai::policy::{
    agent_budgets, agent_rate_limits, connection_permissions, delegation_permissions, holds, model_ceilings,
};
