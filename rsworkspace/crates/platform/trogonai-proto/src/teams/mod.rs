//! Team membership events and snapshots for the Decider runtime.

mod codec;
#[cfg(feature = "teams-runtime")]
mod runtime;

pub use crate::r#gen::trogonai::teams::state::v1alpha1::TeamStateSnapshot;
pub use crate::r#gen::trogonai::teams::v1alpha1::{
    __buffa::oneof::team_event::Event, MemberAdded, MemberRemoved, TeamCreated, TeamEvent, TeamId, TeamScope,
};
pub use codec::TeamEventPayloadError;
pub use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId as TenantId;
pub use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::AgentId;
pub use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

#[cfg(test)]
mod tests;
