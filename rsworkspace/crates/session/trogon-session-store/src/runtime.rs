mod attempts;
mod inspection;
mod messages;
mod spend;
pub use crate::history::messages::AssistantOutcome;
pub use inspection::{SessionInspection, SessionInspectionState};
pub use spend::SessionSpend;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use buffa::{Message, MessageName};
use sha2::{Digest, Sha256};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, CommandId, Event, Headers, ReadFrom, ReadStreamRequest, StreamAppend,
    StreamPosition, StreamRead, StreamWritePrecondition,
};
use trogon_identity_types::SubjectPrincipal;

use crate::{
    ChildAdmission, CreateAdmission, DispatchAdmission, ReadyPlanAdmission, ReadyPlanAuthority, SessionAdmission,
    SessionError, SessionFactCodec, SessionKey,
    history::{self, History},
    lease::{guarded, require_live},
    original::{OriginalFields, Wire, bytes_field},
    wire,
};

pub struct SessionRuntime<S, A, C> {
    store: Arc<S>,
    admission: Arc<A>,
    codec: Arc<C>,
}

#[derive(Debug)]
pub struct RecoveredChild {
    pub child_key: SessionKey,
    pub creation_position: StreamPosition,
    pub inserted: bool,
}

#[derive(Debug)]
pub struct RecordedDispatch {
    pub ordinal: u64,
    pub position: StreamPosition,
    pub inserted: bool,
}

/// An authorized snapshot of the plan and its current attempt's claim check.
/// The locator is opaque. Resolve it only through the deployment's evidence store.
pub struct ReadyAttemptEvidence<I> {
    position: StreamPosition,
    identity: I,
    start_digest: [u8; 32],
    host_artifact_digest: [u8; 32],
    remote_subject: Option<String>,
    attestation: wire::ClaimCheck,
    outcomes: history::messages::Outcomes,
    assistant_starts: Vec<wire::AssistantMessageStarted>,
    prompts: std::collections::BTreeMap<String, Option<[u8; 32]>>,
    unbound_turns: std::collections::BTreeSet<String>,
}

impl<I> ReadyAttemptEvidence<I> {
    pub fn position(&self) -> StreamPosition {
        self.position
    }

    pub fn identity(&self) -> &I {
        &self.identity
    }

    pub fn into_identity(self) -> I {
        self.identity
    }

    /// SHA-256 of the original authenticated ExecutionAttemptStarted plaintext.
    pub fn start_digest(&self) -> &[u8; 32] {
        &self.start_digest
    }

    /// SHA-256 claimed for the host artifact by this same attempt's start fact.
    pub fn host_artifact_digest(&self) -> &[u8; 32] {
        &self.host_artifact_digest
    }

    /// Remote launches must also match the subject recorded at start.
    pub fn remote_subject(&self) -> Option<&str> {
        self.remote_subject.as_deref()
    }

    /// Assistant starts after Ready, excluding turns that already had a
    /// generation in a previous attempt. These facts do not authorize dispatch.
    pub fn new_turn_starts(&self) -> &[wire::AssistantMessageStarted] {
        &self.assistant_starts
    }

    /// Only turns whose authenticated event IDs all bind to this exact attempt.
    /// An Any append may have been issued before an attempt replacement.
    pub fn attempt_bound_turn_starts(&self) -> impl Iterator<Item = &wire::AssistantMessageStarted> {
        self.assistant_starts
            .iter()
            .filter(|start| !self.unbound_turns.contains(&start.turn_id))
    }

    /// Only a turn with no settled or disputed generation can be dispatched.
    /// Filtering individual messages could make a tool loop appear unambiguous.
    pub fn pending_turn_starts(&self) -> impl Iterator<Item = &wire::AssistantMessageStarted> {
        self.attempt_bound_turn_starts()
            .filter(|start| !self.outcomes.blocked_turns.contains(&start.turn_id))
    }

    /// First joined outcome in stream order. No response content is exposed.
    pub fn assistant_outcome(&self, message_id: &str) -> Option<AssistantOutcome> {
        self.outcomes.first.get(message_id).map(|(outcome, _)| *outcome)
    }

    pub fn has_outcome_anomaly(&self, message_id: &str) -> bool {
        self.outcomes.anomalies.contains(message_id)
    }

    /// SHA-256 of the single recorded user text for this Ready attempt.
    /// Missing, ambiguous and stale inputs cannot establish a prompt.
    pub fn prompt_digest(&self, turn: &str) -> Option<[u8; 32]> {
        self.prompts.get(turn).copied().flatten()
    }

    pub fn locator(&self) -> &wire::StorageLocator {
        &self.attestation.storage_ref
    }

    /// Checks byte integrity only. The attestation still needs an independent
    /// signature, attempt, configuration and confirmation key check.
    pub fn matches_attestation(&self, original: &[u8]) -> bool {
        !original.is_empty()
            && self.attestation.digest.algorithm == "sha256"
            && self.attestation.digest.value.as_slice() == Sha256::digest(original).as_slice()
    }
}

struct AuthorizedHistory<L> {
    history: History,
    source: L,
    deadline: Instant,
}

impl<S, A, C> SessionRuntime<S, A, C> {
    pub fn new(store: Arc<S>, admission: Arc<A>, codec: Arc<C>) -> Self {
        Self {
            store,
            admission,
            codec,
        }
    }
}

impl<S, A, C> SessionRuntime<S, A, C>
where
    S: StreamRead<SessionKey>,
    A: SessionAdmission,
    C: SessionFactCodec,
{
    /// Returns the observed history position for the exact current Ready attempt.
    pub async fn verify_ready_attempt(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        execution_attempt_id: &str,
        plan_digest: &wire::Digest,
    ) -> Result<Option<StreamPosition>, SessionError> {
        Ok(self
            .read_ready_attempt(caller, key, execution_attempt_id, plan_digest)
            .await?
            .map(|ready| ready.history.position))
    }

    async fn read_ready_attempt(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        execution_attempt_id: &str,
        plan_digest: &wire::Digest,
    ) -> Result<Option<AuthorizedHistory<A::Lease>>, SessionError> {
        Ok(self
            .read_authorized_history(caller, key, &Wire::new()?)
            .await?
            .filter(|state| state.history.is_ready(execution_attempt_id, plan_digest)))
    }

    async fn read_authorized_history(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        wire: &Wire,
    ) -> Result<Option<AuthorizedHistory<A::Lease>>, SessionError> {
        let deadline = Instant::now() + Duration::from_secs(15);
        let source = guarded::<A::Lease, _>(&[], deadline, async {
            self.admission
                .authorize_source(caller, key)
                .await
                .map_err(|error| SessionError::Admission(Box::new(error)))
        })
        .await?;
        let history = history::load(
            self.store.as_ref(),
            self.codec.as_ref(),
            wire,
            key,
            &[&source],
            deadline,
        )
        .await?;
        require_live(&[&source], deadline)?;
        Ok(history.map(|history| AuthorizedHistory {
            history,
            source,
            deadline,
        }))
    }
}

impl<S, A, C> SessionRuntime<S, A, C>
where
    S: StreamRead<SessionKey>,
    A: ReadyPlanAuthority,
    C: SessionFactCodec,
{
    async fn admit_ready_plan(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        ready: &AuthorizedHistory<A::Lease>,
    ) -> Result<(A::PlanIdentity, A::Lease), SessionError> {
        guarded(&[&ready.source], ready.deadline, async {
            self.admission
                .authorize_ready_plan(ReadyPlanAdmission {
                    caller,
                    key,
                    session: &ready.history.started.value,
                    original_session: &ready.history.started.original,
                })
                .await
                .map_err(|error| SessionError::Admission(Box::new(error)))
        })
        .await
    }

    async fn confirm_history_head(
        &self,
        key: &SessionKey,
        ready: &AuthorizedHistory<A::Lease>,
        plan_lease: &A::Lease,
    ) -> Result<Option<StreamPosition>, SessionError> {
        let position = ready.history.position;
        let confirmed = guarded(&[&ready.source, plan_lease], ready.deadline, async {
            self.store
                .read_stream_bounded(
                    ReadStreamRequest {
                        stream_id: key,
                        from: ReadFrom::Position(position),
                    },
                    1,
                )
                .await
                .map_err(|error| SessionError::Persistence(Box::new(error)))
        })
        .await?;
        let [observed] = confirmed.events.as_slice() else {
            return Ok(None);
        };
        if observed.stream_id != key.to_string()
            || observed.stream_position != position
            || ready.history.originals.last().map(|(event, _, _)| event) != Some(&observed.event)
        {
            return Ok(None);
        }
        Ok(confirmed.current_position)
    }

    /// Returns the current plan identity without returning the retained plan or configuration bytes.
    pub async fn authorize_ready_attempt(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        execution_attempt_id: &str,
        plan_digest: &wire::Digest,
    ) -> Result<Option<(StreamPosition, A::PlanIdentity)>, SessionError> {
        Ok(self
            .authorize_ready_evidence(caller, key, execution_attempt_id, plan_digest)
            .await?
            .map(|ready| (ready.position, ready.identity)))
    }

    /// Binds the attempt start, host artifact and Ready claim to a single
    /// history head reconfirmed under both source and plan leases.
    pub async fn authorize_ready_evidence(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        execution_attempt_id: &str,
        plan_digest: &wire::Digest,
    ) -> Result<Option<ReadyAttemptEvidence<A::PlanIdentity>>, SessionError> {
        Ok(self
            .authorize_ready_evidence_leased(caller, key, execution_attempt_id, plan_digest)
            .await?
            .map(|(evidence, _, _)| evidence))
    }

    /// Returns the same snapshot as [`Self::authorize_ready_evidence`],
    /// followed by the source lease and then the plan lease. Both leases
    /// retain their original deadlines and withdrawal signals.
    /// A concurrent append returns [`SessionError::ConcurrentProgress`] without
    /// evidence. A supervisor must reauthorize the entire attempt on retry.
    pub async fn authorize_ready_evidence_leased(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        execution_attempt_id: &str,
        plan_digest: &wire::Digest,
    ) -> Result<Option<(ReadyAttemptEvidence<A::PlanIdentity>, A::Lease, A::Lease)>, SessionError> {
        let Some(ready) = self
            .read_ready_attempt(caller, key, execution_attempt_id, plan_digest)
            .await?
        else {
            return Ok(None);
        };
        let (identity, plan_lease) = self.admit_ready_plan(caller, key, &ready).await?;
        let attempt = ready.history.attempt_source().ok_or(SessionError::UnsupportedHistory)?;
        let start_digest = Sha256::digest(attempt.original_started).into();
        let remote_subject = attempt.started.authenticated_remote_subject.clone();
        let host_artifact_digest = attempt
            .started
            .host_artifact_ref
            .as_option()
            .and_then(|claim| claim.digest.as_option())
            .filter(|digest| digest.algorithm == "sha256")
            .and_then(|digest| digest.value.as_slice().try_into().ok())
            .ok_or(SessionError::UnsupportedHistory)?;
        let attestation = attempt
            .ready
            .and_then(|fact| fact.ready_attestation_ref.as_option())
            .ok_or(SessionError::UnsupportedHistory)?
            .clone();
        let position = ready.history.position;
        let head = self.confirm_history_head(key, &ready, &plan_lease).await?;
        // Never return stale evidence. Only an intact prefix allows a supervisor
        // to start over, since the new suffix could also retire this attempt.
        if head.is_some_and(|latest| latest > position) {
            return Err(SessionError::ConcurrentProgress);
        }
        if head != Some(position) {
            return Ok(None);
        }
        Ok(Some((
            ReadyAttemptEvidence {
                position,
                identity,
                start_digest,
                host_artifact_digest,
                remote_subject,
                attestation,
                outcomes: ready.history.outcomes,
                assistant_starts: ready.history.assistant_starts,
                unbound_turns: ready.history.unbound_turns,
                prompts: ready.history.prompts,
            },
            ready.source,
            plan_lease,
        )))
    }
}

impl<S, A, C> SessionRuntime<S, A, C>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
    A: SessionAdmission,
    C: SessionFactCodec,
{
    /// Persists creation under current admission without starting an execution attempt.
    /// A post-append error may leave durable facts; reconcile with the same command identity.
    pub async fn create_session(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        command_id: CommandId,
        original_command: &[u8],
    ) -> Result<StreamPosition, SessionError> {
        let deadline = Instant::now() + Duration::from_secs(15);
        let wire = Wire::new()?;
        let command: wire::CreateSession = wire.decode(original_command)?;
        let started: wire::SessionStarted = wire.decode(original_command)?;
        history::validate_started(key, &started)?;
        let admitted = guarded::<A::Lease, _>(&[], deadline, async {
            self.admission
                .authorize_create(CreateAdmission {
                    caller,
                    key,
                    command: &command,
                    original_command,
                })
                .await
                .map_err(|error| SessionError::Admission(Box::new(error)))
        })
        .await?;
        let source = guarded(&[&admitted], deadline, async {
            self.admission
                .authorize_source(caller, key)
                .await
                .map_err(|error| SessionError::Admission(Box::new(error)))
        })
        .await?;
        let leases = [&admitted, &source];
        let originals = [(wire::SessionStarted::FULL_NAME, original_command.to_vec())];
        if let Some(existing) =
            history::load(self.store.as_ref(), self.codec.as_ref(), &wire, key, &leases, deadline).await?
        {
            return prefix_matches(&existing, command_id, &originals);
        }
        let events = self.seal(key, command_id, &originals, &leases, deadline).await?;
        let result = guarded(&leases, deadline, async {
            Ok(self
                .store
                .append_stream(AppendStreamRequest {
                    stream_id: key,
                    stream_write_precondition: StreamWritePrecondition::NoStream,
                    events: events.clone(),
                })
                .await)
        })
        .await?;
        match result {
            Ok(result) => Ok(result.stream_position),
            Err(error) => {
                let unknown = self.store.classify_append_failure(&error) != AppendFailure::WriteConflict;
                let existing =
                    history::load(self.store.as_ref(), self.codec.as_ref(), &wire, key, &leases, deadline).await?;
                match existing {
                    Some(existing) => prefix_matches(&existing, command_id, &originals),
                    None if unknown => Err(SessionError::AppendUnknown),
                    None => Err(SessionError::SourceChanged),
                }
            }
        }
    }

    /// Records an admitted coordinator dispatch under the parent's current stream guard.
    /// This records intent and grants no Ready or child execution authority.
    pub async fn dispatch_delegation(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        command_id: CommandId,
        original_command: &[u8],
    ) -> Result<RecordedDispatch, SessionError> {
        let deadline = Instant::now() + Duration::from_secs(15);
        let wire = Wire::new()?;
        let command: wire::DispatchDelegation = wire.decode(original_command)?;
        let fields = OriginalFields::parse(original_command)?;
        let mut original = Vec::new();
        for (source, destination) in [(1, 1), (2, 2), (3, 3), (4, 5), (5, 6), (6, 7), (7, 8)] {
            fields.copy(source, destination, &mut original)?;
        }
        let dispatch: wire::DelegationDispatched = wire.decode(&original)?;
        let source = guarded::<A::Lease, _>(&[], deadline, async {
            self.admission
                .authorize_source(caller, key)
                .await
                .map_err(|error| SessionError::Admission(Box::new(error)))
        })
        .await?;
        let parent = history::load(
            self.store.as_ref(),
            self.codec.as_ref(),
            &wire,
            key,
            &[&source],
            deadline,
        )
        .await?
        .ok_or(SessionError::UnsupportedHistory)?;
        history::validate_dispatch(key, &parent.started.value, &dispatch)?;
        if parent.terminal {
            return Err(SessionError::SourceChanged);
        }
        let admitted = guarded(&[&source], deadline, async {
            self.admission
                .authorize_dispatch(DispatchAdmission {
                    caller,
                    key,
                    parent: &parent.started.value,
                    original_parent: &parent.started.original,
                    command: &command,
                    original_command,
                    attempt: parent.attempt_source(),
                })
                .await
                .map_err(|error| SessionError::Admission(Box::new(error)))
        })
        .await?;
        let leases = [&source, &admitted];
        if let Some(existing) = parent.dispatches.get(&command.operation_id) {
            if existing.original.as_slice() != original || existing.event.id != command_id.event_id(0) {
                return Err(SessionError::CreationConflict);
            }
            let current = history::load(self.store.as_ref(), self.codec.as_ref(), &wire, key, &leases, deadline)
                .await?
                .ok_or(SessionError::SourceChanged)?;
            if current.position != parent.position || current.terminal {
                return Err(SessionError::SourceChanged);
            }
            return Ok(RecordedDispatch {
                ordinal: existing.ordinal,
                position: parent.originals[existing.ordinal as usize - 1].2,
                inserted: false,
            });
        }
        if parent
            .dispatches
            .values()
            .any(|fact| fact.value.child_session_id == command.child_session_id)
        {
            return Err(SessionError::CreationConflict);
        }
        let originals = [(wire::DelegationDispatched::FULL_NAME, original.clone())];
        let events = self.seal(key, command_id, &originals, &leases, deadline).await?;
        let result = guarded(&leases, deadline, async {
            Ok(self
                .store
                .append_stream(AppendStreamRequest {
                    stream_id: key,
                    stream_write_precondition: StreamWritePrecondition::At(parent.position),
                    events: events.clone(),
                })
                .await)
        })
        .await?;
        match result {
            Ok(result) => Ok(RecordedDispatch {
                ordinal: parent.originals.len() as u64 + 1,
                position: result.stream_position,
                inserted: true,
            }),
            Err(error) => {
                let unknown = self.store.classify_append_failure(&error) != AppendFailure::WriteConflict;
                let current = history::load(self.store.as_ref(), self.codec.as_ref(), &wire, key, &leases, deadline)
                    .await?
                    .ok_or(SessionError::AppendUnknown)?;
                if let Some(existing) = current.dispatches.get(&command.operation_id) {
                    if existing.original.as_slice() != original || existing.event.id != command_id.event_id(0) {
                        return Err(SessionError::CreationConflict);
                    }
                    Ok(RecordedDispatch {
                        ordinal: existing.ordinal,
                        position: current.originals[existing.ordinal as usize - 1].2,
                        inserted: false,
                    })
                } else if unknown {
                    Err(SessionError::AppendUnknown)
                } else {
                    Err(SessionError::SourceChanged)
                }
            }
        }
    }

    /// Replays original parent intent into an atomic child creation, without launching it.
    /// Cross-stream movement or authority loss can be reported after the child became durable.
    pub async fn recover_child(
        &self,
        caller: &SubjectPrincipal,
        parent_key: &SessionKey,
        operation_id: &str,
    ) -> Result<RecoveredChild, SessionError> {
        let deadline = Instant::now() + Duration::from_secs(15);
        if !history::valid_id(operation_id) {
            return Err(SessionError::MalformedWire);
        }
        let wire = Wire::new()?;
        let source = guarded::<A::Lease, _>(&[], deadline, async {
            self.admission
                .authorize_source(caller, parent_key)
                .await
                .map_err(|error| SessionError::Admission(Box::new(error)))
        })
        .await?;
        let parent = history::load(
            self.store.as_ref(),
            self.codec.as_ref(),
            &wire,
            parent_key,
            &[&source],
            deadline,
        )
        .await?
        .ok_or(SessionError::UnsupportedHistory)?;
        if parent.terminal {
            return Err(SessionError::SourceChanged);
        }
        let dispatch = parent
            .dispatches
            .get(operation_id)
            .ok_or(SessionError::UnsupportedHistory)?;
        let child_key = SessionKey::new(parent_key.namespace().clone(), &dispatch.value.child_session_id)?;
        let (started, link, creation) = child_originals(&wire, dispatch)?;
        let admitted = guarded(&[&source], deadline, async {
            self.admission
                .authorize_child(ChildAdmission {
                    caller,
                    parent_key,
                    child_key: &child_key,
                    parent: &parent.started.value,
                    original_parent: &parent.started.original,
                    dispatch: &dispatch.value,
                    original_dispatch: &dispatch.original,
                    creation: &creation,
                    dispatch_event_id: dispatch.event.id,
                    dispatch_ordinal: dispatch.ordinal,
                    parent_position: parent.position,
                    attempt: parent.attempt_source(),
                })
                .await
                .map_err(|error| SessionError::Admission(Box::new(error)))
        })
        .await?;
        let child_source = guarded(&[&source, &admitted], deadline, async {
            self.admission
                .authorize_source(caller, &child_key)
                .await
                .map_err(|error| SessionError::Admission(Box::new(error)))
        })
        .await?;
        let leases = [&source, &admitted, &child_source];
        let command_id = CommandId::new(dispatch.event.id.as_uuid());
        let originals = [
            (wire::SessionStarted::FULL_NAME, started),
            (wire::ParentLinked::FULL_NAME, link),
        ];
        if let Some(existing) = history::load(
            self.store.as_ref(),
            self.codec.as_ref(),
            &wire,
            &child_key,
            &leases,
            deadline,
        )
        .await?
        {
            let creation_position = prefix_matches(&existing, command_id, &originals)?;
            self.check_parent(&wire, parent_key, &parent, &leases, deadline).await?;
            return Ok(RecoveredChild {
                child_key,
                creation_position,
                inserted: false,
            });
        }
        let events = self.seal(&child_key, command_id, &originals, &leases, deadline).await?;
        self.check_parent(&wire, parent_key, &parent, &leases, deadline).await?;
        let result = guarded(&leases, deadline, async {
            Ok(self
                .store
                .append_stream(AppendStreamRequest {
                    stream_id: &child_key,
                    stream_write_precondition: StreamWritePrecondition::NoStream,
                    events: events.clone(),
                })
                .await)
        })
        .await?;
        let (creation_position, inserted) = match result {
            Ok(result) => (result.stream_position, true),
            Err(error) => {
                let unknown = self.store.classify_append_failure(&error) != AppendFailure::WriteConflict;
                let current = history::load(
                    self.store.as_ref(),
                    self.codec.as_ref(),
                    &wire,
                    &child_key,
                    &leases,
                    deadline,
                )
                .await?;
                match current {
                    Some(current) => (prefix_matches(&current, command_id, &originals)?, false),
                    None if unknown => return Err(SessionError::AppendUnknown),
                    None => return Err(SessionError::SourceChanged),
                }
            }
        };
        // A changed parent can leave a durable child creation, which grants no execution authority.
        self.check_parent(&wire, parent_key, &parent, &leases, deadline).await?;
        Ok(RecoveredChild {
            child_key,
            creation_position,
            inserted,
        })
    }

    async fn check_parent(
        &self,
        wire: &Wire,
        key: &SessionKey,
        original: &History,
        leases: &[&A::Lease],
        deadline: Instant,
    ) -> Result<(), SessionError> {
        let current = history::load(self.store.as_ref(), self.codec.as_ref(), wire, key, leases, deadline)
            .await?
            .ok_or(SessionError::SourceChanged)?;
        if current.position != original.position
            || current.terminal
            || current.started.original != original.started.original
            || current.started.event != original.started.event
        {
            return Err(SessionError::SourceChanged);
        }
        Ok(())
    }

    async fn seal(
        &self,
        key: &SessionKey,
        command_id: CommandId,
        originals: &[(&str, impl AsRef<[u8]> + Sync)],
        leases: &[&A::Lease],
        deadline: Instant,
    ) -> Result<Vec<Event>, SessionError> {
        let mut events = Vec::new();
        for (index, (event_type, original)) in originals.iter().enumerate() {
            let original = original.as_ref();
            if original.len() > 131072 {
                return Err(SessionError::Limit);
            }
            let id = command_id.event_id(index);
            let content = guarded(leases, deadline, async {
                self.codec
                    .seal(key, id, event_type, original)
                    .await
                    .map_err(|error| SessionError::Authentication(Box::new(error)))
            })
            .await?;
            if content.len() > 262144 {
                return Err(SessionError::Limit);
            }
            events.push(Event {
                id,
                r#type: (*event_type).to_owned(),
                content,
                headers: Headers::empty(),
            });
        }
        Ok(events)
    }
}

fn prefix_matches(
    history: &History,
    command_id: CommandId,
    originals: &[(&str, Vec<u8>)],
) -> Result<StreamPosition, SessionError> {
    if history.originals.len() < originals.len() {
        return Err(SessionError::CreationConflict);
    }
    for (index, (kind, original)) in originals.iter().enumerate() {
        let (recorded, plaintext, _) = &history.originals[index];
        if recorded.id != command_id.event_id(index) || recorded.r#type != *kind || plaintext.as_slice() != original {
            return Err(SessionError::CreationConflict);
        }
    }
    history
        .originals
        .get(originals.len() - 1)
        .map(|fact| fact.2)
        .ok_or(SessionError::CreationConflict)
}

fn child_originals(
    wire: &Wire,
    dispatch: &history::OriginalFact<wire::DelegationDispatched>,
) -> Result<(Vec<u8>, Vec<u8>, wire::CreateChildSession), SessionError> {
    let fields = OriginalFields::parse(&dispatch.original)?;
    let creation_fields = OriginalFields::parse(fields.message(8)?)?;
    let mut started = Vec::new();
    fields.copy(3, 1, &mut started)?;
    creation_fields.copy(1, 2, &mut started)?;
    creation_fields.copy(2, 3, &mut started)?;
    creation_fields.copy_optional(3, 4, &mut started)?;
    let mut link = Vec::new();
    fields.copy(3, 1, &mut link)?;
    fields.copy(1, 2, &mut link)?;
    bytes_field(
        3,
        &wire::SessionOrdinal {
            value: dispatch.ordinal,
        }
        .encode_to_vec(),
        &mut link,
    );
    fields.copy(5, 4, &mut link)?;
    fields.copy(2, 5, &mut link)?;
    fields.copy(7, 6, &mut link)?;
    let started_value: wire::SessionStarted = wire.decode(&started)?;
    let link_value: wire::ParentLinked = wire.decode(&link)?;
    let creation = wire::CreateChildSession {
        session_id: started_value.session_id,
        execution_plan: started_value.execution_plan,
        checkout_ref: started_value.checkout_ref,
        parent_session_id: link_value.parent_session_id,
        parent_dispatched_at: link_value.parent_dispatched_at,
        cascade_policy: link_value.cascade_policy,
        operation_id: link_value.operation_id,
        candidate_ref: started_value.candidate_ref,
        delegate_binding: link_value.delegate_binding,
    };
    Ok((started, link, creation))
}

// Strict public ingress already bounds originals before the final sealing boundary.
#[cfg(test)]
mod tests;
