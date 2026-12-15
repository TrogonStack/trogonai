use super::*;
use crate::{AssistantStartAdmission, AssistantStartAuthority};

/// The issuing attempt and message UUID form the retry key. Session and
/// command type scope it across all subjects sharing the physical stream.
pub(crate) fn command_id(key: &SessionKey, attempt: &str, message: &str) -> Option<CommandId> {
    let id = message.parse::<CommandId>().ok()?;
    if id.as_uuid().is_nil() || id.to_string() != message {
        return None;
    }
    let scope = format!(
        "{}\0{}\0{attempt}",
        key.subject(),
        wire::StartAssistantMessage::FULL_NAME
    );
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
        let id = command_id(key, execution_attempt_id, &command.message_id).ok_or(SessionError::MalformedWire)?;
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
        let leases = [&ready.source, &plan, &writer];
        if !ready.history.has_start(&command, id, original_command)? {
            let originals = [(wire::AssistantMessageStarted::FULL_NAME, original_command.to_vec())];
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
        if !confirmed.has_start(&command, id, original_command)? {
            return Err(SessionError::AppendUnknown);
        }
        require_live(&leases, deadline)?;
        Ok(confirmed.position)
    }
}

impl History {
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
