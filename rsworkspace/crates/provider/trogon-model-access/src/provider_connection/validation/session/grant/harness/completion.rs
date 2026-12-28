use buffa::Message as _;
use trogon_decider_runtime::{StreamAppend, StreamPosition};
use trogon_session_store::{AssistantOutcomeAuthority, AssistantOutcomeCommand, SessionError};
use trogon_std::time::EpochClock;
use trogonai_harness_types::{FinishReason, ProviderCompletion};

use zeroize::Zeroizing;

use std::pin::Pin;

#[cfg(test)]
use tokio::sync::Notify;

use super::*;

fn revalidation_error(error: GrantError) -> SessionError {
    if error.is_outage() {
        SessionError::AppendUnknown
    } else {
        SessionError::SourceChanged
    }
}

/// A stream may be dropped while the Session write is in flight. Retain
/// the exact command on the backend until authenticated readback succeeds.
type CommandBytes = Arc<Zeroizing<Vec<u8>>>;
pub(super) type Pending = Arc<Mutex<Option<CommandBytes>>>;

#[cfg(test)]
pub(crate) struct CompletionGate {
    pub(crate) staged: Notify,
    pub(crate) continue_after_stage: Notify,
}

#[cfg(test)]
impl CompletionGate {
    pub(crate) fn new() -> Self {
        Self {
            staged: Notify::new(),
            continue_after_stage: Notify::new(),
        }
    }
}

pub(super) struct Completion<S, A, C> {
    runtime: Arc<SessionRuntime<S, A, C>>,
    writer: SubjectPrincipal,
    scope: Scope,
    journal: Arc<PrimaryCompletionJournal>,
    attempt: String,
    digest: wire::Digest,
    turn: String,
    model: ModelId,
    pending: Pending,
    #[cfg(test)]
    gate: Option<Arc<CompletionGate>>,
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
            scope: grant.completion_scope(
                backend.invocation_id,
                &backend.prompt_digest,
                &backend.operation.outcome_writer,
                &backend.operation.turn_id,
            ),
            journal: backend.operation.completions.clone(),
            attempt: grant.route.launch.attempt.clone(),
            digest: wire::Digest {
                algorithm: "sha256".into(),
                value: grant.route.identity.plan_digest().to_vec(),
            },
            turn: backend.operation.turn_id.clone(),
            model: backend.model.clone(),
            pending: backend.pending.clone(),
            #[cfg(test)]
            gate: backend.completion_gate.clone(),
        }
    }

    pub(super) async fn persist(&self, done: &ProviderCompletion) -> Result<(), SessionError> {
        self.write(self.prepare(done)?).await.map(|_| ())
    }

    /// Seal the command without offering it to the Session.
    pub(super) async fn retain(&self, done: &ProviderCompletion) -> Result<(), SessionError> {
        self.journal.stage(&self.scope, &self.prepare(done)?).await
    }

    fn prepare(&self, done: &ProviderCompletion) -> Result<CommandBytes, SessionError> {
        let text = done
            .content
            .as_deref()
            .filter(|text| !text.is_empty())
            .ok_or(SessionError::MalformedWire)?;
        if done.finish_reason != Some(FinishReason::Stop) || !done.tool_calls.is_empty() || done.delivery_ambiguous {
            return Err(SessionError::MalformedWire);
        }
        let mut message = wire::CanonicalMessage {
            message_id: self.scope.invocation.to_string(),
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
            session_id: self.scope.key.session_id().into(),
            turn_id: self.turn.clone(),
            message: message.into(),
            finish_reason: wire::FinishReason::EndTurn.into(),
            ..Default::default()
        };
        let encoded = command.encode_to_vec();
        if encoded.len() > trogon_session_store::MAX_SESSION_FACT_PLAINTEXT_BYTES {
            return Err(SessionError::Limit);
        }
        let bytes = Arc::new(Zeroizing::new(encoded));
        *self.pending.lock().map_err(|_| SessionError::AppendUnknown)? = Some(bytes.clone());
        Ok(bytes)
    }

    async fn write(&self, bytes: CommandBytes) -> Result<StreamPosition, SessionError> {
        self.journal.stage(&self.scope, &bytes).await?;
        self.confirm(&bytes).await
    }

    async fn confirm(&self, bytes: &[u8]) -> Result<StreamPosition, SessionError> {
        let head = self
            .runtime
            .record_assistant_outcome(
                &self.writer,
                &self.scope.key,
                &self.attempt,
                &self.digest,
                AssistantOutcomeCommand::Complete(bytes),
            )
            .await?;
        self.pending.lock().map_err(|_| SessionError::AppendUnknown)?.take();
        Ok(head)
    }

    #[cfg(test)]
    async fn wait_after_stage(&self) {
        if let Some(gate) = &self.gate {
            gate.staged.notify_one();
            gate.continue_after_stage.notified().await;
        }
    }
}

impl<S, A, C, E, L, P> PrimaryBackend<PrimaryGrant<S, A, C, E, L, P>>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
    A: AssistantOutcomeAuthority<PlanIdentity = ManagedReadyPlanIdentity>,
    C: SessionFactCodec,
    E: ReadyEvidenceReader,
    L: ReadyLaunchAuthority,
    P: SessionAdmissionLease,
{
    /// Retry only an unconfirmed Session completion on this backend. This
    /// cannot issue a provider call. None means no retained write to retry.
    /// Access is rechecked because it may have ended since the reply arrived.
    pub fn reconcile_completion(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Option<StreamPosition>, SessionError>> + '_>> {
        Box::pin(async move {
            let pending = self.pending.lock().map_err(|_| SessionError::AppendUnknown)?.clone();
            match pending {
                Some(bytes) => self
                    .grant
                    .lifetime
                    .while_live(Box::pin(async {
                        // The first append may have settled this turn, so check
                        // access without requiring the turn to be pending.
                        self.grant.revalidate().await.map_err(revalidation_error)?;
                        let completion = Completion::for_backend(self);
                        completion.journal.stage(&completion.scope, &bytes).await?;
                        // Staging is durable but does not make the reply visible. Recheck
                        // the live binding after the journal write and before confirmation.
                        #[cfg(test)]
                        completion.wait_after_stage().await;
                        self.grant.revalidate().await.map_err(revalidation_error)?;
                        completion.confirm(&bytes).await
                    }))
                    .await
                    .map_err(|_| SessionError::AuthorityWithdrawn)?
                    .map(Some),
                None => Ok(None),
            }
        })
    }

    /// Reconcile a journaled response on a fresh backend for the same pending
    /// generation. Missing evidence never grants permission to resend.
    pub fn recover_completion(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Option<StreamPosition>, SessionError>> + '_>> {
        Box::pin(async move {
            let grant = &self.grant;
            grant
                .lifetime
                .while_live(Box::pin(async {
                    grant
                        .revalidate_invocation(self.invocation_id)
                        .await
                        .map_err(revalidation_error)?;
                    let completion = Completion::for_backend(self);
                    let Some(bytes) = completion.journal.read(&completion.scope).await? else {
                        return Ok(None);
                    };
                    grant
                        .revalidate_invocation(self.invocation_id)
                        .await
                        .map_err(revalidation_error)?;
                    completion.confirm(&bytes).await.map(Some)
                }))
                .await
                .map_err(|_| SessionError::AuthorityWithdrawn)?
        })
    }
}
