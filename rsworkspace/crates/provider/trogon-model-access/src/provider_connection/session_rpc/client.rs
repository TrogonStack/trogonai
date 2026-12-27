//! Local client API for the same authorized accounts as the Session RPC.
mod constants;
mod decision;
pub use decision::{CaptureDecision, DecisionRequest};
mod events;
mod input;
mod native;
mod native_input;
pub use native_input::native_responses_model;
mod observe;
mod standalone;

use super::*;
use crate::provider_connection::validation::session::{
    NativeReply, NativeRequest, NativeTarget, oauth::PersonalProtocol,
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request as HttpRequest, State},
    http::StatusCode,
    response::{IntoResponse, Response as HttpResponse},
    routing::post,
};
use constants::{COUNT, MAX_READERS, MESSAGES, READ_LIMIT, READ_TIMEOUT, REQUEST_TIMEOUT, RESPONSES};
use input::Selection;
use observe::Observed;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Instant;
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, mpsc};
use tokio::time::{sleep_until, timeout};
use tokio_util::task::AbortOnDropHandle;

pub(super) enum Update {
    Text(String),
    Complete {
        text: String,
        input_tokens: u64,
        output_tokens: u64,
    },
    Denied,
    Failed,
}

/// A separately provisioned client identity scoped to one person's workers.
/// The digest covers the ASCII base64url encoding of 32 random bytes without
/// padding. The credential is never forwarded to the provider.
pub struct MessagesEndpoint {
    listener: TcpListener,
    identity: Identity,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Native,
    SessionTurn,
}

struct Identity {
    mode: Mode,
    standalone: Option<(PersonalProtocol, String)>,
    caller: Caller,
    digest: [u8; 32],
    expires: Instant,
    authority: String,
    readers: Semaphore,
}

impl MessagesEndpoint {
    pub fn new(
        listener: TcpListener,
        caller: Caller,
        bearer_sha256: [u8; 32],
        expires: Instant,
    ) -> Result<Self, SettingsError> {
        let address = listener.local_addr().map_err(|_| SettingsError::Endpoint)?;
        if address.ip() != Ipv4Addr::LOCALHOST
            || caller.person.kind() != PrincipalKind::Person
            || expires <= Instant::now()
            || bearer_sha256 == [0; 32]
        {
            return Err(SettingsError::Policy);
        }
        Ok(Self {
            listener,
            identity: Identity {
                mode: Mode::Native,
                standalone: None,
                caller,
                digest: bearer_sha256,
                expires,
                authority: address.to_string(),
                readers: Semaphore::new(MAX_READERS),
            },
        })
    }

    /// Translate one text prompt into a journaled Harness turn instead of
    /// forwarding native Messages requests. Only the host can select this.
    #[must_use]
    pub fn with_session_turns(mut self) -> Self {
        self.identity.mode = Mode::SessionTurn;
        self
    }

    pub(super) fn belongs_to(&self, access: &ApprovedPrimaryAccess) -> bool {
        self.identity.caller.tenant == access.tenant
            && self.identity.caller.person == access.reader
            && self.identity.expires > Instant::now()
    }

    pub(super) fn attach<W: Account, L: SessionAdmissionLease + 'static>(
        self,
        turns: Arc<Turns<W, L>>,
    ) -> (TcpListener, Router) {
        let state = Arc::new(Client {
            turns,
            identity: self.identity,
        });
        let router = Router::new().route("/api/hello", axum::routing::head(|| async { StatusCode::NO_CONTENT }));
        let router = if matches!(state.identity.standalone, Some((PersonalProtocol::Responses, _))) {
            router.route(RESPONSES, post(handle::<W, L>))
        } else {
            router
                .route(MESSAGES, post(handle::<W, L>))
                .route(COUNT, post(handle::<W, L>))
        };
        (self.listener, router.with_state(state))
    }
}

struct Client<W, L> {
    identity: Identity,
    turns: Arc<Turns<W, L>>,
}

pub(super) trait Account: Send + 'static {
    fn accepts(&self, model: &str) -> bool;
    fn native(
        &self,
        caller: &Caller,
        target: NativeTarget,
        request: NativeRequest,
    ) -> impl Future<Output = Result<NativeReply, TurnError>> + Send;
    fn count(&self, caller: &Caller, turn: TurnRequest<'_>) -> impl Future<Output = Result<u64, TurnError>> + Send;
    fn stream(
        &self,
        caller: &Caller,
        turn: TurnRequest<'_>,
        updates: mpsc::Sender<Update>,
    ) -> impl Future<Output = Result<Update, TurnError>> + Send;
}

impl<S, A, C, E, L> Account for SessionWorker<S, A, C, E, L>
where
    E: ReadyEvidenceReader + 'static,
    L: ReadyLaunchAuthority + 'static,
    L::Lease: 'static,
    S: StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
    A: UserMessageAuthority<PlanIdentity = ManagedReadyPlanIdentity>
        + AssistantStartAuthority
        + AssistantOutcomeAuthority
        + 'static,
    C: SessionFactCodec + 'static,
{
    fn accepts(&self, model: &str) -> bool {
        self.access.model == model && self.routes.supports_messages(model)
    }

    async fn native(
        &self,
        caller: &Caller,
        target: NativeTarget,
        request: NativeRequest,
    ) -> Result<NativeReply, TurnError> {
        self.routes
            .native_messages(&self.runtime, &self.access, caller, target, request, &self.host)
            .await
    }

    async fn count(&self, caller: &Caller, turn: TurnRequest<'_>) -> Result<u64, TurnError> {
        self.routes
            .count_tokens(&self.runtime, &self.access, caller, turn, &self.host)
            .await
    }

    async fn stream(
        &self,
        caller: &Caller,
        turn: TurnRequest<'_>,
        updates: mpsc::Sender<Update>,
    ) -> Result<Update, TurnError> {
        let reply = self
            .routes
            .execute_turn(
                &self.runtime,
                &self.access,
                caller,
                turn,
                self.host.clone(),
                |backend, prompt| self.guest.deliver(Arc::new(Observed { backend, updates }), prompt),
            )
            .await?;
        if reply.model.strip_prefix("anthropic/") != Some(self.access.model.as_str()) {
            return Err(TurnError::OutcomeUnknown);
        }
        Ok(Update::Complete {
            text: reply.text,
            input_tokens: reply.input_tokens.ok_or(TurnError::OutcomeUnknown)?,
            output_tokens: reply.output_tokens.ok_or(TurnError::OutcomeUnknown)?,
        })
    }
}

#[derive(serde::Serialize)]
struct TokenCount {
    input_tokens: u64,
}

async fn handle<W: Account, L: SessionAdmissionLease + 'static>(
    State(state): State<Arc<Client<W, L>>>,
    req: HttpRequest,
) -> HttpResponse {
    match state.invoke(req).await {
        Ok(reply) => reply,
        Err(status) => (status, [("x-should-retry", "false"), ("cache-control", "no-store")]).into_response(),
    }
}

impl<W: Account, L: SessionAdmissionLease + 'static> Client<W, L> {
    async fn invoke(self: Arc<Self>, req: HttpRequest) -> Result<HttpResponse, StatusCode> {
        let (parts, body) = req.into_parts();
        let auth = &self.identity;
        if auth.expires <= Instant::now() || !input::authenticated(&parts.headers, &auth.digest) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        const PIN: &str = "x-trogonai-connection-sha256";
        if parts.headers.contains_key(PIN) {
            let (_, expected) = auth.standalone.as_ref().ok_or(StatusCode::FORBIDDEN)?;
            if input::one(&parts.headers, PIN) != Some(expected.as_str()) {
                return Err(StatusCode::FORBIDDEN);
            }
        }
        let decision_pin = if parts.headers.contains_key(CaptureDecision::HEADER) {
            let Some((PersonalProtocol::Responses, pin)) = &auth.standalone else {
                return Err(StatusCode::FORBIDDEN);
            };
            if parts.extensions.get::<CaptureDecision>().is_none() {
                return Err(StatusCode::FORBIDDEN);
            }
            if input::one(&parts.headers, CaptureDecision::HEADER) != Some("v1")
                || !parts.headers.contains_key(PIN)
                || !parts.headers.contains_key("idempotency-key")
            {
                return Err(StatusCode::BAD_REQUEST);
            }
            Some(pin.as_str())
        } else {
            None
        };
        if auth.mode == Mode::Native {
            return self.forward(parts, body, decision_pin).await;
        }
        let mut selection = Selection::parse(&parts, &auth.authority)?;
        drop(parts);
        let permit = auth.readers.try_acquire().map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        let bytes = timeout(READ_TIMEOUT, to_bytes(body, READ_LIMIT))
            .await
            .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
            .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        let model = selection.read(&bytes).ok_or(StatusCode::BAD_REQUEST)?;
        drop(permit);
        if auth.expires <= Instant::now() {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if self.turns.stopped.is_cancelled() {
            return Err(StatusCode::FORBIDDEN);
        }
        let slot = self
            .turns
            .select(&selection.request)
            .map_err(|_| StatusCode::FORBIDDEN)?;
        let worker = slot
            .worker
            .clone()
            .try_lock_owned()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        if !worker.accepts(&model) {
            return Err(StatusCode::FORBIDDEN);
        }
        let deadline = auth
            .expires
            .min(slot.live.deadline())
            .min(Instant::now() + REQUEST_TIMEOUT);
        let live = slot.live.clone();
        let stopped = self.turns.stopped.clone();
        let caller = Caller {
            tenant: auth.caller.tenant.clone(),
            person: auth.caller.person.clone(),
        };
        let turn = parse(&selection.request).ok_or(StatusCode::BAD_REQUEST)?;
        if selection.count {
            let n = tokio::select! {
                biased;
                () = stopped.cancelled() => return Err(StatusCode::FORBIDDEN),
                () = live.withdrawn() => return Err(StatusCode::FORBIDDEN),
                () = sleep_until(deadline.into()) => return Err(StatusCode::GATEWAY_TIMEOUT),
                value = worker.count(&caller, turn) => value.map_err(|error| match error {
                    TurnError::Denied => StatusCode::FORBIDDEN,
                    TurnError::Invalid => StatusCode::BAD_REQUEST,
                    _ => StatusCode::BAD_GATEWAY,
                })?,
            };
            if stopped.is_cancelled() || Instant::now() >= deadline || live.require_live().is_err() {
                return Err(StatusCode::FORBIDDEN);
            }
            return Ok((
                [("cache-control", "no-store"), ("x-should-retry", "false")],
                Json(TokenCount { input_tokens: n }),
            )
                .into_response());
        }
        let id = turn.id;
        let (tx, rx) = mpsc::channel(1);
        let task = AbortOnDropHandle::new(tokio::spawn(async move {
            let Some(turn) = parse(&selection.request) else { return };
            let output = tokio::select! {
                biased;
                () = stopped.cancelled() => return,
                () = live.withdrawn() => return,
                () = sleep_until(deadline.into()) => return,
                result = worker.stream(&caller, turn, tx.clone()) => match result {
                    Ok(output) => output,
                    Err(TurnError::Denied) => Update::Denied,
                    Err(_) => Update::Failed,
                },
            };
            if !stopped.is_cancelled() && Instant::now() < deadline && live.require_live().is_ok() {
                tokio::select! {
                    biased;
                    () = stopped.cancelled() => {},
                    () = live.withdrawn() => {},
                    () = sleep_until(deadline.into()) => {},
                    _ = tx.send(output) => {},
                }
            }
        }));
        Ok(events::response(model, id, rx, task).await)
    }
}

#[cfg(test)]
mod tests;
