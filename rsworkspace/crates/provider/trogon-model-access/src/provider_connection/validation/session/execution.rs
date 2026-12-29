//! Execution service for one scheduler-issued attempt. The runtime stays
//! private so this handle cannot create Sessions, delegate or write messages.

mod policy;

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use buffa::Message as _;
use tokio::sync::watch;
use trogon_decider_runtime::{StreamAppend, StreamPosition, StreamRead};
use trogon_identity_types::SubjectPrincipal;
use trogon_session_plan::{ManagedPlanAdmission, ManagedPlanSourceLease, PlanError, PlanOwners, RegisteredPlanDecoder};
use trogon_session_store::{SessionAdmissionLease, SessionError, SessionFactCodec, SessionKey, SessionRuntime};

use super::{ApprovalLease, ApprovedLaunch, ReadyLaunch, SupervisorReady, TenantAccount, wire};
use policy::{AttemptPolicy, Phase};

/// Exact command bytes and one retained decision from an authenticated
/// scheduler or exit observer. Never populate this from a Session RPC.
pub struct IssuedExecutionCommand {
    original: Vec<u8>,
    lease: ApprovalLease,
}

impl IssuedExecutionCommand {
    /// Supply the receiver for this decision only. Any change permanently
    /// invalidates this generation, including a rapid false-then-true update.
    pub fn bind(original: Vec<u8>, live: watch::Receiver<bool>, deadline: Instant) -> Result<Self, PlanError> {
        let lease = ApprovalLease::retain(live, deadline);
        lease.require_live().map_err(|_| PlanError::AuthorityWithdrawn)?;
        Ok(Self { original, lease })
    }
}

/// The launch owner fixes these coordinates independently of the Session reader.
pub struct IssuedLaunch {
    pub tenant: TenantAccount,
    pub key: SessionKey,
    pub caller: SubjectPrincipal,
    pub start: IssuedExecutionCommand,
}

struct Registration {
    launch: ReadyLaunch,
    lease: ApprovalLease,
    supervisor: Arc<SupervisorReady>,
}

/// Bind once per attempt on the execution service. Keep the same owner across
/// ambiguous writes. A replacement supervisor needs a new attempt and keys.
pub struct SupervisedAttempt<S, O, C> {
    store: Arc<S>,
    owners: Arc<O>,
    codec: Arc<C>,
    launch: IssuedLaunch,
    started: OnceLock<[u8; 32]>,
    ready: OnceLock<Registration>,
}

impl<S, O, C> SupervisedAttempt<S, O, C>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
    O: PlanOwners<PlanLease: ManagedPlanSourceLease>,
    C: SessionFactCodec,
{
    pub fn new(store: Arc<S>, owners: Arc<O>, codec: Arc<C>, launch: IssuedLaunch) -> Self {
        Self {
            store,
            owners,
            codec,
            launch,
            started: OnceLock::new(),
            ready: OnceLock::new(),
        }
    }

    fn runtime<'a>(
        &'a self,
        phase: Phase<'a>,
    ) -> Result<SessionRuntime<S, ManagedPlanAdmission<AttemptPolicy<'a, O>>, C>, SessionError> {
        let policy = AttemptPolicy {
            owners: self.owners.as_ref(),
            launch: &self.launch,
            phase,
        };
        let admission = ManagedPlanAdmission::new(RegisteredPlanDecoder::managed_primary_contract(), Arc::new(policy))
            .map_err(|error| SessionError::Admission(Box::new(error)))?;
        Ok(SessionRuntime::new(
            self.store.clone(),
            Arc::new(admission),
            self.codec.clone(),
        ))
    }

    /// Return the authenticated Started digest for the launch inventory.
    pub async fn start(&self) -> Result<(StreamPosition, [u8; 32]), SessionError> {
        let launch = &self.launch;
        let result = self
            .runtime(Phase::Start)?
            .start_execution_attempt(&launch.caller, &launch.key, &launch.start.original)
            .await?;
        if self.started.get_or_init(|| result.1) != &result.1 {
            return Err(SessionError::SourceChanged);
        }
        Ok(result)
    }

    /// Supply the execution inventory's approval and the original supervisor.
    /// The Session reader has neither the registration handle nor the keys.
    pub fn register_ready(&self, approval: ApprovedLaunch, supervisor: Arc<SupervisorReady>) -> Result<(), PlanError> {
        let pins = approval.launch;
        if pins.tenant != self.launch.tenant
            || pins.key != self.launch.key
            || self.started.get() != Some(&pins.start_digest)
            || !supervisor.matches_launch(&pins)
        {
            return Err(PlanError::OriginalSourceMismatch);
        }
        // The Started digest authenticates a fact. Check the separate inventory
        // fields before consuming this attempt's only registration slot.
        let command = wire::StartExecutionAttempt::decode_from_slice(&self.launch.start.original)
            .map_err(|_| PlanError::OriginalSourceMismatch)?;
        if command.execution_attempt_id != pins.attempt
            || command.authenticated_remote_subject.as_deref() != Some(pins.execution_subject.as_str())
            || command.host_artifact_ref.digest.algorithm != "sha256"
            || command.host_artifact_ref.digest.value.as_slice() != pins.host_artifact_digest
        {
            return Err(PlanError::OriginalSourceMismatch);
        }
        self.launch
            .start
            .lease
            .require_live()
            .map_err(|_| PlanError::AuthorityWithdrawn)?;
        let lease = ApprovalLease::retain(approval.live, approval.deadline);
        lease.require_live().map_err(|_| PlanError::AuthorityWithdrawn)?;
        self.ready
            .set(Registration {
                launch: pins,
                lease,
                supervisor,
            })
            .map_err(|_| PlanError::OriginalSourceMismatch)
    }

    /// Each retry verifies the supervisor's confirmed object against the
    /// admitted plan and the approved launch before the guarded append.
    pub async fn mark_ready(&self, original: &[u8]) -> Result<StreamPosition, SessionError> {
        let ready = self.ready.get().ok_or(SessionError::SourceChanged)?;
        self.runtime(Phase::Ready(ready))?
            .mark_execution_attempt_ready(&self.launch.caller, &self.launch.key, original)
            .await
    }

    /// The exit observer retains separate authority so it may retire the
    /// original attempt after launch approval expires or is withdrawn.
    pub async fn end(&self, exit: &IssuedExecutionCommand) -> Result<StreamPosition, SessionError> {
        let digest = self.started.get().ok_or(SessionError::SourceChanged)?;
        self.runtime(Phase::End(exit, digest))?
            .end_execution_attempt(&self.launch.caller, &self.launch.key, &exit.original)
            .await
    }
}
