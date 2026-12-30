//! Pure decisions for a project team's membership in existing Agents.

mod channel;
mod commands;
pub mod input;
pub mod role_policy;
pub mod work;
pub mod workflow;

pub use channel::{
    AdvanceReaderCursor, ArchiveChannel, CHANNEL_HISTORY_LIMIT, CHANNEL_POST_CAPACITY_LOW_MAX, CHANNEL_RECOVERY_LIMIT,
    ChannelArchived, ChannelCreated, ChannelError, ChannelEvent, ChannelPostCapacity, ChannelPrincipal,
    ChannelRecoveryAction, ChannelRecoveryEvent, ChannelRecoveryId, ChannelRecoveryState, ChannelRotated, ChannelScope,
    ChannelState, ChannelStateSnapshot, ChannelStreamId, CreateChannel, DedupRecord, IdempotencyKey, JoinChannel,
    LeaveChannel, MemberJoined, MemberLeft, MessageId, MessagePosted, PostToChannel, PostedMeta, ReaderCursorAdvanced,
    RecoverChannel, RotateChannel, SealedPayloadRef, filter_visible_events,
};
pub use commands::{AddMember, CreateTeam, MemberId, RemoveMember, TeamError, TeamState, TeamStreamId};
pub use work::{
    Budget, CallerId, CancelWork, CapabilityId, ClaimWork, ClaimWorkParams, CompleteWork, CompleteWorkParams,
    CorrelationId, FencingToken, OfferId, OfferWork, PRIVATE_WORK_ATTEMPT_LIMIT, PrivateRecipient, PrivateWorkFailure,
    RenewWork, RoleId, TaskId, UnixMillis, WORK_HISTORY_LIMIT, WorkCancelled, WorkClaimed, WorkCompleted, WorkError,
    WorkEvent, WorkOffered, WorkPhase, WorkPrivateOffered, WorkRenewed, WorkScope, WorkSnapshot, WorkState,
    WorkStreamId,
};
pub use work::{EvidenceRef as WorkEvidenceRef, ResultId as WorkResultId};
pub use workflow::{
    AgentId, CancelJob, Dependency, JobCancelled, JobId, JobOpened, JobPlan, JobScope, OpenJob, PanelActivated,
    PanelDef, PanelId, PanelSatisfied, PanelStatus, RequestId, ReviewId, ReviewRecorded, StepActivated, StepDef,
    StepId, StepResultAccepted, StepStatus, SubmitReview, SubmitStepResult, WORKFLOW_HISTORY_LIMIT, WorkflowError,
    WorkflowEvent, WorkflowPhase, WorkflowSnapshot, WorkflowState, WorkflowStreamId,
};
pub use workflow::{EvidenceRef as WorkflowEvidenceRef, ResultId as WorkflowResultId};

pub use role_policy::{
    GrantOperatorRole, GrantOperatorRoleParams, OperatorId, OperatorRoleGrant, OperatorRoleGranted,
    OperatorRoleReduced, OperatorRoleRevoked, PolicyIssuerId, PublishRoleCeiling, PublishRoleCeilingParams,
    ROLE_POLICY_HISTORY_LIMIT, ReduceOperatorRole, ReduceOperatorRoleParams, RevokeOperatorRole,
    RevokeOperatorRoleParams, RevokeRoleCeiling, RevokeRoleCeilingParams, RoleCeiling, RoleCeilingPublished,
    RoleCeilingRevoked, RolePolicyActor, RolePolicyError, RolePolicyEvent, RolePolicyPhase, RolePolicyScope,
    RolePolicySnapshot, RolePolicyState, RolePolicyStreamId,
};

// Compatibility aliases matching the standalone commit APIs. Prefer the Work*
// / Workflow* names at the crate root when both domains are in scope.
pub use work::{EvidenceRef, ResultId};
