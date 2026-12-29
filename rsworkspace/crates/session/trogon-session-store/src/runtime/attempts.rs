use super::*;
use crate::{
    AttemptEndAdmission, AttemptEndAuthority, AttemptReadyAdmission, AttemptStartAdmission, ExecutionAttemptAuthority,
};

impl<S, A, C> SessionRuntime<S, A, C>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
    A: ExecutionAttemptAuthority<PlanIdentity: Sync>,
    C: SessionFactCodec,
{
    /// Claims the session for one runner under live source and plan authority.
    /// Returns the sealed Started plaintext digest; reconcile uncertainty with
    /// the same command identity and exact original bytes.
    pub async fn start_execution_attempt(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        original_command: &[u8],
    ) -> Result<(StreamPosition, [u8; 32]), SessionError> {
        let wire = Wire::new()?;
        let command: wire::StartExecutionAttempt = wire.decode(original_command)?;
        if command.restored_checkpoint.is_set()
            || command.session_id != key.session_id()
            || !history::valid_id(&command.execution_attempt_id)
        {
            return Err(SessionError::MalformedWire);
        }
        let original = started_original(original_command)?;
        let started: wire::ExecutionAttemptStarted = wire.decode(&original)?;
        let state = self
            .read_authorized_history(caller, key, &wire)
            .await?
            .filter(|state| !state.history.terminal)
            .ok_or(SessionError::SourceChanged)?;
        let (identity, plan) = self.admit_ready_plan(caller, key, &state).await?;
        let history = &state.history;
        let material = AttemptStartAdmission {
            caller,
            key,
            identity: &identity,
            command: &command,
            original_command,
        };
        let writer = guarded(&[&state.source, &plan], state.deadline, async {
            self.admission
                .authorize_attempt_start(material)
                .await
                .map_err(|error| SessionError::Admission(Box::new(error)))
        })
        .await?;
        if history.attempt.is_none() {
            history.validate_start(key, &started)?;
        }
        let position = self
            .record_attempt(
                key,
                &state,
                &wire,
                [&state.source, &plan, &writer],
                AttemptWrite {
                    command_type: wire::StartExecutionAttempt::FULL_NAME,
                    attempt: &command.execution_attempt_id,
                    original: &original,
                    recorded: |history| history.attempt.as_ref(),
                },
            )
            .await?;
        Ok((position, Sha256::digest(&original).into()))
    }

    /// Publishes Ready attestation for the current Started attempt under live
    /// source, plan and write authority. Reconcile uncertainty with the same
    /// command identity and exact original bytes.
    pub async fn mark_execution_attempt_ready(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        original_command: &[u8],
    ) -> Result<StreamPosition, SessionError> {
        let wire = Wire::new()?;
        let command: wire::MarkExecutionAttemptReady = wire.decode(original_command)?;
        // The command and fact share their wire layout. Preserve the exact bytes.
        let ready: wire::ExecutionAttemptReady = wire.decode(original_command)?;
        if command.session_id != key.session_id() || !history::valid_id(&command.execution_attempt_id) {
            return Err(SessionError::MalformedWire);
        }
        let state = self
            .read_authorized_history(caller, key, &wire)
            .await?
            .filter(|state| !state.history.terminal)
            .ok_or(SessionError::SourceChanged)?;
        let (identity, plan) = self.admit_ready_plan(caller, key, &state).await?;
        let history = &state.history;
        let attempt = history
            .attempt_source()
            .filter(|attempt| attempt.started.execution_attempt_id == command.execution_attempt_id)
            .ok_or(SessionError::SourceChanged)?;
        let material = AttemptReadyAdmission {
            caller,
            key,
            identity: &identity,
            command: &command,
            original_command,
            attempt,
        };
        let writer = guarded(&[&state.source, &plan], state.deadline, async {
            self.admission
                .authorize_attempt_ready(material)
                .await
                .map_err(|error| SessionError::Admission(Box::new(error)))
        })
        .await?;
        if history.ready.is_none() {
            history.validate_ready(key, &ready)?;
        }
        self.record_attempt(
            key,
            &state,
            &wire,
            [&state.source, &plan, &writer],
            AttemptWrite {
                command_type: wire::MarkExecutionAttemptReady::FULL_NAME,
                attempt: &command.execution_attempt_id,
                original: original_command,
                recorded: |history| history.ready.as_ref(),
            },
        )
        .await
    }
}

impl<S, A, C> SessionRuntime<S, A, C>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
    A: AttemptEndAuthority<PlanIdentity: Sync>,
    C: SessionFactCodec,
{
    /// Release this attempt only. A replacement must claim a new attempt ID
    /// and name its immediate predecessor under separate launch authority.
    pub async fn end_execution_attempt(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        original_command: &[u8],
    ) -> Result<StreamPosition, SessionError> {
        let wire = Wire::new()?;
        let command: wire::EndExecutionAttempt = wire.decode(original_command)?;
        let ended: wire::ExecutionAttemptEnded = wire.decode(original_command)?;
        if command.session_id != key.session_id() || !history::valid_id(&command.execution_attempt_id) {
            return Err(SessionError::MalformedWire);
        }
        let state = self
            .read_authorized_history(caller, key, &wire)
            .await?
            .filter(|state| !state.history.terminal)
            .ok_or(SessionError::SourceChanged)?;
        let attempt = state
            .history
            .end_source()
            .filter(|attempt| attempt.started.execution_attempt_id == command.execution_attempt_id)
            .ok_or(SessionError::SourceChanged)?;
        history::attempts::validate_end(key, attempt.started, &ended)?;
        let (identity, plan) = self.admit_ready_plan(caller, key, &state).await?;
        let material = AttemptEndAdmission {
            caller,
            key,
            identity: &identity,
            command: &command,
            original_command,
            attempt,
        };
        let writer = guarded(&[&state.source, &plan], state.deadline, async {
            self.admission
                .authorize_attempt_end(material)
                .await
                .map_err(|error| SessionError::Admission(Box::new(error)))
        })
        .await?;
        self.record_attempt(
            key,
            &state,
            &wire,
            [&state.source, &plan, &writer],
            AttemptWrite {
                command_type: wire::EndExecutionAttempt::FULL_NAME,
                attempt: &command.execution_attempt_id,
                original: original_command,
                recorded: |history| history.retired.as_ref().map(|retired| &retired.end),
            },
        )
        .await
    }
}

impl<S, A, C> SessionRuntime<S, A, C>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
    A: ReadyPlanAuthority,
    C: SessionFactCodec,
{
    async fn record_attempt<T: MessageName>(
        &self,
        key: &SessionKey,
        state: &AuthorizedHistory<A::Lease>,
        wire: &Wire,
        leases: [&A::Lease; 3],
        write: AttemptWrite<'_, T>,
    ) -> Result<StreamPosition, SessionError> {
        let history = &state.history;
        let deadline = state.deadline;
        let scope = format!("{}\0{}\0{}", key.subject(), write.command_type, write.attempt);
        let id = CommandId::derive(&history.started.event.id.as_uuid(), scope.as_bytes());
        let mut missing = SessionError::SourceChanged;
        if (write.recorded)(history).is_none() {
            let events = self
                .seal(key, id, &[(T::FULL_NAME, write.original)], &leases, deadline)
                .await?;
            history.check_capacity(&events)?;
            let result = guarded(&leases, deadline, async {
                Ok(self
                    .store
                    .append_stream(AppendStreamRequest {
                        stream_id: key,
                        stream_write_precondition: StreamWritePrecondition::At(history.position),
                        events,
                    })
                    .await)
            })
            .await?;
            if !matches!(result, Err(ref error) if self.store.classify_append_failure(error) == AppendFailure::WriteConflict)
            {
                missing = SessionError::AppendUnknown;
            }
        }
        // A duplicate acknowledgement can refer to a competing payload.
        // Recheck even an exact retry in case the attempt retired during admission.
        let current = history::load(self.store.as_ref(), self.codec.as_ref(), wire, key, &leases, deadline)
            .await?
            .ok_or(SessionError::AppendUnknown)?;
        if current.terminal || current.started.event != history.started.event {
            return Err(SessionError::SourceChanged);
        }
        let fact = (write.recorded)(&current).ok_or(missing)?;
        if fact.original.as_slice() != write.original || fact.event.id != id.event_id(0) {
            return Err(SessionError::CreationConflict);
        }
        require_live(&leases, deadline)?;
        Ok(current.position)
    }
}

struct AttemptWrite<'a, T> {
    command_type: &'static str,
    attempt: &'a str,
    original: &'a [u8],
    recorded: fn(&History) -> Option<&history::OriginalFact<T>>,
}

fn started_original(original_command: &[u8]) -> Result<Vec<u8>, SessionError> {
    let fields = OriginalFields::parse(original_command)?;
    let mut original = Vec::new();
    // Restores are refused before mapping, so field 6 is never copied.
    for number in 1..=5 {
        fields.copy_optional(number, number, &mut original)?;
    }
    // Command fields 9..12 map onto Started fields 10..13 by exact nested bytes.
    for (source, destination) in [(9, 10), (10, 11), (11, 12), (12, 13)] {
        fields.copy_optional(source, destination, &mut original)?;
    }
    Ok(original)
}
