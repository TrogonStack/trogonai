//! Host-owned activation of acknowledged native SDK input.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_acp::worker_handoff::{WorkerAuthority, WorkerError, WorkerSession};
use trogonai_harness_acp::worker_scheduler::WorkerActivationSource;
pub use trogonai_harness_acp::worker_scheduler::{SchedulerBounds, WorkerBinding};
use trogonai_harness_agent::portable_journal::{InputDisposition, InputKind, Journal, JournalError, JournalState};
use trogonai_harness_host::handoff::{ClaimAccess, HandoffStore, Settlement};
pub use trogonai_harness_host::handoff::{ClaimRequest, HandoffError};
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_session::durable_state::{DurableSessionState, RecoveryCheckpointDisposition, RecoveryToolState};
use trogonai_harness_types::{
    CredentialAuthority, CredentialSource, FileEvidenceAction, ModelRecoveryCause, PersistedToolStatus, ProviderId,
};

use crate::{Clock, Error, JournalCapability, QueueError, System};

/// Existing bounded session host specialized to the SDK transport.
pub type QueuedSessionHost = trogonai_harness_acp::session_host::SessionHost<OfflineTransport>;

/// Existing observation and intake client returned by its admitted host.
pub type QueuedSessionClient = trogonai_harness_acp::session_host::SessionClient<OfflineTransport>;

/// Trusted host configuration that requests authority from the bound store.
/// Input identities and scheduling hints do not supply these request fields.
#[async_trait(?Send)]
pub trait QueuedClaimSource {
    /// Selects a host request in the activation runtime's actual clock domain.
    /// The registered HandoffStore must still confirm the returned request.
    async fn next_request(&self, binding: &WorkerBinding, clock: &dyn Clock) -> Result<ClaimRequest, HandoffError>;
}

impl System {
    /// Registers one admitted capability with the existing application-owned host.
    /// The capability supplies both the exact binding and its journal store.
    pub async fn register_queued(
        &self,
        host: &QueuedSessionHost,
        capability: JournalCapability,
        claims: Rc<dyn QueuedClaimSource>,
    ) -> Result<QueuedSessionClient, Error> {
        self.register_with_admission(host, capability, claims, Admission::Completed)
            .await
    }

    async fn register_with_admission(
        &self,
        host: &QueuedSessionHost,
        capability: JournalCapability,
        claims: Rc<dyn QueuedClaimSource>,
        admission: Admission,
    ) -> Result<QueuedSessionClient, Error> {
        let (session, journal, store) = capability.into_parts()?;
        let baseline = crate::canonical::admit_intake(self, &session).await?;
        let observed = Journal::open(store.clone(), journal.clone())
            .await
            .map_err(crate::queue::journal_error)?;
        admission
            .validate(self, observed.state(), &baseline)
            .map_err(crate::queue::journal_error)?;
        let binding = WorkerBinding { session, journal };
        let source = Rc::new(Activation {
            system: self.clone(),
            binding: binding.clone(),
            store: store.clone(),
            claims,
            admission,
            attempt: RefCell::new(None),
        });
        host.register(binding, store, source)
            .map_err(|error| Error::Runtime(error.to_string()))
    }
}

#[derive(Clone, Copy)]
enum Admission {
    Completed,
    RecordedRead,
}

/// The wire form of one text input: a one-element array holding a `text` block, as the runtime records it.
fn text_input_wire(text: &str) -> Result<String, JournalError> {
    let mut block = serde_json::Map::new();
    block.insert("type".to_owned(), serde_json::Value::String("text".to_owned()));
    block.insert("text".to_owned(), serde_json::Value::String(text.to_owned()));
    serde_json::to_string(&[serde_json::Value::Object(block)]).map_err(|_| JournalError::Invalid)
}

impl Admission {
    fn validate(
        self,
        system: &System,
        state: &JournalState,
        baseline: &DurableSessionState,
    ) -> Result<(), JournalError> {
        if matches!(self, Self::Completed) || state.open_turn().is_none() {
            return state.validate_completed_baseline(baseline);
        }
        let open = state.open_turn().ok_or(JournalError::Invalid)?;
        if open.is_yielded()
            || open.ambiguous_calls().next().is_some()
            || baseline.recovery_checkpoint.is_some()
            || baseline.history.context_start() != 0
            || state.context_history_start() != 0
            || state.history() != baseline.history.turns()
            || !state.authenticates_history(baseline.history.turns(), 0)
            || !state.external_operations().is_empty()
            || state.subscriptions() != &Default::default()
            || state.history().iter().any(|turn| {
                turn.user()
                    .is_some_and(|user| !user.images.is_empty() || user.work_id.is_some())
                    || turn.execution().is_some_and(|execution| {
                        execution.tool_steps.iter().any(|step| {
                            step.tool_results.iter().any(|result| {
                                result.memory.has_images()
                                    || result.memory.images_unavailable()
                                    || result.memory.image_handle().is_some()
                            })
                        })
                    })
            })
        {
            return Err(JournalError::Invalid);
        }
        let checkpoint = open.resume_checkpoint();
        if checkpoint.disposition != RecoveryCheckpointDisposition::Continuable
            || checkpoint.cause == ModelRecoveryCause::CompactionPrepared
            || matches!(
                checkpoint.tool_state,
                RecoveryToolState::Uncertain | RecoveryToolState::ProvenUnexecuted
            )
            || checkpoint.authority.model != system.model
            || !checkpoint.authority.provider.same_authority(ProviderId::Gateway)
            || checkpoint.requested_fast_mode
            || checkpoint.fast_mode
            || checkpoint.assistant_source.as_str() != Some("")
            || !checkpoint.user.images.is_empty()
            || checkpoint.user.work_id.is_some()
            || !checkpoint.execution.external_observations.is_empty()
        {
            return Err(JournalError::Invalid);
        }
        match checkpoint.authority.credential_source {
            None if checkpoint.authority.credential_identity.is_none() && system.provider.host_binding().is_none() => {}
            Some(CredentialSource::HostManaged)
                if system.provider.host_binding().is_some_and(|binding| {
                    checkpoint.authority.credential_identity == Some(CredentialAuthority::derive_host_provider(binding))
                }) => {}
            _ => return Err(JournalError::Invalid),
        }
        let mut calls = HashSet::new();
        for step in &checkpoint.execution.tool_steps {
            if step.provider_replay.is_some() || step.tool_results.len() != step.tool_calls.len() {
                return Err(JournalError::Invalid);
            }
            for call in &step.tool_calls {
                if !calls.insert(&call.id)
                    || !trogonai_harness_tools::builtin_tools::READ_ONLY_TOOL_NAMES.contains(&call.name.as_str())
                    || !matches!(&call.provenance, trogonai_harness_types::chat::Provenance::Local)
                    || !serde_json::from_str::<serde_json::Value>(&call.arguments_json)
                        .is_ok_and(|value| value.is_object())
                {
                    return Err(JournalError::Invalid);
                }
                let mut results = step.tool_results.iter().filter(|result| result.call == call.id);
                let result = results.next().ok_or(JournalError::Invalid)?;
                if results.next().is_some()
                    || result.tool_name != call.name
                    || result.status != PersistedToolStatus::Success
                    || result.provider_native
                    || result.memory.has_images()
                    || result.memory.images_unavailable()
                    || result.memory.image_handle().is_some()
                {
                    return Err(JournalError::Invalid);
                }
            }
        }
        if calls.is_empty()
            || checkpoint.execution.files.iter().any(|file| {
                !calls.contains(&file.call)
                    || file.new_path.is_some()
                    || file.status != PersistedToolStatus::Success
                    || !checkpoint
                        .execution
                        .tool_steps
                        .iter()
                        .flat_map(|step| &step.tool_calls)
                        .any(|call| call.id == file.call && call.name == file.tool_name)
                    || !matches!(
                        file.action,
                        FileEvidenceAction::Read | FileEvidenceAction::List | FileEvidenceAction::Search
                    )
            })
        {
            return Err(JournalError::Invalid);
        }
        let mut current_inputs = 0;
        for input in state.inputs() {
            if input.turn == checkpoint.turn_id && input.disposition == InputDisposition::Placed {
                current_inputs += 1;
                if input.input.kind != InputKind::FollowUp
                    || input.input.operation.is_some()
                    || input.input.text != text_input_wire(checkpoint.user.text.as_str())?
                {
                    return Err(JournalError::Invalid);
                }
            }
        }
        if current_inputs != 1 || !state.pending_text_only() {
            return Err(JournalError::Invalid);
        }
        let encoded = trogonai_harness_session::durable_state_codec::encode_recovery_checkpoint(&checkpoint)
            .map_err(|_| JournalError::Invalid)?;
        if trogonai_harness_session::durable_state_codec::decode_recovery_checkpoint(&encoded)
            .map_err(|_| JournalError::Invalid)?
            != checkpoint
        {
            return Err(JournalError::Invalid);
        }
        Ok(())
    }
}

struct Activation {
    system: System,
    binding: WorkerBinding,
    store: Arc<dyn HandoffStore>,
    claims: Rc<dyn QueuedClaimSource>,
    admission: Admission,
    attempt: RefCell<Option<ClaimRequest>>,
}

#[async_trait(?Send)]
impl WorkerActivationSource<OfflineTransport> for Activation {
    fn is_quiescent(&self) -> bool {
        self.attempt.borrow().is_none()
    }

    async fn recover_cancelled(&self) -> Result<(), WorkerError> {
        let Some(request) = self.attempt.borrow().clone() else {
            return Ok(());
        };
        let claim = self.store.claim(request.clone()).await?;
        if claim.journal_id() != &request.journal_id
            || claim.worker() != &request.worker
            || claim.predecessor() != request.predecessor
            || claim.deadline() != request.deadline
            || claim.recovery_limit() != request.recovery_limit
            || !claim.can_execute()
        {
            return Err(HandoffError::Invalid.into());
        }
        let canonical_owner = if self.store.settlement(&claim).await?.is_none() {
            let prepared = crate::composition::prepare(&self.system, Some(&self.binding.session))
                .await
                .map_err(|error| WorkerError::Admission(error.to_string()))?;
            prepared
                .store
                .retained_baseline()
                .await
                .map_err(|error| WorkerError::Admission(error.to_string()))?;
            Some(prepared)
        } else {
            None
        };
        if canonical_owner.is_some() && self.store.settlement(&claim).await?.is_none() {
            self.store.confirm_claim(&claim, ClaimAccess::Execution).await?;
            self.store.settle(&claim, Settlement::EngineStopped).await?;
        }
        if self.store.settlement(&claim).await?.is_none() {
            return Err(HandoffError::Storage(trogonai_harness_host::journal::JournalStoreError::Unavailable).into());
        }
        drop(canonical_owner);
        let mut attempt = self.attempt.borrow_mut();
        if attempt.as_ref() != Some(&request) {
            return Err(WorkerError::Busy);
        }
        attempt.take();
        Ok(())
    }

    async fn activate(&self, binding: &WorkerBinding) -> Result<WorkerSession<OfflineTransport>, WorkerError> {
        if binding != &self.binding {
            return Err(WorkerError::Admission(QueueError::BindingMismatch.to_string()));
        }
        let prepared = crate::composition::prepare(&self.system, Some(&binding.session))
            .await
            .map_err(|error| WorkerError::Admission(error.to_string()))?;
        let baseline = prepared
            .store
            .retained_baseline()
            .await
            .map_err(|error| WorkerError::Admission(error.to_string()))?;
        let observed = Journal::open(self.store.clone(), binding.journal.clone()).await?;
        self.admission
            .validate(&self.system, observed.state(), &baseline.state)?;
        drop(observed);

        let retained = self.attempt.borrow().clone();
        let request = match retained {
            Some(request) => request,
            None => {
                let clock = prepared.clock();
                let request = self.claims.next_request(binding, clock.as_ref()).await?;
                if request.journal_id != binding.journal {
                    return Err(WorkerError::Admission(QueueError::BindingMismatch.to_string()));
                }
                *self.attempt.borrow_mut() = Some(request.clone());
                request
            }
        };
        let claim = self.store.claim(request.clone()).await?;
        let authority = WorkerAuthority::new(self.store.clone(), claim.clone())?;
        let mut journal = Journal::open(Arc::new(authority.clone()), binding.journal.clone()).await?;
        let rechecked = prepared
            .store
            .retained_baseline()
            .await
            .map_err(|error| WorkerError::Admission(error.to_string()))?;
        if rechecked != baseline {
            return Err(WorkerError::Admission("canonical baseline changed".to_owned()));
        }
        authority.check()?;
        self.admission
            .validate(&self.system, journal.state(), &baseline.state)?;
        if journal.state().open_turn().is_none() {
            journal.initialize_completed_baseline(&baseline.state).await?;
        }
        authority.check()?;
        drop(journal);
        let runtime = prepared
            .open_for_claim(binding.session.clone(), self.store.clone(), claim)
            .await
            .map_err(WorkerError::Admission)?;
        if matches!(self.admission, Admission::RecordedRead) {
            let state = runtime.journal_state().await.ok_or(JournalError::Invalid)?;
            if state
                .open_turn()
                .is_some_and(|open| open.checkpoint().authority.credential_source.is_none())
            {
                runtime.admit_recorded_read_resume().await?;
            }
        }
        let worker = WorkerSession::claim(runtime, self.store.clone(), request).await?;
        self.attempt.borrow_mut().take();
        Ok(worker)
    }
}

impl System {
    /// Registers explicit recovery of a fully recorded read-only turn.
    pub async fn register_queued_read_resume(
        &self,
        host: &QueuedSessionHost,
        capability: JournalCapability,
        claims: Rc<dyn QueuedClaimSource>,
    ) -> Result<QueuedSessionClient, Error> {
        self.register_with_admission(host, capability, claims, Admission::RecordedRead)
            .await
    }
}

#[cfg(test)]
#[path = "queued_activation_wire_tests.rs"]
mod wire_tests;
