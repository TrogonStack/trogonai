use super::*;
use crate::history::messages::OutcomeFact;
use crate::{AssistantOutcomeAdmission, AssistantOutcomeAuthority, AssistantOutcomeCommand};

impl<S, A, C> SessionRuntime<S, A, C>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
    A: AssistantOutcomeAuthority<PlanIdentity: Sync>,
    C: SessionFactCodec,
{
    /// Persist an observed terminal result for one admitted generation. A
    /// caller uncertain about delivery must reconcile the original command.
    pub async fn record_assistant_outcome(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        execution_attempt_id: &str,
        plan_digest: &wire::Digest,
        command: AssistantOutcomeCommand<'_>,
    ) -> Result<StreamPosition, SessionError> {
        let wire = Wire::new()?;
        let (event_type, original_command) = match command {
            AssistantOutcomeCommand::Complete(bytes) => {
                let _: wire::CompleteAssistantMessage = wire.decode(bytes)?;
                (wire::AssistantMessageCompleted::FULL_NAME, bytes)
            }
            AssistantOutcomeCommand::Fail(bytes) => {
                let _: wire::FailAssistantMessage = wire.decode(bytes)?;
                (wire::AssistantMessageFailed::FULL_NAME, bytes)
            }
        };
        let fact = OutcomeFact::decode(&wire, key, event_type, original_command)?;
        if !history::valid_id(execution_attempt_id) {
            return Err(SessionError::MalformedWire);
        }
        let id = fact.id(key, execution_attempt_id).ok_or(SessionError::MalformedWire)?;
        let ready = self
            .read_ready_attempt(caller, key, execution_attempt_id, plan_digest)
            .await?
            .ok_or(SessionError::SourceChanged)?;
        let (identity, plan) = self.admit_ready_plan(caller, key, &ready).await?;
        let material = AssistantOutcomeAdmission {
            caller,
            key,
            identity: &identity,
            command,
            start: fact.start(&ready.history)?,
            attempt: ready.history.attempt_source().ok_or(SessionError::SourceChanged)?,
        };
        let writer = guarded(&[&ready.source, &plan], ready.deadline, async {
            self.admission
                .authorize_assistant_outcome(material)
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
                event_type,
            },
            &ready,
            &plan,
            &writer,
            |history| fact.recorded(history, id, original_command),
        )
        .await
    }
}
