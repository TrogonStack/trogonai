//! Native backend for one host-assigned operation on a managed primary route.

mod completion;

#[cfg(test)]
pub(crate) use completion::CompletionGate;

use super::super::oauth::OAuthReply;
use std::collections::VecDeque;
use std::sync::OnceLock;
use std::time::Duration;
use trogon_decider_runtime::StreamAppend;
use trogon_session_store::AssistantOutcomeAuthority;

use async_trait::async_trait;
use futures_util::{StreamExt, stream};
use tokio::time::{timeout, timeout_at};
use tokio_util::task::AbortOnDropHandle;
use trogon_secrets_client::ReleaseClient;
use trogon_session_plan::wire::plan::ModelDriverRef;
use trogon_std::time::SystemClock;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, RequestOptions, StreamEvent, ToolChoice,
};
use trogonai_harness_gateway::{
    HostProviderBackend, ManagedProviderRegistration, PRIMARY_MAX_TEXT_BYTES, primary_text_stream,
};
use trogonai_harness_host::http::HttpError;
use trogonai_harness_types::{
    ContentHash, FinishReason, HostProviderBinding, Message, ModelId, ProviderCompletion, ProviderUsage,
};

use super::super::constants::{COMPLETION_METADATA_BYTES, MAX_CONVERSE_JSON_BYTES};
use super::super::{PrimaryCompletionJournal, bedrock, chat_completions, google, google_vertex, journal::Scope};
use super::*;

/// The driver identity and audience must come from the trusted deployment.
/// The host selects a durable turn. The Session supplies the invocation ID.
pub struct PrimaryHostOperation {
    pub turn_id: String,
    /// Authenticated Session writer selected by the trusted host.
    pub outcome_writer: SubjectPrincipal,
    /// Tenant-bound storage for terminal results pending Session confirmation.
    pub completions: Arc<PrimaryCompletionJournal>,
    pub installed_driver: ModelDriverRef,
    pub supervisor: Arc<SupervisorReady>,
    pub audience: NatsToken,
    pub custody: ReleaseClient<async_nats::Client, SystemClock>,
}

/// Install as the backend of a Harness HostProviderService for one turn.
pub struct PrimaryBackend<G> {
    grant: Arc<G>,
    model: ModelId,
    operation: PrimaryHostOperation,
    invocation_id: Uuid,
    prompt_digest: [u8; 32],
    submitted: OnceLock<()>,
    pending: completion::Pending,
    #[cfg(test)]
    completion_gate: Option<Arc<completion::CompletionGate>>,
}

impl<S, A, C, E, L, P> PrimaryGrant<S, A, C, E, L, P>
where
    L: ReadyLaunchAuthority,
    P: SessionAdmissionLease,
{
    pub fn bind_primary(self: &Arc<Self>, operation: PrimaryHostOperation) -> Result<PrimaryBackend<Self>, GrantError> {
        self.lifetime.require_live()?;
        let route = &self.route.identity.primary().route;
        let invocation_id = self.primary_invocation_id(&operation.turn_id)?;
        if !operation.completions.belongs_to(&self.routes.tenant)
            || operation.audience != self.ticket.audience
            || route.driver.as_option() != Some(&operation.installed_driver)
        {
            return Err(GrantError::Denied);
        }
        let model = ModelId::new(self.route.identity.primary_model_name()).map_err(|_| GrantError::Denied)?;
        // Session and turn IDs are each at most 128 bytes. Reserve space for
        // both, the message UUID, timestamp, usage and protobuf framing.
        if model.as_str().len() + PRIMARY_MAX_TEXT_BYTES + COMPLETION_METADATA_BYTES
            > trogon_session_store::MAX_SESSION_FACT_PLAINTEXT_BYTES
        {
            return Err(GrantError::Denied);
        }
        let prompt_digest = self.route.turns.prompt(&operation.turn_id).ok_or(GrantError::Denied)?;
        Ok(PrimaryBackend {
            grant: self.clone(),
            model,
            operation,
            invocation_id,
            prompt_digest,
            submitted: OnceLock::new(),
            pending: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            completion_gate: None,
        })
    }
}

impl<S, A, C, E, L: ReadyLaunchAuthority, P> PrimaryBackend<PrimaryGrant<S, A, C, E, L, P>> {
    #[cfg(test)]
    pub(in crate::provider_connection::validation::session) fn set_completion_gate(
        &mut self,
        gate: Arc<completion::CompletionGate>,
    ) {
        self.completion_gate = Some(gate);
    }

    fn operation_digest(&self, domain: &[u8]) -> [u8; 32] {
        self.grant.operation_digest(
            domain,
            &self.prompt_digest,
            &self.operation.outcome_writer,
            &self.operation.turn_id,
        )
    }
}

impl<S, A, C, E, L: ReadyLaunchAuthority, P> PrimaryGrant<S, A, C, E, L, P> {
    fn operation_digest(&self, domain: &[u8], prompt: &[u8; 32], writer: &SubjectPrincipal, turn: &str) -> [u8; 32] {
        let grant = self;
        // A replacement grant has a new ticket ID. Bind the stable evidence
        // and both principals, never the ticket ID or an ephemeral lease.
        // Preserve existing static completion keys. OAuth has no static
        // credential version, so use a separate label in that field.
        let version;
        let (credential, kind): (&[u8], &[u8]) = match &grant.route.credential {
            RouteCredential::Static(pin) => {
                version = pin.version().get().to_be_bytes();
                (pin.credential_digest().as_bytes(), &version)
            }
            RouteCredential::OAuth(digest) => (digest, b"oauth-relay.v1"),
        };
        let mut hash = Sha256::new();
        for part in [
            domain,
            &grant.ticket.ready_digest,
            prompt,
            credential,
            kind,
            &grant.ticket.route_digest,
            &grant.ticket.selection_digest,
            grant.route.identity.plan_digest(),
            grant.route.launch.attempt.as_bytes(),
            grant.ticket.audience.as_str().as_bytes(),
            grant.reader.to_string().as_bytes(),
            writer.to_string().as_bytes(),
            turn.as_bytes(),
            grant.route.identity.primary_model_name().as_bytes(),
        ] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part);
        }
        hash.finalize().into()
    }

    pub(in crate::provider_connection::validation::session) fn completion_scope(
        &self,
        invocation: Uuid,
        prompt: &[u8; 32],
        writer: &SubjectPrincipal,
        turn: &str,
    ) -> Scope {
        let context = self.operation_digest(b"trogonai.primary-completion.v1", prompt, writer, turn);
        Scope {
            key: self.route.launch.key.clone(),
            invocation,
            event: trogon_decider_runtime::CommandId::derive(&invocation, &context).event_id(0),
        }
    }
}

fn denied() -> ProviderError {
    ProviderError::Unauthorized("managed model access denied".into())
}

fn uncertain() -> ProviderError {
    ProviderError::OutcomeUnknown("managed provider delivery interrupted".into())
}

fn encode(
    request: &ProviderRequest,
    expected: &ModelId,
    model: &str,
    target: &PrimaryTarget,
) -> Result<(Vec<u8>, [u8; 32]), ProviderError> {
    let unsupported = || ProviderError::BadRequest("expected a single managed text prompt".into());
    let [Message::User { content, images }] = request.messages.as_slice() else {
        return Err(unsupported());
    };
    let allowed = RequestOptions {
        deadline: request.options.deadline,
        retries: request.options.retries,
        ..Default::default()
    };
    if &request.model != expected
        || content.is_empty()
        || content.len() > MAX_BODY_BYTES
        || !images.is_empty()
        || !request.images.is_empty()
        || !request.tools.is_empty()
        || !request.selected_dynamic.is_empty()
        || !matches!(request.tool_choice, ToolChoice::Auto | ToolChoice::None)
        || request.options != allowed
    {
        return Err(unsupported());
    }
    let bytes = match target {
        PrimaryTarget::Converse(_) => bedrock::request_body(content, PRIMARY_MAX_OUTPUT_TOKENS as u32),
        PrimaryTarget::InvokeModel(_) => bedrock::invoke_request_body(content, PRIMARY_MAX_OUTPUT_TOKENS as u32),
        PrimaryTarget::ChatCompletions(_, output_limit) => {
            chat_completions::request_body(model, content, PRIMARY_MAX_OUTPUT_TOKENS, *output_limit)
        }
        PrimaryTarget::AnthropicMessages(_) => crate::provider_connection::messages::encode(model, content, true),
        PrimaryTarget::GoogleGemini(_) => google::request_body(content, PRIMARY_MAX_OUTPUT_TOKENS),
        PrimaryTarget::GoogleVertex(_) => google_vertex::request_body(content, PRIMARY_MAX_OUTPUT_TOKENS),
        PrimaryTarget::OAuth(super::PersonalProtocol::Messages) => {
            crate::provider_connection::messages::request_body(model, content)
        }
        PrimaryTarget::OAuthStream(super::PersonalProtocol::Messages) => {
            crate::provider_connection::messages::encode(model, content, true)
        }
        PrimaryTarget::Responses
        | PrimaryTarget::OAuth(super::PersonalProtocol::Responses)
        | PrimaryTarget::OAuthStream(super::PersonalProtocol::Responses) => serde_json::to_vec(&TextRequest {
            model,
            input: content.as_str(),
            stream: matches!(target, PrimaryTarget::Responses | PrimaryTarget::OAuthStream(_)),
            store: false,
            max_output_tokens: PRIMARY_MAX_OUTPUT_TOKENS,
        }),
    }
    .map_err(|_| unsupported())?;
    if bytes.len() > MAX_BODY_BYTES {
        return Err(unsupported());
    }
    Ok((bytes, Sha256::digest(content.as_bytes()).into()))
}

fn converse_events(mut body: trogonai_harness_host::http::ResponseBody) -> EventStream {
    // A non-streaming response must be complete and bounded before we can
    // expose any text. The caller guards every poll with the live lease.
    let read = async move {
        let mut bytes = Vec::new();
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|_| uncertain())?;
            if chunk.len() > MAX_CONVERSE_JSON_BYTES - bytes.len() {
                return Err(uncertain());
            }
            bytes.extend_from_slice(&chunk);
        }
        let reply = bedrock::decode_response(&bytes).ok_or_else(uncertain)?;
        if reply.text.is_empty()
            || reply.text.len() > PRIMARY_MAX_TEXT_BYTES
            || u64::from(reply.output_tokens) > PRIMARY_MAX_OUTPUT_TOKENS
        {
            return Err(uncertain());
        }
        Ok(ProviderCompletion {
            content: Some(reply.text),
            finish_reason: Some(FinishReason::Stop),
            usage: ProviderUsage {
                input_tokens: Some(reply.input_tokens.into()),
                output_tokens: Some(reply.output_tokens.into()),
                ..Default::default()
            },
            ..Default::default()
        })
    };
    finite_events(read)
}

fn google_events(mut body: trogonai_harness_host::http::ResponseBody) -> EventStream {
    let read = async move {
        let mut bytes = Vec::new();
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|_| uncertain())?;
            if chunk.len() > MAX_CONVERSE_JSON_BYTES.saturating_sub(bytes.len()) {
                return Err(uncertain());
            }
            bytes.extend_from_slice(&chunk);
        }
        let reply = google::decode_response(&bytes, PRIMARY_MAX_OUTPUT_TOKENS).ok_or_else(uncertain)?;
        if reply.text.is_empty() || reply.text.len() > PRIMARY_MAX_TEXT_BYTES {
            return Err(uncertain());
        }
        Ok(ProviderCompletion {
            content: Some(reply.text),
            finish_reason: Some(FinishReason::Stop),
            usage: ProviderUsage {
                input_tokens: Some(reply.input_tokens.into()),
                output_tokens: Some(reply.output_tokens.into()),
                ..Default::default()
            },
            ..Default::default()
        })
    };
    finite_events(read)
}

fn google_vertex_events(mut body: trogonai_harness_host::http::ResponseBody, model: &str) -> EventStream {
    let model = model.to_owned();
    let read = async move {
        let mut bytes = Vec::new();
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|_| uncertain())?;
            if chunk.len() > MAX_CONVERSE_JSON_BYTES.saturating_sub(bytes.len()) {
                return Err(uncertain());
            }
            bytes.extend_from_slice(&chunk);
        }
        let reply = google_vertex::decode_response(&bytes, &model, PRIMARY_MAX_OUTPUT_TOKENS).ok_or_else(uncertain)?;
        if reply.text.is_empty() || reply.text.len() > PRIMARY_MAX_TEXT_BYTES {
            return Err(uncertain());
        }
        Ok(ProviderCompletion {
            content: Some(reply.text),
            finish_reason: Some(FinishReason::Stop),
            usage: ProviderUsage {
                input_tokens: Some(reply.input_tokens.into()),
                output_tokens: Some(reply.output_tokens.into()),
                ..Default::default()
            },
            ..Default::default()
        })
    };
    finite_events(read)
}

struct ChatState {
    body: trogonai_harness_host::http::ResponseBody,
    validator: chat_completions::StreamValidator,
    content: String,
    finish_reason: Option<String>,
    usage: Option<chat_completions::TokenUsage>,
    pending: VecDeque<StreamEvent>,
    done_seen: bool,
    finished: bool,
}

fn chat_events(body: trogonai_harness_host::http::ResponseBody, model: &str) -> EventStream {
    let state = ChatState {
        body,
        validator: chat_completions::StreamValidator::new(model),
        content: String::new(),
        finish_reason: None,
        usage: None,
        pending: VecDeque::new(),
        done_seen: false,
        finished: false,
    };
    Box::pin(stream::unfold(Some(state), |state| async move {
        let mut state = state?;
        loop {
            if let Some(event) = state.pending.pop_front() {
                return Some((Ok(event), Some(state)));
            }
            if state.finished {
                return None;
            }
            match state.body.next().await {
                Some(Ok(chunk)) => {
                    let events = match state.validator.push(&chunk) {
                        Ok(events) => events,
                        Err(_) => return Some((Err(uncertain()), None)),
                    };
                    for event in events {
                        if event.done {
                            state.done_seen = true;
                            continue;
                        }
                        if let Some(text) = event.content {
                            if text.len() > PRIMARY_MAX_TEXT_BYTES.saturating_sub(state.content.len()) {
                                return Some((Err(uncertain()), None));
                            }
                            state.content.push_str(&text);
                            if !text.is_empty() {
                                state.pending.push_back(StreamEvent::Content(text));
                            }
                        }
                        if let Some(reason) = event.finish_reason {
                            if state.finish_reason.as_deref().is_some_and(|prior| prior != reason) {
                                return Some((Err(uncertain()), None));
                            }
                            state.finish_reason = Some(reason);
                        }
                        if let Some(usage) = event.usage {
                            if state.usage.is_some() || usage.completion_tokens > PRIMARY_MAX_OUTPUT_TOKENS {
                                return Some((Err(uncertain()), None));
                            }
                            state.usage = Some(usage);
                        }
                    }
                }
                Some(Err(_)) => return Some((Err(uncertain()), None)),
                None => {
                    if !state.done_seen || state.validator.finish().is_err() || state.content.trim().is_empty() {
                        return Some((Err(uncertain()), None));
                    }
                    let finish_reason = state.finish_reason.as_deref().and_then(FinishReason::parse_legacy);
                    let Some(finish_reason) = finish_reason else {
                        return Some((Err(uncertain()), None));
                    };
                    let Some(usage) = state.usage.take() else {
                        return Some((Err(uncertain()), None));
                    };
                    state
                        .pending
                        .push_back(StreamEvent::Finished(Box::new(ProviderCompletion {
                            content: Some(std::mem::take(&mut state.content)),
                            finish_reason: Some(finish_reason),
                            usage: ProviderUsage {
                                input_tokens: Some(usage.prompt_tokens),
                                output_tokens: Some(usage.completion_tokens),
                                ..Default::default()
                            },
                            ..Default::default()
                        })));
                    state.finished = true;
                }
            }
        }
    }))
}

fn finite_events(
    read: impl Future<Output = Result<ProviderCompletion, ProviderError>> + Send + 'static,
) -> EventStream {
    Box::pin(stream::once(read).flat_map(|result| {
        let events = match result {
            Ok(done) => vec![
                Ok(StreamEvent::Content(done.content.clone().unwrap_or_default())),
                Ok(StreamEvent::Finished(Box::new(done))),
            ],
            Err(error) => vec![Err(error)],
        };
        stream::iter(events)
    }))
}

#[async_trait]
impl<S, A, C, E, L, P> HostProviderBackend for PrimaryBackend<PrimaryGrant<S, A, C, E, L, P>>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
    A: AssistantOutcomeAuthority<PlanIdentity = ManagedReadyPlanIdentity> + 'static,
    C: SessionFactCodec + 'static,
    E: ReadyEvidenceReader + 'static,
    L: ReadyLaunchAuthority + 'static,
    L::Lease: 'static,
    P: SessionAdmissionLease + 'static,
{
    fn managed_registration(&self) -> Result<Option<ManagedProviderRegistration>, ProviderError> {
        self.grant.lifetime.require_live().map_err(|_| denied())?;
        let mut hash = Sha256::new();
        hash.update(self.operation_digest(b"trogonai.primary-host-binding.v1"));
        hash.update(self.invocation_id.as_bytes());
        Ok(Some(ManagedProviderRegistration {
            product_digest: ContentHash::from_bytes(self.grant.route.launch.product_artifact_digest),
            binding: HostProviderBinding::new(ContentHash::from_bytes(hash.finalize().into())),
            model: self.model.clone(),
        }))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.grant
            .revalidate_invocation(self.invocation_id)
            .await
            .map_err(|_| denied())?;
        Ok(vec![self.model.clone()])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        let grant = &self.grant;
        let lifetime = grant.lifetime.clone();
        let budget = request.options.deadline.unwrap_or(MAX_LIFETIME).min(MAX_LIFETIME);
        let deadline = tokio::time::Instant::from_std(lifetime.deadline.min(Instant::now() + budget));
        let (body, digest) = encode(
            &request,
            &self.model,
            &grant.route.identity.primary().route.provider_model.value,
            &grant.ticket.target,
        )?;
        let op = &self.operation;
        let invocation = PrimaryInvocation {
            id: self.invocation_id,
            body: &body,
        };
        // Reject a different prompt before consuming the host admission or
        // requesting a signature. Grant admission checks the signed body again.
        if self.prompt_digest != digest {
            return Err(denied());
        }
        let journal = timeout_at(deadline, lifetime.while_live(op.completions.current())).await;
        if !matches!(journal, Ok(Ok(Ok(())))) {
            return Err(denied());
        }
        let proof = timeout_at(
            deadline,
            op.supervisor.prove_primary(grant.ticket(), &op.audience, &invocation),
        )
        .await
        .map_err(|_| denied())?
        .map_err(|_| denied())?;
        lifetime.require_live().map_err(|_| denied())?;
        if deadline <= tokio::time::Instant::now() {
            return Err(denied());
        }
        // A second host call must not turn a lost response into a new paid operation.
        self.submitted.set(()).map_err(|_| uncertain())?;
        admission.admit().map_err(|_| denied())?;
        let dispatch = async {
            if matches!(
                grant.ticket.target,
                PrimaryTarget::OAuth(_) | PrimaryTarget::OAuthStream(_)
            ) {
                return match grant.dispatch_oauth(&invocation, &proof).await? {
                    OAuthReply::Complete(done) => Ok(finite_events(std::future::ready(Ok(*done)))),
                    OAuthReply::Streaming(events) => Ok(events),
                };
            }
            let response = grant.dispatch(&invocation, &proof, op.custody.clone()).await?;
            let bytes = stream::try_unfold(response, |mut response| async move {
                response
                    .chunk()
                    .await
                    .map(|chunk| chunk.map(|data| (data, response)))
                    .map_err(|_| HttpError::Transport {
                        message: "managed stream interrupted".into(),
                        possibly_delivered: true,
                    })
            });
            match grant.ticket.target {
                PrimaryTarget::Responses => Ok(primary_text_stream(
                    Box::pin(bytes),
                    &grant.route.identity.primary().route.provider_model.value,
                )),
                PrimaryTarget::ChatCompletions(_, _) => Ok(chat_events(
                    Box::pin(bytes),
                    &grant.route.identity.primary().route.provider_model.value,
                )),
                PrimaryTarget::AnthropicMessages(_) => Ok(crate::provider_connection::messages::stream::events(
                    Box::pin(bytes),
                    &grant.route.identity.primary().route.provider_model.value,
                )),
                PrimaryTarget::GoogleGemini(_) => Ok(google_events(Box::pin(bytes))),
                PrimaryTarget::GoogleVertex(_) => Ok(google_vertex_events(
                    Box::pin(bytes),
                    &grant.route.identity.primary().route.provider_model.value,
                )),
                PrimaryTarget::Converse(_) | PrimaryTarget::InvokeModel(_) => Ok(converse_events(Box::pin(bytes))),
                PrimaryTarget::OAuth(_) | PrimaryTarget::OAuthStream(_) => {
                    Err(DispatchError::Admission(GrantError::Denied))
                }
            }
        };
        let events = timeout_at(deadline, Box::pin(dispatch))
            .await
            .map_err(|_| uncertain())?
            .map_err(|error| match error {
                DispatchError::Admission(GrantError::Replay | GrantError::ClaimUnconfirmed)
                | DispatchError::OutcomeUnknown
                | DispatchError::Response => uncertain(),
                _ => denied(),
            })?;
        // A finite OAuth reply was rechecked when its relay call returned.
        let recheck =
            (!matches!(grant.ticket.target, PrimaryTarget::OAuth(_))).then(|| (grant.clone(), self.invocation_id));
        let recoverable = matches!(grant.route.credential, RouteCredential::Static(_));
        // The decoder may still hold complete events from an earlier socket read.
        Ok(Box::pin(stream::unfold(
            Some((events, lifetime, completion::Completion::for_backend(self), recheck)),
            move |state| async move {
                let (mut events, lifetime, completion, recheck) = state?;
                let result = timeout_at(deadline, lifetime.while_live(events.next())).await;
                if deadline <= tokio::time::Instant::now() {
                    return Some((Err(uncertain()), None));
                }
                match result {
                    Ok(Ok(Some(Ok(event @ StreamEvent::Content(_))))) => {
                        Some((Ok(event), Some((events, lifetime, completion, recheck))))
                    }
                    Ok(Ok(Some(Ok(StreamEvent::Finished(done))))) => {
                        if let Some((grant, id)) = recheck {
                            // Wasmtime polls the guest stream inline on its fiber. Replay
                            // the authoritative Session history on the runtime stack and
                            // cancel the read if the guest drops the stream.
                            let check =
                                AbortOnDropHandle::new(tokio::spawn(
                                    async move { grant.revalidate_invocation(id).await },
                                ));
                            match timeout_at(deadline, lifetime.while_live(check)).await {
                                Ok(Ok(Ok(Ok(())))) => {}
                                // An outage is not a withdrawal. Seal the paid reply for recovery,
                                // which rechecks access before the Session can accept it.
                                Ok(Ok(Ok(Err(error)))) if recoverable && error.is_outage() => {
                                    let _ = timeout_at(deadline, lifetime.while_live(completion.retain(&done))).await;
                                    return Some((Err(uncertain()), None));
                                }
                                Err(_) if recoverable => {
                                    // The request deadline no longer bounds journal custody. Keep a
                                    // static reply whose authority verdict timed out so recovery can
                                    // recheck the live binding before confirming it.
                                    let _ = timeout(Duration::from_secs(5), completion.retain(&done)).await;
                                    return Some((Err(uncertain()), None));
                                }
                                _ => return Some((Err(uncertain()), None)),
                            }
                        }
                        let result = timeout_at(deadline, lifetime.while_live(completion.persist(&done))).await;
                        if matches!(result, Ok(Ok(Ok(())))) && tokio::time::Instant::now() < deadline {
                            Some((Ok(StreamEvent::Finished(done)), None))
                        } else {
                            Some((Err(uncertain()), None))
                        }
                    }
                    _ => Some((Err(uncertain()), None)),
                }
            },
        )))
    }
}

#[cfg(test)]
mod tests;
