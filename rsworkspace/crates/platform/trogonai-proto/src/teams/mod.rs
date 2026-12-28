//! Team membership requests, responses, events and snapshots.

mod codec;
#[cfg(feature = "teams-runtime")]
mod runtime;

pub use crate::r#gen::trogon::hierarchy::v1alpha1::NodeId as TenantId;
pub use crate::r#gen::trogonai::agents::agents::v1alpha1::AgentId;
pub use crate::r#gen::trogonai::projects::projects::v1alpha1::ProjectId;
pub use crate::r#gen::trogonai::teams::state::v1alpha1::TeamStateSnapshot;
pub use crate::r#gen::trogonai::teams::v1alpha1::{
    __buffa::oneof::team_event::Event, AddMemberRequest, AddMemberResponse, AdvanceReaderCursorRequest,
    AdvanceReaderCursorResponse, ArchiveChannelRequest, ArchiveChannelResponse, ChannelPost, ControlHandoffRequest,
    ControlHandoffResponse, CreateChannelRequest, CreateChannelResponse, CreateTeamRequest, CreateTeamResponse,
    GetActivityRequest, GetActivityResponse, GetTeamRequest, GetTeamResponse, HandoffActivity, JoinChannelRequest,
    JoinChannelResponse, LeaveChannelRequest, LeaveChannelResponse, MemberAdded, MemberRemoved, PostToChannelRequest,
    PostToChannelResponse, ReadChannelRequest, ReadChannelResponse, RemoveMemberRequest, RemoveMemberResponse, Team,
    TeamCreated, TeamEvent, TeamId, TeamScope,
};
#[cfg(feature = "session-contracts")]
pub use crate::session_gen::trogonai::agents::agents::v1alpha1::AgentLifecycle;
pub use codec::TeamEventPayloadError;

#[cfg(test)]
mod tests;
