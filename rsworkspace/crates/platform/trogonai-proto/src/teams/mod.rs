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
    ClaimWorkResponse, CompleteWorkRequest, CompleteWorkResponse, ConsumeSessionToolPermissionRequest,
    ConsumeSessionToolPermissionResponse, ControlHandoffRequest, ControlHandoffResponse, CreateChannelRequest,
    CreateChannelResponse, CreateTeamRequest, CreateTeamResponse, DecideSessionToolPermissionRequest,
    DecideSessionToolPermissionResponse, DelegationBound, EligibleWork, GetActivityRequest, GetActivityResponse,
    GetDelegationRequest, GetDelegationResponse, GetDirectRoutesRequest, GetDirectRoutesResponse,
    GetHandoffHistoryRequest, GetHandoffHistoryResponse, GetJobRequest, GetJobResponse, GetReviewCycleRequest,
    GetReviewCycleResponse, GetRoleGrantRequest, GetRoleGrantResponse, GetSessionInputRequest, GetSessionInputResponse,
    GetSessionToolPermissionRequest, GetSessionToolPermissionResponse, GetTeamRequest, GetTeamResponse, GetWorkRequest,
    GetWorkResponse, GrantDelegationRequest, GrantDelegationResponse, HandoffActivity, HandoffDecision,
    HandoffWorkRequest, JobDependency, JobPanelDef, JobPanelView, JobPlan, JobReviewView, JobStepDef, JobStepView,
    JobView, JoinChannelRequest, JoinChannelResponse, LeaveChannelRequest, LeaveChannelResponse, ListChannelsRequest,
    ListChannelsResponse, ListEligibleWorkRequest, ListEligibleWorkResponse, ManagedAgentPresence, MemberAdded,
    MemberRemoved, OfferPrivateWorkRequest, OfferPrivateWorkResponse, OfferWorkRequest, OfferWorkResponse,
    OpenJobRequest, OpenJobResponse, PostToChannelRequest, PostToChannelResponse, ReadChannelRequest,
    ReadChannelResponse, ReduceDelegationRequest, ReduceDelegationResponse, ReduceRoleGrantRequest,
    ReduceRoleGrantResponse, RemoveMemberRequest, RemoveMemberResponse, RenewWorkRequest, RenewWorkResponse,
    RequestSessionInputRequest, RequestSessionInputResponse, RequestSessionToolPermissionRequest,
    RequestSessionToolPermissionResponse, RevokeDelegationRequest, RevokeDelegationResponse, RevokeRoleGrantRequest,
    RevokeRoleGrantResponse, RoleGrantView, SessionInput, SessionToolPermission, SetDirectRoutesRequest,
    SetDirectRoutesResponse, SubmitReviewRequest, SubmitReviewResponse, SubmitStepResultRequest,
    SubmitStepResultResponse, Team, TeamCreated, TeamEvent, TeamId, TeamScope, TeamWorkUsage,
    WithdrawSessionToolPermissionRequest, WithdrawSessionToolPermissionResponse, WorkView, WorkerMatch,
};
#[cfg(feature = "session-contracts")]
pub use crate::session_gen::trogonai::agents::agents::v1alpha1::AgentLifecycle;
pub use codec::TeamEventPayloadError;

#[cfg(test)]
mod tests;
