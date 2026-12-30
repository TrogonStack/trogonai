//! Execution service for one scheduler-issued attempt. The runtime stays
//! private so this handle cannot create Sessions, delegate or write messages.

#[cfg(any(test, feature = "trusted-acp-peer"))]
mod handoff;
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub use handoff::HandoffReady;
mod policy;
mod storage;

pub use storage::SupervisedSession;

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use buffa::Message as _;
use tokio::sync::watch;
use trogon_decider_runtime::{StreamAppend, StreamPosition, StreamRead};
use trogon_identity_types::SubjectPrincipal;
use trogon_session_plan::{ManagedPlanAdmission, ManagedPlanSourceLease, PlanError, PlanOwners, RegisteredPlanDecoder};
use trogon_session_store::{SessionAdmissionLease, SessionError, SessionFactCodec, SessionKey, SessionRuntime};

use super::{
    ApprovalLease, ApprovedEndCommand, ApprovedLaunch, ApprovedStartCommand, ReadyLaunch, SupervisorReady,
    TenantAccount, wire,
};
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

enum ExitAuthority {
    InProcess,
    Broker,
}

struct Registration {
    launch: ReadyLaunch,
    lease: ApprovalLease,
    supervisor: Arc<SupervisorReady>,
    #[cfg(any(test, feature = "trusted-acp-peer"))]
    retired: std::sync::atomic::AtomicBool,
}

/// Bind once per attempt on the execution service. Keep the same owner across
/// ambiguous writes. A replacement supervisor needs a new attempt and keys.
pub struct SupervisedAttempt<S, O, C> {
    store: Arc<S>,
    owners: Arc<O>,
    codec: Arc<C>,
    launch: IssuedLaunch,
    exit_authority: ExitAuthority,
    started: OnceLock<[u8; 32]>,
    ready: OnceLock<Arc<Registration>>,
}

impl<S, O, C> SupervisedAttempt<S, O, C>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
    O: PlanOwners<PlanLease: ManagedPlanSourceLease>,
    C: SessionFactCodec,
{
    pub fn new(store: Arc<S>, owners: Arc<O>, codec: Arc<C>, launch: IssuedLaunch) -> Self {
        Self::with_authority(store, owners, codec, launch, ExitAuthority::InProcess)
    }

    fn with_authority(
        store: Arc<S>,
        owners: Arc<O>,
        codec: Arc<C>,
        launch: IssuedLaunch,
        exit_authority: ExitAuthority,
    ) -> Self {
        Self {
            store,
            owners,
            codec,
            launch,
            exit_authority,
            started: OnceLock::new(),
            ready: OnceLock::new(),
        }
    }

    /// Use the scheduler's original coordinates and withdrawal signal together.
    /// The service must open the store, codec and plan owner for this tenant.
    pub fn from_approval(
        store: Arc<S>,
        owners: Arc<O>,
        codec: Arc<C>,
        tenant: &TenantAccount,
        approval: ApprovedStartCommand,
    ) -> Result<Self, PlanError> {
        let pins = approval.pins;
        if &pins.tenant != tenant {
            return Err(PlanError::OriginalSourceMismatch);
        }
        let start = IssuedExecutionCommand::bind(pins.original, approval.live, approval.deadline)?;
        Ok(Self::with_authority(
            store,
            owners,
            codec,
            IssuedLaunch {
                tenant: pins.tenant,
                key: pins.key,
                caller: pins.caller,
                start,
            },
            ExitAuthority::Broker,
        ))
    }

    /// Retire only the execution approved by the exit observer. The runtime
    /// checks the command's attempt ID against the same authenticated start.
    pub async fn end_approved(&self, approval: &ApprovedEndCommand) -> Result<StreamPosition, SessionError> {
        let pins = &approval.pins;
        if pins.tenant != self.launch.tenant || pins.key != self.launch.key || pins.caller != self.launch.caller {
            return Err(SessionError::SourceChanged);
        }
        let exit = IssuedExecutionCommand::bind(pins.original.clone(), approval.live.clone(), approval.deadline)
            .map_err(|error| SessionError::Admission(Box::new(error)))?;
        self.retire(&exit).await
    }

    /// Retire an abandoned attempt after the exit observer confirms termination.
    /// Bind the store, owners and codec to the authenticated tenant independently.
    /// The observer's digest must match the recorded Started fact. This operation
    /// grants no authority to start an attempt or publish Ready evidence.
    pub async fn retire_after_loss(
        store: Arc<S>,
        owners: Arc<O>,
        codec: Arc<C>,
        tenant: &TenantAccount,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        approval: &super::ApprovedRecoveredExit,
    ) -> Result<StreamPosition, SessionError> {
        let pins = &approval.pins;
        if &pins.end.tenant != tenant || &pins.end.caller != caller || &pins.end.key != key {
            return Err(SessionError::SourceChanged);
        }
        let exit = IssuedExecutionCommand::bind(pins.end.original.clone(), approval.live.clone(), approval.deadline)
            .map_err(|error| SessionError::Admission(Box::new(error)))?;
        let policy = AttemptPolicy {
            owners: owners.as_ref(),
            caller,
            key,
            phase: Phase::End(&exit, &pins.start_digest),
        };
        Self::scoped_runtime(store, codec, policy)?
            .end_execution_attempt(caller, key, &exit.original)
            .await
    }

    fn runtime<'a>(
        &'a self,
        phase: Phase<'a>,
    ) -> Result<SessionRuntime<S, ManagedPlanAdmission<AttemptPolicy<'a, O>>, C>, SessionError> {
        let policy = AttemptPolicy {
            owners: self.owners.as_ref(),
            caller: &self.launch.caller,
            key: &self.launch.key,
            phase,
        };
        Self::scoped_runtime(self.store.clone(), self.codec.clone(), policy)
    }

    fn scoped_runtime(
        store: Arc<S>,
        codec: Arc<C>,
        policy: AttemptPolicy<'_, O>,
    ) -> Result<SessionRuntime<S, ManagedPlanAdmission<AttemptPolicy<'_, O>>, C>, SessionError> {
        let admission = ManagedPlanAdmission::new(RegisteredPlanDecoder::managed_primary_contract(), Arc::new(policy))
            .map_err(|error| SessionError::Admission(Box::new(error)))?;
        Ok(SessionRuntime::new(store, Arc::new(admission), codec))
    }

    /// Return the authenticated Started digest for the launch inventory.
    pub async fn start(&self) -> Result<(StreamPosition, [u8; 32]), SessionError> {
        let launch = &self.launch;
        let result = self
            .runtime(Phase::Start(&launch.start))?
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
            .set(Arc::new(Registration {
                launch: pins,
                lease,
                supervisor,
                #[cfg(any(test, feature = "trusted-acp-peer"))]
                retired: std::sync::atomic::AtomicBool::new(false),
            }))
            .map_err(|_| PlanError::OriginalSourceMismatch)
    }

    /// Each retry verifies the supervisor's confirmed object against the
    /// admitted plan and the approved launch before the guarded append.
    pub async fn mark_ready(&self, original: &[u8]) -> Result<StreamPosition, SessionError> {
        let ready = self.ready.get().ok_or(SessionError::SourceChanged)?;
        self.runtime(Phase::Ready {
            registration: ready,
            start: &self.launch.start,
        })?
        .mark_execution_attempt_ready(&self.launch.caller, &self.launch.key, original)
        .await
    }

    /// Only for launches issued in process. Broker-scheduled attempts always
    /// require the exit observer's independent approval through end_approved.
    pub async fn end(&self, exit: &IssuedExecutionCommand) -> Result<StreamPosition, SessionError> {
        if matches!(self.exit_authority, ExitAuthority::Broker) {
            return Err(SessionError::SourceChanged);
        }
        self.retire(exit).await
    }

    async fn retire(&self, exit: &IssuedExecutionCommand) -> Result<StreamPosition, SessionError> {
        let digest = self.started.get().ok_or(SessionError::SourceChanged)?;
        let position = self
            .runtime(Phase::End(exit, digest))?
            .end_execution_attempt(&self.launch.caller, &self.launch.key, &exit.original)
            .await?;
        #[cfg(any(test, feature = "trusted-acp-peer"))]
        if let Some(ready) = self.ready.get() {
            ready.retired.store(true, std::sync::atomic::Ordering::Release);
        }
        Ok(position)
    }
}
