//! Team membership requests, responses, events and snapshots.

mod codec;
#[cfg(feature = "teams-runtime")]
mod runtime;

pub use crate::r#gen::trogon::hierarchy::v1alpha1::NodeId as TenantId;
pub use crate::r#gen::trogonai::agents::agents::v1alpha1::AgentId;
pub use crate::r#gen::trogonai::projects::projects::v1alpha1::ProjectId;
pub use crate::r#gen::trogonai::teams::state::v1alpha1::TeamStateSnapshot;
pub use crate::r#gen::trogonai::teams::v1alpha1::__buffa::oneof::job_dependency::Target as JobDependencyTarget;
pub use crate::r#gen::trogonai::teams::v1alpha1::{
    __buffa::oneof::team_event::Event, AddMemberRequest, AddMemberResponse, AdvanceReaderCursorRequest,
    AdvanceReaderCursorResponse, AnswerSessionInputRequest, AnswerSessionInputResponse, ArchiveChannelRequest,
    ArchiveChannelResponse, CancelJobRequest, CancelJobResponse, CancelWorkRequest, CancelWorkResponse, ChannelPost,
    ChannelPostCapacity, ChannelSummary, ClaimPrivateWorkRequest, ClaimPrivateWorkResponse, ClaimWorkRequest,
    ClaimWorkResponse, CompleteWorkRequest, CompleteWorkResponse, ControlHandoffRequest, ControlHandoffResponse,
    CreateChannelRequest, CreateChannelResponse, CreateTeamRequest, CreateTeamResponse, DelegationBound, EligibleWork,
    GetActivityRequest, GetActivityResponse, GetDelegationRequest, GetDelegationResponse, GetDirectRoutesRequest,
    GetDirectRoutesResponse, GetHandoffHistoryRequest, GetHandoffHistoryResponse, GetJobRequest, GetJobResponse,
    GetReviewCycleRequest, GetReviewCycleResponse, GetRoleGrantRequest, GetRoleGrantResponse, GetSessionInputRequest,
    GetSessionInputResponse, GetTeamRequest, GetTeamResponse, GetWorkRequest, GetWorkResponse, GrantDelegationRequest,
    GrantDelegationResponse, HandoffActivity, HandoffDecision, HandoffWorkRequest, JobDependency, JobPanelDef,
    JobPanelView, JobPlan, JobReviewView, JobStepDef, JobStepView, JobView, JoinChannelRequest, JoinChannelResponse,
    LeaveChannelRequest, LeaveChannelResponse, ListChannelsRequest, ListChannelsResponse, ListEligibleWorkRequest,
    ListEligibleWorkResponse, ManagedAgentPresence, MemberAdded, MemberRemoved, OfferPrivateWorkRequest,
    OfferPrivateWorkResponse, OfferWorkRequest, OfferWorkResponse, OpenJobRequest, OpenJobResponse,
    PostToChannelRequest, PostToChannelResponse, PrepareChannelRotationRequest, PrepareChannelRotationResponse,
    ReadChannelRequest, ReadChannelResponse, ReduceDelegationRequest, ReduceDelegationResponse, ReduceRoleGrantRequest,
    ReduceRoleGrantResponse, RemoveMemberRequest, RemoveMemberResponse, RenewWorkRequest, RenewWorkResponse,
    RequestSessionInputRequest, RequestSessionInputResponse, RevokeDelegationRequest, RevokeDelegationResponse,
    RevokeRoleGrantRequest, RevokeRoleGrantResponse, RoleGrantView, RotateChannelRequest, RotateChannelResponse,
    SessionInput, SetDirectRoutesRequest, SetDirectRoutesResponse, SubmitReviewRequest, SubmitReviewResponse,
    SubmitStepResultRequest, SubmitStepResultResponse, Team, TeamCreated, TeamEvent, TeamId, TeamScope, TeamWorkUsage,
    WorkView, WorkerMatch,
};
#[cfg(feature = "session-contracts")]
pub use crate::session_gen::trogonai::agents::agents::v1alpha1::AgentLifecycle;
pub use codec::TeamEventPayloadError;

#[cfg(test)]
mod tests;
