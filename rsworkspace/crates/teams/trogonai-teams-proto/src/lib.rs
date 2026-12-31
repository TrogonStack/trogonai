#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Team membership events and snapshots for the Decider runtime.

mod codec;
#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "buffa-codegen emits each message's view module beside the message it views, so the generated tree is cyclic by construction and is not edited here"
    )
)]
mod r#gen;
mod runtime;

pub use codec::TeamEventPayloadError;
pub use r#gen::trogonai::teams::state::v1alpha1::TeamStateSnapshot;
pub use r#gen::trogonai::teams::v1alpha1::{
    __buffa::oneof::team_event::Event, MemberAdded, MemberRemoved, TeamCreated, TeamEvent, TeamId, TeamScope,
};
pub use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId as TenantId;
pub use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::AgentId;
pub use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

#[cfg(test)]
mod tests;
