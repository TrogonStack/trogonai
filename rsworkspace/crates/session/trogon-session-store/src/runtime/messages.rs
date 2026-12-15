mod outcome;

pub use outcome::AssistantOutcome;
pub(crate) use outcome::{OutcomeFact, Outcomes};

use super::*;
use crate::{AssistantStartAdmission, AssistantStartAuthority, UserMessageAdmission, UserMessageAuthority};

/// The issuing attempt and message UUID form the retry key. Session and
/// command type scope it across all subjects sharing the physical stream.
pub(crate) fn command_id<T: MessageName>(key: &SessionKey, attempt: &str, message: &str) -> Option<CommandId> {
    let id = message.parse::<CommandId>().ok()?;
    if id.as_uuid().is_nil() || id.to_string() != message {
        return None;
    }
    let scope = format!("{}\0{}\0{attempt}", key.subject(), T::FULL_NAME);
    Some(CommandId::derive(&id.as_uuid(), scope.as_bytes()))
}

impl<S, A, C> SessionRuntime<S, A, C>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
    A: AssistantStartAuthority<PlanIdentity: Sync>,
    C: SessionFactCodec,
{
    /// Record one generation per fresh turn. A receipt is an observed stream
    /// head, never a grant to call a provider. Reconcile uncertainty with the
    /// exact same command and attempt, including after lost acknowledgements.
    pub async fn start_assistant_message(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        execution_attempt_id: &str,
        plan_digest: &wire::Digest,
        original_command: &[u8],
    ) -> Result<StreamPosition, SessionError> {
        let wire = Wire::new()?;
        let command: wire::StartAssistantMessage = wire.decode(original_command)?;
        // The command and fact share their wire layout. Preserve the exact bytes.
        let _: wire::AssistantMessageStarted = wire.decode(original_command)?;
        if !history::valid_id(execution_attempt_id)
            || command.session_id != key.session_id()
            || !history::valid_id(&command.turn_id)
            || command.model.is_empty()
        {
            return Err(SessionError::MalformedWire);
        }
        let id = command_id::<wire::StartAssistantMessage>(key, execution_attempt_id, &command.message_id)
            .ok_or(SessionError::MalformedWire)?;
        let ready = self
            .read_ready_attempt(caller, key, execution_attempt_id, plan_digest)
            .await?
            .ok_or(SessionError::SourceChanged)?;
        let deadline = ready.deadline;
        let (identity, plan) = self.admit_ready_plan(caller, key, &ready).await?;
        let material = AssistantStartAdmission {
            caller,
            key,
            identity: &identity,
            command: &command,
            original_command,
            attempt: ready.history.attempt_source().ok_or(SessionError::SourceChanged)?,
        };
        let writer = guarded(&[&ready.source, &plan], deadline, async {
            self.admission
                .authorize_assistant_start(material)
                .await
                .map_err(|error| SessionError::Admission(Box::new(error)))
        })
        .await?;
        self.record_message(
            MessageWrite {
                key,
                execution_attempt_id,
                plan_digest,
                wire,
                id,
                original_command,
                event_type: wire::AssistantMessageStarted::FULL_NAME,
            },
            &ready,
            &plan,
            &writer,
            |history| history.has_start(&command, id, original_command),
        )
        .await
    }
}

/// The managed profile accepts a single text block with no additional
/// provider data. Replay and the write boundary use the same projection.
pub(crate) fn user_text(message: &wire::CanonicalMessage) -> Option<&str> {
    if message.role.as_known() != Some(wire::MessageRole::User) || message.model.is_some() || message.usage.is_set() {
        return None;
    }
    single_text(message)
}

fn single_text(message: &wire::CanonicalMessage) -> Option<&str> {
    let [block] = message.content.as_slice() else {
        return None;
    };
    let wire::content_block::Kind::Text(text) = block.kind.as_ref()? else {
        return None;
    };
    let timestamp = message.created_at.as_option()?;
    ((-62_135_596_800..=253_402_300_799).contains(&timestamp.seconds)
        && (0..1_000_000_000).contains(&timestamp.nanos)
        && block.citations.is_empty()
        && !text.is_empty())
    .then_some(text)
}

impl<S, A, C> SessionRuntime<S, A, C>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
    A: UserMessageAuthority<PlanIdentity: Sync>,
    C: SessionFactCodec,
{
    /// Record the exact prompt bytes under independent user-message policy.
    /// This does not authorize starting a generation or dispatching a request.
    pub async fn record_user_message(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        execution_attempt_id: &str,
        plan_digest: &wire::Digest,
        original_command: &[u8],
    ) -> Result<StreamPosition, SessionError> {
        let wire = Wire::new()?;
        let command: wire::RecordUserMessage = wire.decode(original_command)?;
        if !history::valid_id(execution_attempt_id)
            || command.session_id != key.session_id()
            || !history::valid_id(&command.turn_id)
            || command.message.as_option().and_then(user_text).is_none()
        {
            return Err(SessionError::MalformedWire);
        }
        let id = command_id::<wire::RecordUserMessage>(key, execution_attempt_id, &command.message.message_id)
            .ok_or(SessionError::MalformedWire)?;
        let ready = self
            .read_ready_attempt(caller, key, execution_attempt_id, plan_digest)
            .await?
            .ok_or(SessionError::SourceChanged)?;
        let (identity, plan) = self.admit_ready_plan(caller, key, &ready).await?;
        let material = UserMessageAdmission {
            caller,
            key,
            identity: &identity,
            command: &command,
            original_command,
            attempt: ready.history.attempt_source().ok_or(SessionError::SourceChanged)?,
        };
        let writer = guarded(&[&ready.source, &plan], ready.deadline, async {
            self.admission
                .authorize_user_message(material)
                .await
                .map_err(|error| SessionError::Admission(Box::new(error)))
        })
        .await?;
        self.record_message(
            MessageWrite {
                key,
                execution_attempt_id,
                plan_digest,
                wire,
                id,
                original_command,
                event_type: wire::UserMessageRecorded::FULL_NAME,
            },
            &ready,
            &plan,
            &writer,
            |history| history.has_prompt(&command, id, original_command),
        )
        .await
    }
}

struct MessageWrite<'a> {
    key: &'a SessionKey,
    execution_attempt_id: &'a str,
    plan_digest: &'a wire::Digest,
    wire: Wire,
    id: CommandId,
    original_command: &'a [u8],
    event_type: &'static str,
}

impl<S, A, C> SessionRuntime<S, A, C>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
    A: ReadyPlanAuthority,
    C: SessionFactCodec,
{
    async fn record_message(
        &self,
        write: MessageWrite<'_>,
        ready: &ReadyAttemptHistory<A::Lease>,
        plan: &A::Lease,
        writer: &A::Lease,
        recorded: impl Fn(&History) -> Result<bool, SessionError> + Send,
    ) -> Result<StreamPosition, SessionError> {
        let MessageWrite {
            key,
            execution_attempt_id,
            plan_digest,
            wire,
            id,
            original_command,
            event_type,
        } = write;
        let deadline = ready.deadline;
        let leases = [&ready.source, plan, writer];
        if !recorded(&ready.history)? {
            let originals = [(event_type, original_command)];
            let events = self.seal(key, id, &originals, &leases, deadline).await?;
            ready.history.check_capacity(&events)?;
            // Neither a duplicate acknowledgement nor a lost one proves which
            // payload won. Read back under the original three leases in all cases.
            guarded(&leases, deadline, async {
                let _ = self
                    .store
                    .append_stream(AppendStreamRequest {
                        stream_id: key,
                        stream_write_precondition: StreamWritePrecondition::Any,
                        events,
                    })
                    .await;
                Ok(())
            })
            .await?;
        }
        let confirmed = history::load(self.store.as_ref(), self.codec.as_ref(), &wire, key, &leases, deadline)
            .await?
            .ok_or(SessionError::AppendUnknown)?;
        if !confirmed.is_ready(execution_attempt_id, plan_digest) {
            return Err(SessionError::SourceChanged);
        }
        if !recorded(&confirmed)? {
            return Err(SessionError::AppendUnknown);
        }
        require_live(&leases, deadline)?;
        Ok(confirmed.position)
    }
}

impl History {
    fn has_prompt(
        &self,
        command: &wire::RecordUserMessage,
        id: CommandId,
        original: &[u8],
    ) -> Result<bool, SessionError> {
        let prompt = self.prompts.get(&command.turn_id);
        let Some(index) = self.message_ids.get(&command.message.message_id) else {
            if prompt.is_some() || self.turn_ids.contains(&command.turn_id) {
                return Err(SessionError::UserMessageConflict);
            }
            return Ok(false);
        };
        let (event, recorded, _) = &self.originals[*index];
        if event.id != id.event_id(0) || recorded.as_slice() != original || !matches!(prompt, Some(Some(_))) {
            return Err(SessionError::UserMessageConflict);
        }
        Ok(true)
    }

    fn has_start(
        &self,
        command: &wire::StartAssistantMessage,
        id: CommandId,
        original: &[u8],
    ) -> Result<bool, SessionError> {
        let Some(index) = self.message_ids.get(&command.message_id) else {
            if self.turn_ids.contains(&command.turn_id) {
                return Err(SessionError::AssistantMessageConflict);
            }
            return Ok(false);
        };
        let (event, recorded, _) = &self.originals[*index];
        if event.id != id.event_id(0)
            || recorded.as_slice() != original
            || self.unbound_turns.contains(&command.turn_id)
            || self
                .assistant_starts
                .iter()
                .filter(|start| start.turn_id == command.turn_id)
                .count()
                != 1
        {
            return Err(SessionError::AssistantMessageConflict);
        }
        Ok(true)
    }
}
