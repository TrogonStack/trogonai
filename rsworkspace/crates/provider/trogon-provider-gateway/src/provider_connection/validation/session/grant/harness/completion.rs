use buffa::Message as _;
use trogon_decider_runtime::{StreamAppend, StreamPosition};
use trogon_session_store::{AssistantOutcomeAuthority, AssistantOutcomeCommand, SessionError};
use trogon_std::time::EpochClock;
use trogonai_harness_types::{FinishReason, ProviderCompletion};

use super::*;

/// A stream may be dropped while the Session write is in flight. Retain
/// the exact command on the backend until authenticated readback succeeds.
pub(super) type Pending = Arc<Mutex<Option<Arc<[u8]>>>>;

pub(super) struct Completion<S, A, C> {
    runtime: Arc<SessionRuntime<S, A, C>>,
    writer: SubjectPrincipal,
    key: SessionKey,
    attempt: String,
    digest: wire::Digest,
    turn: String,
    id: Uuid,
    model: ModelId,
    pending: Pending,
}

impl<S, A, C> Completion<S, A, C>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
    A: AssistantOutcomeAuthority<PlanIdentity = ManagedReadyPlanIdentity>,
    C: SessionFactCodec,
{
    pub(super) fn for_backend<E, L: ReadyLaunchAuthority, P>(
        backend: &PrimaryBackend<PrimaryGrant<S, A, C, E, L, P>>,
    ) -> Self {
        let grant = &backend.grant;
        Self {
            runtime: grant.sessions.clone(),
            writer: backend.operation.outcome_writer.clone(),
            key: grant.route.launch.key.clone(),
            attempt: grant.route.launch.attempt.clone(),
            digest: wire::Digest {
                algorithm: "sha256".into(),
                value: grant.route.identity.plan_digest().to_vec(),
            },
            turn: backend.operation.turn_id.clone(),
            id: backend.invocation_id,
            model: backend.model.clone(),
            pending: backend.pending.clone(),
        }
    }

    pub(super) async fn persist(&self, done: &ProviderCompletion) -> Result<(), SessionError> {
        let text = done
            .content
            .as_deref()
            .filter(|text| !text.is_empty())
            .ok_or(SessionError::MalformedWire)?;
        if done.finish_reason != Some(FinishReason::Stop) || !done.tool_calls.is_empty() || done.delivery_ambiguous {
            return Err(SessionError::MalformedWire);
        }
        let mut message = wire::CanonicalMessage {
            message_id: self.id.to_string(),
            role: wire::MessageRole::Assistant.into(),
            model: Some(self.model.as_str().to_owned()),
            content: vec![wire::ContentBlock {
                kind: Some(wire::content_block::Kind::Text(text.to_owned())),
                ..Default::default()
            }],
            ..Default::default()
        };
        let now = SystemClock
            .system_time()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| SessionError::MalformedWire)?;
        let created = message.created_at.get_or_insert_default();
        created.seconds = i64::try_from(now.as_secs()).map_err(|_| SessionError::MalformedWire)?;
        created.nanos = now.subsec_nanos() as i32;
        if done.usage.input_tokens.is_some() || done.usage.output_tokens.is_some() {
            let usage = message.usage.get_or_insert_default();
            usage.input_tokens = done.usage.input_tokens;
            usage.output_tokens = done.usage.output_tokens;
        }
        let command = wire::CompleteAssistantMessage {
            session_id: self.key.session_id().into(),
            turn_id: self.turn.clone(),
            message: message.into(),
            finish_reason: wire::FinishReason::EndTurn.into(),
            ..Default::default()
        };
        let encoded = command.encode_to_vec();
        if encoded.len() > trogon_session_store::MAX_SESSION_FACT_PLAINTEXT_BYTES {
            return Err(SessionError::Limit);
        }
        let bytes: Arc<[u8]> = encoded.into();
        *self.pending.lock().map_err(|_| SessionError::AppendUnknown)? = Some(bytes.clone());
        self.write(bytes).await.map(|_| ())
    }

    async fn write(&self, bytes: Arc<[u8]>) -> Result<StreamPosition, SessionError> {
        let head = self
            .runtime
            .record_assistant_outcome(
                &self.writer,
                &self.key,
                &self.attempt,
                &self.digest,
                AssistantOutcomeCommand::Complete(&bytes),
            )
            .await?;
        self.pending.lock().map_err(|_| SessionError::AppendUnknown)?.take();
        Ok(head)
    }
}

impl<S, A, C, E, L: ReadyLaunchAuthority, P> PrimaryBackend<PrimaryGrant<S, A, C, E, L, P>>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
    A: AssistantOutcomeAuthority<PlanIdentity = ManagedReadyPlanIdentity>,
    C: SessionFactCodec,
{
    /// Retry only an unconfirmed Session completion on this backend. This
    /// cannot issue a provider call. None means no retained write to retry.
    pub async fn reconcile_completion(&self) -> Result<Option<StreamPosition>, SessionError> {
        let pending = self.pending.lock().map_err(|_| SessionError::AppendUnknown)?.clone();
        match pending {
            Some(bytes) => Completion::for_backend(self).write(bytes).await.map(Some),
            None => Ok(None),
        }
    }
}
