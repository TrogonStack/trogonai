use std::{error::Error, future::Future, time::Instant};

use trogon_decider_runtime::{EventId, StreamPosition};
use trogon_identity_types::SubjectPrincipal;

use crate::{SessionKey, wire};

pub struct CreateAdmission<'a> {
    pub caller: &'a SubjectPrincipal,
    pub key: &'a SessionKey,
    pub command: &'a wire::CreateSession,
    pub original_command: &'a [u8],
}

pub struct ReadyPlanAdmission<'a> {
    pub caller: &'a SubjectPrincipal,
    pub key: &'a SessionKey,
    pub session: &'a wire::SessionStarted,
    pub original_session: &'a [u8],
}

pub struct DispatchAdmission<'a> {
    pub caller: &'a SubjectPrincipal,
    pub key: &'a SessionKey,
    pub parent: &'a wire::SessionStarted,
    pub original_parent: &'a [u8],
    pub command: &'a wire::DispatchDelegation,
    pub original_command: &'a [u8],
    pub attempt: Option<AttemptSource<'a>>,
}

pub struct ChildAdmission<'a> {
    pub caller: &'a SubjectPrincipal,
    pub parent_key: &'a SessionKey,
    pub child_key: &'a SessionKey,
    pub parent: &'a wire::SessionStarted,
    pub original_parent: &'a [u8],
    pub dispatch: &'a wire::DelegationDispatched,
    pub original_dispatch: &'a [u8],
    pub creation: &'a wire::CreateChildSession,
    pub dispatch_event_id: EventId,
    pub dispatch_ordinal: u64,
    pub parent_position: StreamPosition,
    pub attempt: Option<AttemptSource<'a>>,
}

pub struct AttemptSource<'a> {
    pub started: &'a wire::ExecutionAttemptStarted,
    pub original_started: &'a [u8],
    pub ready: Option<&'a wire::ExecutionAttemptReady>,
    pub original_ready: Option<&'a [u8]>,
}

/// Real resource owners supply current source, plan, lifecycle and caller authority.
/// A decoded plan or claimed Ready reference cannot replace those retained authorities.
pub trait SessionAdmission: Send + Sync {
    type Error: Error + Send + Sync + 'static;
    type Lease: SessionAdmissionLease;

    fn authorize_source(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
    ) -> impl Future<Output = Result<Self::Lease, Self::Error>> + Send;

    fn authorize_create(
        &self,
        material: CreateAdmission<'_>,
    ) -> impl Future<Output = Result<Self::Lease, Self::Error>> + Send;

    fn authorize_dispatch(
        &self,
        material: DispatchAdmission<'_>,
    ) -> impl Future<Output = Result<Self::Lease, Self::Error>> + Send;

    fn authorize_child(
        &self,
        material: ChildAdmission<'_>,
    ) -> impl Future<Output = Result<Self::Lease, Self::Error>> + Send;
}

pub trait SessionAdmissionLease: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    fn require_live(&self) -> Result<(), Self::Error>;

    fn deadline(&self) -> Instant;

    fn withdrawn(&self) -> impl Future<Output = ()> + Send;
}

/// Revalidates the immutable plan against its current owners before reading its identity.
pub trait ReadyPlanAuthority: SessionAdmission {
    type PlanIdentity: Send;

    fn authorize_ready_plan(
        &self,
        material: ReadyPlanAdmission<'_>,
    ) -> impl Future<Output = Result<(Self::PlanIdentity, Self::Lease), Self::Error>> + Send;
}

pub struct AssistantStartAdmission<'a, I> {
    pub caller: &'a SubjectPrincipal,
    pub key: &'a SessionKey,
    pub identity: &'a I,
    pub command: &'a wire::StartAssistantMessage,
    pub original_command: &'a [u8],
    pub attempt: AttemptSource<'a>,
}

/// Reading a Ready plan does not authorize recording a generation.
pub trait AssistantStartAuthority: ReadyPlanAuthority {
    fn authorize_assistant_start(
        &self,
        material: AssistantStartAdmission<'_, Self::PlanIdentity>,
    ) -> impl Future<Output = Result<Self::Lease, Self::Error>> + Send;
}

/// A user prompt is a separate write from starting a provider generation.
pub struct UserMessageAdmission<'a, I> {
    pub caller: &'a SubjectPrincipal,
    pub key: &'a SessionKey,
    pub identity: &'a I,
    pub command: &'a wire::RecordUserMessage,
    pub original_command: &'a [u8],
    pub attempt: AttemptSource<'a>,
}

pub trait UserMessageAuthority: ReadyPlanAuthority {
    fn authorize_user_message(
        &self,
        material: UserMessageAdmission<'_, Self::PlanIdentity>,
    ) -> impl Future<Output = Result<Self::Lease, Self::Error>> + Send;
}

/// Original command bytes from the trusted runtime. The variants select
/// different protobuf contracts and separate idempotency namespaces.
#[derive(Clone, Copy)]
pub enum AssistantOutcomeCommand<'a> {
    Complete(&'a [u8]),
    Fail(&'a [u8]),
}

pub struct AssistantOutcomeAdmission<'a, I> {
    pub caller: &'a SubjectPrincipal,
    pub key: &'a SessionKey,
    pub identity: &'a I,
    pub attempt: AttemptSource<'a>,
    pub start: &'a wire::AssistantMessageStarted,
    pub command: AssistantOutcomeCommand<'a>,
}

/// Settlement requires an independent owner of the observed runtime result.
pub trait AssistantOutcomeAuthority: ReadyPlanAuthority {
    fn authorize_assistant_outcome(
        &self,
        material: AssistantOutcomeAdmission<'_, Self::PlanIdentity>,
    ) -> impl Future<Output = Result<Self::Lease, Self::Error>> + Send;
}

/// An execution owner must authenticate the caller and bind this exact
/// launch to its independently measured host and current plan.
pub struct AttemptStartAdmission<'a, I> {
    pub caller: &'a SubjectPrincipal,
    pub key: &'a SessionKey,
    pub identity: &'a I,
    pub command: &'a wire::StartExecutionAttempt,
    pub original_command: &'a [u8],
}

/// The owner verifies the supervisor evidence against the recorded start.
/// A caller-supplied claim check by itself cannot establish readiness.
pub struct AttemptReadyAdmission<'a, I> {
    pub caller: &'a SubjectPrincipal,
    pub key: &'a SessionKey,
    pub identity: &'a I,
    pub command: &'a wire::MarkExecutionAttemptReady,
    pub original_command: &'a [u8],
    pub attempt: AttemptSource<'a>,
}

/// Plan readers must opt into each execution write under a separate live lease.
pub trait ExecutionAttemptAuthority: ReadyPlanAuthority {
    fn authorize_attempt_start(
        &self,
        material: AttemptStartAdmission<'_, Self::PlanIdentity>,
    ) -> impl Future<Output = Result<Self::Lease, Self::Error>> + Send;

    fn authorize_attempt_ready(
        &self,
        material: AttemptReadyAdmission<'_, Self::PlanIdentity>,
    ) -> impl Future<Output = Result<Self::Lease, Self::Error>> + Send;
}

/// The execution owner independently authenticates a non-success outcome.
/// An exact retry supplies the retired attempt until its successor starts.
pub struct AttemptEndAdmission<'a, I> {
    pub caller: &'a SubjectPrincipal,
    pub key: &'a SessionKey,
    pub identity: &'a I,
    pub command: &'a wire::EndExecutionAttempt,
    pub original_command: &'a [u8],
    pub attempt: AttemptSource<'a>,
}

pub trait AttemptEndAuthority: ReadyPlanAuthority {
    fn authorize_attempt_end(
        &self,
        material: AttemptEndAdmission<'_, Self::PlanIdentity>,
    ) -> impl Future<Output = Result<Self::Lease, Self::Error>> + Send;
}
