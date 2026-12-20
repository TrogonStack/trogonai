//! Typed session commands sharing ACP's session backend and prompt handler.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex, MutexGuard};

use trogonai_harness_auth::CatalogAccess;
use trogonai_harness_contracts::OperationId;
use trogonai_harness_gateway::capabilities::{Capabilities, CapabilityResolver};
use trogonai_harness_gateway::model_catalog::{CatalogLoader, CatalogRequest, CatalogView};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_output::session_event::{PermissionRequestId, SessionEvent, SessionObserver};
use trogonai_harness_types::{ContentHash, ModelId, ReasoningEffort, SessionId, TurnId, TurnPresentationOutcome};

use crate::active_session::ActiveSessionState;
use crate::jsonrpc::{FrameSink, Message, RequestId};
use crate::legacy_url::PendingLegacyUrls;
use crate::outbound::OutboundRequests;
use crate::prompt::permission_option::PermissionOption;
use crate::prompt_seam::{PromptHandler, TerminalOutcome};
use crate::server::{ServerState, SharedWriter, dispatch};
use crate::session_backend::SessionBackend;
use crate::steering::SteerAdmission;

mod constants;
mod params;
use constants::{MAX_COMMANDS, MAX_PROMPT_BYTES, MAX_REQUEST_ID_BYTES};
use trogonai_harness_agent::portable_journal::JournalError;

/// Retained admission state of an identified command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    /// The command completed successfully.
    Accepted,
    /// The command was refused or failed at the runtime boundary.
    Rejected,
    /// The command was admitted and is still running.
    Pending,
    /// No receipt for this identity exists in this session, or the command's
    /// durable write may have been stored but was never confirmed. Sending
    /// it again under a new identity may repeat it.
    Unknown,
}

/// A retry-safe receipt retained for the session resource's lifetime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResult {
    /// Caller-selected identity.
    pub request_id: String,
    /// Current admission state.
    pub disposition: Disposition,
    /// Reason for rejection or terminal failure.
    pub message: Option<String>,
}

/// Image bytes resolved from a host-owned artifact reference, ready to enter
/// the same content-block path ACP's own `session/prompt` image blocks use.
#[derive(Debug, Clone)]
pub struct PromptImage {
    /// The raw, already-decoded image bytes.
    pub bytes: Vec<u8>,
    /// The image's MIME type, as carried on the artifact reference.
    pub media_type: String,
}

/// A stable fingerprint input covering `text` and every attached image, so
/// retrying the same request id with different images is never mistaken for
/// a repeat of the first.
fn prompt_fingerprint(text: &str, images: &[PromptImage]) -> CommandFingerprint {
    let mut input = CommandFingerprint::new(text);
    for image in images {
        input.image(
            &ContentHash::of(&image.bytes).to_string(),
            &image.media_type,
            &image.bytes.len().to_string(),
        );
    }
    input
}

fn persisted_fingerprint(
    blocks: &serde_json::Value,
) -> Result<CommandFingerprint, trogonai_harness_agent::portable_journal::JournalError> {
    let blocks = blocks.as_array().ok_or(JournalError::Invalid)?;
    let text = blocks
        .first()
        .and_then(|block| block["text"].as_str())
        .ok_or(JournalError::Invalid)?;
    let images = blocks
        .iter()
        .skip(1)
        .map(|block| {
            Ok(PromptImage {
                bytes: trogonai_harness_text::base64::decode(block["data"].as_str().ok_or(JournalError::Invalid)?)
                    .map_err(|_| JournalError::Invalid)?,
                media_type: block["mimeType"].as_str().ok_or(JournalError::Invalid)?.to_owned(),
            })
        })
        .collect::<Result<Vec<_>, JournalError>>()?;
    Ok(prompt_fingerprint(text, &images))
}

/// An attached image's declared identity, carried by its host-owned artifact
/// reference. Steering rejects attached images outright, so only the
/// identity already vouched for at capture time is needed, never the bytes.
#[derive(Debug, Clone)]
pub struct SteerImageRef {
    /// The image's digest, as hex, already verified by the artifact service.
    pub sha256_hex: String,
    /// The image's MIME type, as carried on the artifact reference.
    pub media_type: String,
    /// The image's declared byte length.
    pub byte_length: u64,
}

fn steer_fingerprint(text: &str, images: &[SteerImageRef]) -> CommandFingerprint {
    let mut input = CommandFingerprint::new(text);
    for image in images {
        input.image(&image.sha256_hex, &image.media_type, &image.byte_length.to_string());
    }
    input
}

trait ReceiptInput {
    fn encoded(&self) -> &str;
    fn input_bytes(&self) -> usize;
}

impl ReceiptInput for str {
    fn encoded(&self) -> &str {
        self
    }

    fn input_bytes(&self) -> usize {
        self.len()
    }
}

struct CommandFingerprint {
    encoded: String,
    input_bytes: usize,
}

impl CommandFingerprint {
    fn new(text: &str) -> Self {
        let mut input = Self {
            encoded: String::new(),
            input_bytes: text.len(),
        };
        input.field(text);
        input
    }

    fn field(&mut self, value: &str) {
        self.encoded.push_str(&value.len().to_string());
        self.encoded.push(':');
        self.encoded.push_str(value);
    }

    fn image(&mut self, digest: &str, media_type: &str, length: &str) {
        // Keep the established input budget independent of framing overhead.
        self.input_bytes = self
            .input_bytes
            .saturating_add(3)
            .saturating_add(digest.len())
            .saturating_add(media_type.len())
            .saturating_add(length.len());
        for value in [digest, media_type, length] {
            self.field(value);
        }
    }
}

impl ReceiptInput for CommandFingerprint {
    fn encoded(&self) -> &str {
        &self.encoded
    }

    fn input_bytes(&self) -> usize {
        self.input_bytes
    }
}

#[derive(Clone)]
struct Receipt {
    fingerprint: ContentHash,
    result: CommandResult,
}

#[derive(Default)]
struct Receipts(BTreeMap<String, Receipt>);

impl Receipts {
    /// Records a new command under `id`, handing back `id` as the operation
    /// it names.
    fn admit<I: ReceiptInput + ?Sized>(
        &mut self,
        id: &str,
        kind: &str,
        input: &I,
    ) -> Result<OperationId, CommandResult> {
        let fingerprint = ContentHash::of(format!("{kind}\0{}", input.encoded()).as_bytes());
        if let Some(receipt) = self.0.get(id) {
            return Err(if receipt.fingerprint == fingerprint {
                receipt.result.clone()
            } else {
                rejected(id, "request id already names different input")
            });
        }
        let operation = match OperationId::new(id) {
            Ok(operation) if id.len() <= MAX_REQUEST_ID_BYTES && input.input_bytes() <= MAX_PROMPT_BYTES => operation,
            _ => return Err(rejected(id, "invalid request id or oversized input")),
        };
        if self.0.len() >= MAX_COMMANDS {
            return Err(rejected(id, "session command retention limit reached"));
        }
        self.0.insert(
            id.to_owned(),
            Receipt {
                fingerprint,
                result: CommandResult {
                    request_id: id.to_owned(),
                    disposition: Disposition::Pending,
                    message: None,
                },
            },
        );
        Ok(operation)
    }

    fn finish(&mut self, id: &str, disposition: Disposition, message: Option<String>) -> CommandResult {
        let result = CommandResult {
            request_id: id.to_owned(),
            disposition,
            message,
        };
        if let Some(receipt) = self.0.get_mut(id) {
            receipt.result = result.clone();
        }
        result
    }
}

fn rejected(id: &str, message: &str) -> CommandResult {
    CommandResult {
        request_id: id.to_owned(),
        disposition: Disposition::Rejected,
        message: Some(message.to_owned()),
    }
}

/// Existing ACP turn future, driven by the embedding's executor.
pub type TurnTask = Pin<Box<dyn Future<Output = ()>>>;

type Responses = Arc<Mutex<BTreeMap<String, Result<(), RequestFailure>>>>;

/// Takes the session request answers not yet collected.
#[expect(
    clippy::expect_used,
    reason = "a poisoned lock means another thread already panicked mid-update"
)]
fn lock_responses(responses: &Responses) -> MutexGuard<'_, BTreeMap<String, Result<(), RequestFailure>>> {
    responses.lock().expect("response sink poisoned")
}

/// Why a session request failed, and whether it may still have taken effect.
#[derive(Debug)]
struct RequestFailure {
    disposition: Disposition,
    message: String,
}

impl RequestFailure {
    fn rejected(message: impl Into<String>) -> Self {
        Self {
            disposition: Disposition::Rejected,
            message: message.into(),
        }
    }
}

impl From<RequestFailure> for String {
    fn from(failure: RequestFailure) -> Self {
        failure.message
    }
}

type Permissions = Arc<Mutex<BTreeSet<PermissionRequestId>>>;

/// Takes the permission requests still waiting on the client.
#[expect(
    clippy::expect_used,
    reason = "a poisoned lock means another thread already panicked mid-update"
)]
fn lock_permissions(permissions: &Permissions) -> MutexGuard<'_, BTreeSet<PermissionRequestId>> {
    permissions.lock().expect("permission lock poisoned")
}

/// Cancellation capabilities detached from the runtime's mutable state lock.
#[derive(Clone)]
pub struct CancellationHandle {
    token: CancelToken,
    outbound: Arc<OutboundRequests>,
    legacy_urls: Rc<PendingLegacyUrls>,
    permissions: Permissions,
    closed: Rc<Cell<bool>>,
    generation: Rc<Cell<u64>>,
    readmission_generation: Weak<Cell<u64>>,
    readmission: Weak<RefCell<Option<crate::recorded_read_resume::RecordedReadReadmission>>>,
}

impl CancellationHandle {
    /// Stops the active turn and releases client-response waiters immediately.
    pub fn cancel(&self) {
        if let Some(generation) = self.readmission_generation.upgrade() {
            generation.set(generation.get().saturating_add(1));
        }
        let revoked = self
            .readmission
            .upgrade()
            .and_then(|readmission| readmission.replace(None));
        drop(revoked);
        if let Some(next) = self.generation.get().checked_add(1) {
            self.generation.set(next);
        } else {
            self.closed.set(true);
        }
        self.token.cancel();
        self.outbound.cancel_all();
        self.legacy_urls.clear();
        lock_permissions(&self.permissions).clear();
    }

    /// Permanently closes admission and cancels current work.
    pub fn close(&self) {
        self.closed.set(true);
        self.cancel();
    }
}

struct ObservedTurn {
    session_id: SessionId,
    listener: RefCell<Option<Rc<dyn SessionObserver>>>,
    last_turn: Cell<Option<TurnId>>,
    terminal_outcome: Cell<Option<TurnPresentationOutcome>>,
    finished_outcome: Cell<Option<TurnPresentationOutcome>>,
    finished: Cell<bool>,
    tracer: Arc<trogonai_harness_host::Tracer>,
    authority: RefCell<Option<crate::worker_handoff::WorkerAuthority>>,
}

impl ObservedTurn {
    fn begin(&self) {
        self.last_turn.set(None);
        self.terminal_outcome.set(None);
        self.finished_outcome.set(None);
        self.finished.set(false);
    }

    fn finish(&self, outcome: TurnPresentationOutcome, error: Option<&str>) {
        if self
            .authority
            .borrow()
            .as_ref()
            .is_some_and(|authority| authority.check().is_err())
        {
            return;
        }
        if self.finished.get() {
            return;
        }
        let turn = self
            .last_turn
            .get()
            .unwrap_or_else(|| TurnId::new(self.tracer.next_turn().get()));
        if let Some(message) = error {
            self.observe(
                &self.session_id,
                turn,
                SessionEvent::Error {
                    message: message.to_owned(),
                },
            );
        }
        self.finished.set(true);
        let source_outcome = self.terminal_outcome.take();
        let outcome = if error.is_some() {
            outcome
        } else {
            source_outcome.unwrap_or(outcome)
        };
        self.finished_outcome.set(Some(outcome));
        if self
            .authority
            .borrow()
            .as_ref()
            .is_some_and(|authority| authority.check().is_err())
        {
            return;
        }
        if let Some(listener) = self.listener.borrow().as_ref() {
            listener.observe(&self.session_id, turn, SessionEvent::TurnFinished { outcome });
        }
    }
}

impl SessionObserver for ObservedTurn {
    fn observe(&self, session_id: &SessionId, turn_id: TurnId, event: SessionEvent) {
        if self
            .authority
            .borrow()
            .as_ref()
            .is_some_and(|authority| authority.check().is_err())
        {
            return;
        }
        self.last_turn.set(Some(turn_id));
        if let SessionEvent::TurnFinished { outcome } = event {
            self.terminal_outcome.set(Some(outcome));
            return;
        }
        if let Some(listener) = self.listener.borrow().as_ref() {
            listener.observe(session_id, turn_id, event);
        }
    }
}

struct TurnGuard {
    id: String,
    receipts: Rc<RefCell<Receipts>>,
    busy: Rc<Cell<bool>>,
    cancellation: CancellationHandle,
    observed: Rc<ObservedTurn>,
    complete: bool,
}

impl TurnGuard {
    fn finish(&mut self, disposition: Disposition, message: Option<String>) {
        self.receipts.borrow_mut().finish(&self.id, disposition, message);
        self.busy.set(false);
        self.complete = true;
    }
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        if !self.complete {
            self.cancellation.cancel();
            self.observed.finish(
                TurnPresentationOutcome::Interrupted,
                Some("prompt task dropped before its outcome was confirmed"),
            );
            self.finish(
                Disposition::Unknown,
                Some("prompt task dropped; effects may have occurred".to_owned()),
            );
        }
    }
}

struct ResponseSink {
    authority: Option<crate::worker_handoff::WorkerAuthority>,
    responses: Responses,
    permissions: Permissions,
    outbound: Arc<OutboundRequests>,
}

impl FrameSink for ResponseSink {
    fn send(&mut self, frame: &str) -> Result<(), String> {
        if let Some(authority) = &self.authority {
            authority.check().map_err(|error| error.to_string())?;
        }
        let value: serde_json::Value = serde_json::from_str(frame).map_err(|error| error.to_string())?;
        if let Some(method) = value.get("method").and_then(serde_json::Value::as_str) {
            if let Some(id) = value.get("id").and_then(serde_json::Value::as_u64) {
                if method == "session/request_permission" {
                    self.permissions
                        .lock()
                        .map_err(|_| "permission sink unavailable")?
                        .insert(PermissionRequestId::new(id));
                } else {
                    self.outbound.cancel(id);
                }
            }
        } else if let Some(id) = value.get("id").and_then(serde_json::Value::as_str) {
            let result = match value.get("error") {
                Some(error) => {
                    let code = error.get("code").and_then(serde_json::Value::as_i64);
                    let disposition = if code == Some(crate::jsonrpc::error_code::OUTCOME_UNKNOWN) {
                        Disposition::Unknown
                    } else {
                        Disposition::Rejected
                    };
                    let message = error
                        .get("message")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("session request failed");
                    Err(RequestFailure {
                        disposition,
                        message: message.to_owned(),
                    })
                }
                None => Ok(()),
            };
            self.responses
                .lock()
                .map_err(|_| "response sink unavailable")?
                .insert(id.to_owned(), result);
        }
        Ok(())
    }
}

/// Whether an embedded session asks its model for the quicker speed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FastModeChoice {
    /// The model's ordinary speed.
    #[default]
    Off,
    /// The quicker speed, which the model must offer.
    On,
}

impl FastModeChoice {
    /// Parses the ACP selector's exact boolean vocabulary.
    #[must_use]
    pub fn parse_config_value(raw: &str) -> Option<Self> {
        match raw {
            "true" => Some(Self::On),
            "false" => Some(Self::Off),
            _ => None,
        }
    }
}

/// How an embedder wants the session's model to run.
///
/// These belong to the host, not to the conversation: they are applied to the
/// live session only and never written to its durable state, so a host that
/// opens the session again supplies them again.
///
/// Leaving both at their defaults never consults the model catalog. Anything
/// else is checked against what the catalog knows about the model, read once
/// per session through the host when the host holds the credential. When the
/// catalog is unavailable only the model's intrinsic capabilities count, so an
/// unconfirmed effort or fast request is refused rather than sent unchecked; a
/// read that was cancelled refuses the session without remembering a verdict.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelPreferences {
    /// How hard the model should think.
    pub effort: ReasoningEffort,
    /// Whether to ask for the model's quicker speed.
    pub fast: FastModeChoice,
}

/// Why an embedder's model preferences cannot be honoured.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelPreferenceError {
    /// The model does not offer this reasoning effort.
    #[error("reasoning effort {effort} is not available for model {model}")]
    UnsupportedEffort {
        /// The model that was asked.
        model: ModelId,
        /// The effort it does not offer.
        effort: ReasoningEffort,
    },
    /// The model has no quicker speed to ask for.
    #[error("fast mode is not available for model {model}")]
    UnsupportedFastMode {
        /// The model that was asked.
        model: ModelId,
    },
    /// The catalog read was abandoned before it could vouch for the model.
    #[error("checking what model {model} offers was cancelled")]
    Cancelled {
        /// The model that was asked.
        model: ModelId,
    },
}

impl ModelPreferences {
    /// Whether nothing beyond the model's defaults was asked for.
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.effort.is_default() && self.fast == FastModeChoice::Off
    }

    /// Checks these preferences against what `model` is known to offer.
    ///
    /// # Errors
    /// Names the model and the preference it cannot serve.
    pub fn admit(&self, model: &ModelId, capabilities: &Capabilities) -> Result<(), ModelPreferenceError> {
        if !self.effort.is_default() && !capabilities.reasoning().allows(&self.effort) {
            return Err(ModelPreferenceError::UnsupportedEffort {
                model: model.clone(),
                effort: self.effort.clone(),
            });
        }
        if self.fast == FastModeChoice::On && !(capabilities.features().fast_mode || capabilities.intrinsic_fast()) {
            return Err(ModelPreferenceError::UnsupportedFastMode { model: model.clone() });
        }
        Ok(())
    }
}

struct JournalAttachmentGuard(Rc<Cell<bool>>);

impl Drop for JournalAttachmentGuard {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// A consumed session lending only its child host to one caller-owned turn.
///
/// Its runtime cannot be prompted, rebound, or cleared by a stale owner.
/// Drop is synchronous so cancellation and unwinding release parked responses.
pub struct ChildTurn<T> {
    runtime: SessionRuntime<T>,
    provider: Arc<crate::prompt::subagent_provider::AcpSubagentProvider>,
}
impl<T: HttpTransport + Clone + 'static> ChildTurn<T> {
    /// The production child provider for the unique owning turn.
    pub fn provider(&self) -> Arc<crate::prompt::subagent_provider::AcpSubagentProvider> {
        self.provider.clone()
    }
    /// Install the caller's child-event observer.
    pub async fn observe(&self, observer: Rc<dyn SessionObserver>) {
        self.runtime.observe(observer).await;
    }
    /// Stop child work and release parked client responses synchronously.
    pub fn cancel(&self) {
        self.runtime.cancellation.close();
    }
    /// Deliver an answer only to its currently pending permission identity.
    pub fn respond(&self, id: PermissionRequestId, choice: PermissionOption) -> bool {
        self.runtime
            .respond_permission(&format!("child-permission-{}", id.get()), id, choice)
            .disposition
            == Disposition::Accepted
    }
}
impl<T> Drop for ChildTurn<T> {
    fn drop(&mut self) {
        self.runtime.cancellation.close();
        self.provider.clear_turn();
    }
}

/// An independently owned session using the ACP production turn loop.
pub struct SessionRuntime<T> {
    state: Rc<futures_util::lock::Mutex<ServerState<T>>>,
    active: ActiveSessionState,
    // Effect guards can change before a refused attachment; they cannot prove ownership.
    confirmed_attachment: RefCell<Option<crate::worker_handoff::WorkerAuthority>>,
    backend: Rc<dyn SessionBackend<T>>,
    handler: Rc<dyn PromptHandler<T>>,
    receipts: Rc<RefCell<Receipts>>,
    busy: Rc<Cell<bool>>,
    closed: Rc<Cell<bool>>,
    responses: Responses,
    cancellation: CancellationHandle,
    observed: Rc<ObservedTurn>,
}

impl<T: HttpTransport + Clone + 'static> SessionRuntime<T> {
    /// Admits an anonymous, fully recorded read-only journal turn for this runtime.
    ///
    /// Requires a matching completed canonical baseline, confirmed current worker
    /// authority and an explicit current provider without credentials or a host
    /// binding. Stores a nonserializable grant consumed once by prompt handling;
    /// admission itself neither resumes work nor changes captured credentials.
    ///
    /// # Errors
    /// Refuses ambiguous or unsupported state and mismatches in the current
    /// claim, checkpoint, provider route, model or read-only policy.
    pub async fn admit_recorded_read_resume(
        &self,
    ) -> Result<(), trogonai_harness_agent::portable_journal::JournalError> {
        self.active.journal.invalidate_recorded_read();
        let readmission_generation = self.active.journal.recorded_read_generation.get();
        if self.closed.get() || self.busy.get() {
            return Err(JournalError::Invalid);
        }
        let generation = self.cancellation.generation.get();
        let confirmed = self
            .confirmed_attachment
            .borrow()
            .clone()
            .ok_or(JournalError::Invalid)?;
        let handles = self.state.lock().await.prompt_handles().ok_or(JournalError::Invalid)?;
        if !self.active.journal.same_instance(&handles.session.journal) {
            return Err(JournalError::Invalid);
        }
        let grant =
            crate::recorded_read_resume::RecordedReadReadmission::admit(&handles, confirmed, readmission_generation)
                .await?;
        if self.closed.get()
            || self.busy.get()
            || generation != self.cancellation.generation.get()
            || !grant.matches_journal(&self.active.journal)
            || self
                .confirmed_attachment
                .borrow()
                .as_ref()
                .is_none_or(|authority| !grant.matches_authority(authority))
        {
            return Err(JournalError::Invalid);
        }
        *self.active.journal.recorded_read_readmission.borrow_mut() = Some(grant);
        Ok(())
    }

    /// Initializes ACP's production session machinery without a byte transport.
    ///
    /// # Errors
    /// Returns initialization, credential, catalog, or durable-store failures.
    pub async fn open(
        state: ServerState<T>,
        backend: Rc<dyn SessionBackend<T>>,
        handler: Rc<dyn PromptHandler<T>>,
    ) -> Result<Self, String> {
        Self::open_initialized(state, backend, handler, None, None).await
    }

    /// Loads an existing session without starting or resuming a turn.
    pub async fn load_with_preferences(
        state: ServerState<T>,
        backend: Rc<dyn SessionBackend<T>>,
        handler: Rc<dyn PromptHandler<T>>,
        id: &SessionId,
        preferences: &ModelPreferences,
    ) -> Result<Self, String> {
        let runtime = Self::open_initialized(state, backend, handler, Some(id), None).await?;
        if let Err(error) = runtime.apply_preferences(preferences).await {
            runtime.close();
            return Err(error.to_string());
        }
        Ok(runtime)
    }

    async fn open_initialized(
        mut state: ServerState<T>,
        backend: Rc<dyn SessionBackend<T>>,
        handler: Rc<dyn PromptHandler<T>>,
        load: Option<&SessionId>,
        identity: Option<SessionId>,
    ) -> Result<Self, String> {
        let responses = Responses::default();
        let permissions = Permissions::default();
        state.writer = SharedWriter::new(Box::new(ResponseSink {
            authority: None,
            responses: Arc::clone(&responses),
            permissions: Arc::clone(&permissions),
            outbound: Arc::clone(&state.outbound),
        }));
        for (id, method, params) in [
            ("embed-initialize", "initialize", params::initialize()),
            match load {
                Some(id) => ("embed-load", "session/load", params::load(id.as_str())),
                None => ("embed-open", "session/new", params::open()),
            },
        ] {
            let message = Message {
                id: Some(RequestId::Text(id.to_owned())),
                method: method.to_owned(),
                params: Some(params),
                ..Message::default()
            };
            if let Some(identity) = identity.as_ref().filter(|_| method == "session/new") {
                backend
                    .open_claimed_session(&mut state, &message, identity)
                    .await
                    .map_err(|error| error.to_string())?;
            } else {
                dispatch(&mut state, &message, &backend, &handler)
                    .await
                    .map_err(|error| error.to_string())?;
            }
            responses
                .lock()
                .map_err(|_| "response sink unavailable")?
                .remove(id)
                .ok_or("session request returned no result")??;
        }
        let active = state.active_session.take().ok_or("session was not opened")?;
        if identity.as_ref().is_some_and(|identity| active.session_id != *identity) {
            return Err("claimed backend opened a different canonical session".to_owned());
        }
        state.active_session = Some(active.clone());
        Ok(Self::from_open_state(
            state,
            active,
            backend,
            handler,
            responses,
            permissions,
        ))
    }

    /// Opens a fresh canonical runtime under an already confirmed host claim.
    /// History is restored from claimed journal storage, never an old guest heap.
    pub async fn open_for_claim(
        state: ServerState<T>,
        backend: Rc<dyn SessionBackend<T>>,
        handler: Rc<dyn PromptHandler<T>>,
        preferences: &ModelPreferences,
        identity: SessionId,
        store: Arc<dyn trogonai_harness_host::handoff::HandoffStore>,
        claim: trogonai_harness_host::handoff::WorkerClaim,
    ) -> Result<Self, String> {
        store.check(&claim).map_err(|error| error.to_string())?;
        let runtime = Self::open_initialized(state, backend, handler, None, Some(identity)).await?;
        runtime
            .apply_preferences(preferences)
            .await
            .map_err(|error| error.to_string())?;
        let loaded_canonical = runtime
            .active
            .wasm
            .borrow()
            .as_ref()
            .is_some_and(|session| session.revision.is_some());
        if loaded_canonical {
            let authority = crate::worker_handoff::WorkerAuthority::new(store, claim.clone())
                .map_err(|_| trogonai_harness_host::journal::JournalStoreError::Fenced.to_string())?;
            runtime.bind_worker(authority.clone()).await;
            let restored = runtime
                .active
                .restore_journal(Arc::new(authority.clone()), claim.journal_id().clone())
                .await
                .map_err(|error| error.to_string())?;
            runtime
                .restore_journal_receipts(&restored)
                .map_err(|error| error.to_string())?;
            authority
                .check()
                .map_err(|_| trogonai_harness_host::journal::JournalStoreError::Fenced.to_string())?;
            runtime.confirmed_attachment.replace(Some(authority));
        } else {
            runtime
                .attach_confirmed_worker(store, claim)
                .await
                .map_err(|error| error.to_string())?;
        }
        Ok(runtime)
    }

    /// Binds a fresh session to current claimed storage and all existing effect guards.
    pub async fn attach_confirmed_worker(
        &self,
        store: Arc<dyn trogonai_harness_host::handoff::HandoffStore>,
        claim: trogonai_harness_host::handoff::WorkerClaim,
    ) -> Result<(), trogonai_harness_agent::portable_journal::JournalError> {
        self.active.journal.invalidate_recorded_read();
        let authority = crate::worker_handoff::WorkerAuthority::new(store, claim.clone())
            .map_err(|_| trogonai_harness_host::journal::JournalStoreError::Fenced)?;
        self.bind_worker(authority.clone()).await;
        self.attach_journal(Arc::new(authority.clone()), claim.journal_id().clone())
            .await?;
        authority
            .check()
            .map_err(|_| trogonai_harness_host::journal::JournalStoreError::Fenced)?;
        self.confirmed_attachment.replace(Some(authority));
        Ok(())
    }

    /// Applies confirmed yielded completions through this owner before explicit continuation.
    /// Uncertain calls remain recovery inputs and never authorize a repeat dispatch.
    pub async fn activate_yielded(
        &self,
        request_id: &str,
    ) -> Result<(CommandResult, Option<TurnTask>), trogonai_harness_agent::portable_journal::JournalError> {
        if self.closed.get() || self.busy.replace(true) {
            return Err(JournalError::Invalid);
        }
        let admission = JournalAttachmentGuard(Rc::clone(&self.busy));
        self.active.journal.apply_yielded_results().await?;
        drop(admission);
        Ok(self.resume(request_id).await)
    }

    /// Whether explicit cancellation or resource closure has stopped this runtime.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancellation.token.is_cancelled()
    }

    /// Whether an actual client permission response still belongs to this session.
    #[must_use]
    pub fn has_pending_permission(&self) -> bool {
        !lock_permissions(&self.cancellation.permissions).is_empty()
    }

    /// Opens a session that runs its model the way the embedder asked.
    ///
    /// # Errors
    /// Returns everything [`Self::open`] does, and the preference the model
    /// cannot serve; a refused session is closed before it can take a prompt.
    pub async fn open_with_preferences(
        state: ServerState<T>,
        backend: Rc<dyn SessionBackend<T>>,
        handler: Rc<dyn PromptHandler<T>>,
        preferences: &ModelPreferences,
    ) -> Result<Self, String> {
        let runtime = Self::open(state, backend, handler).await?;
        if let Err(error) = runtime.apply_preferences(preferences).await {
            runtime.close();
            return Err(error.to_string());
        }
        Ok(runtime)
    }

    async fn apply_preferences(&self, preferences: &ModelPreferences) -> Result<(), ModelPreferenceError> {
        if preferences.is_default() {
            return Ok(());
        }
        let model = self.active.settings().model.clone();
        let capabilities = {
            let state = self.state.lock().await;
            match state.cfg.model_catalog.clone() {
                Some(source) => {
                    let loader = CatalogLoader::new(source.as_ref());
                    let request = CatalogRequest {
                        access: CatalogAccess::HostManaged,
                        endpoint: &state.cfg.gateway_models_path,
                        view: CatalogView::Full,
                    };
                    let mut resolver = std::mem::take(&mut state.connection.borrow_mut().capability_resolver);
                    let looked_up = resolver
                        .lookup(&loader, &request, state.host.clock.as_ref(), &model)
                        .await;
                    state.connection.borrow_mut().capability_resolver = resolver;
                    looked_up.map_err(|_| ModelPreferenceError::Cancelled { model: model.clone() })?
                }
                None => state.connection.borrow().capability_resolver.available(&model),
            }
        };
        preferences.admit(&model, &capabilities)?;
        let mut settings = self.active.settings_mut();
        settings.effort = preferences.effort.clone();
        settings.fast_mode = preferences.fast == FastModeChoice::On;
        Ok(())
    }

    fn from_open_state(
        mut state: ServerState<T>,
        active: ActiveSessionState,
        backend: Rc<dyn SessionBackend<T>>,
        handler: Rc<dyn PromptHandler<T>>,
        responses: Responses,
        permissions: Permissions,
    ) -> Self {
        let closed = Rc::new(Cell::new(false));
        let cancellation = CancellationHandle {
            token: active.cancel_token.clone(),
            outbound: Arc::clone(&state.outbound),
            legacy_urls: Rc::clone(&state.legacy_urls),
            permissions,
            closed: Rc::clone(&closed),
            generation: Rc::default(),
            readmission_generation: Rc::downgrade(&active.journal.recorded_read_generation),
            readmission: Rc::downgrade(&active.journal.recorded_read_readmission),
        };
        let observed = Rc::new(ObservedTurn {
            session_id: active.session_id.clone(),
            listener: RefCell::new(None),
            last_turn: Cell::new(None),
            terminal_outcome: Cell::new(None),
            finished_outcome: Cell::new(None),
            finished: Cell::new(false),
            tracer: Arc::clone(&state.host.tracer),
            authority: RefCell::new(None),
        });
        state.observation = Some(observed.clone());
        Self {
            state: Rc::new(futures_util::lock::Mutex::new(state)),
            active,
            confirmed_attachment: RefCell::default(),
            backend,
            handler,
            receipts: Rc::default(),
            busy: Rc::default(),
            closed,
            responses,
            cancellation,
            observed,
        }
    }

    pub(crate) async fn worker_clock(
        &self,
    ) -> (
        Arc<dyn trogonai_harness_host::clock::Clock>,
        Arc<dyn trogonai_harness_host::clock::Timer>,
    ) {
        let state = self.state.lock().await;
        (state.host.clock.clone(), state.host.timer.clone())
    }

    pub(crate) async fn reuse_confirmed_worker(
        &self,
        authority: &crate::worker_handoff::WorkerAuthority,
    ) -> Result<bool, trogonai_harness_agent::portable_journal::JournalError> {
        if !self.active.journal.is_attached() {
            return Ok(false);
        }
        if self.closed.get() || !self.receipts.borrow().0.is_empty() || self.busy.replace(true) {
            return Err(JournalError::Invalid);
        }
        let _admission = JournalAttachmentGuard(Rc::clone(&self.busy));
        let _state = self.state.lock().await;
        let confirmed = self.confirmed_attachment.borrow();
        if !confirmed
            .as_ref()
            .is_some_and(|confirmed| confirmed.is(&authority.store, &authority.claim))
        {
            return Err(JournalError::Invalid);
        }
        let (store, claim) = self.active.journal.worker_authority().ok_or(JournalError::Invalid)?;
        if !authority.is(&store, &claim) {
            return Err(JournalError::Invalid);
        }
        self.active.journal.worker_check()?;
        Ok(true)
    }

    pub(crate) async fn bind_worker(&self, authority: crate::worker_handoff::WorkerAuthority) {
        *self.observed.authority.borrow_mut() = Some(authority.clone());
        let mut state = self.state.lock().await;
        self.active.journal.bind_worker(
            authority.clone(),
            trogonai_harness_host::claim_guard::ClaimWait {
                clock: state.host.clock.clone(),
                timer: state.host.timer.clone(),
                cancel: self.active.cancel_token.clone(),
            },
        );
        state.writer = SharedWriter::new(Box::new(ResponseSink {
            authority: Some(authority),
            responses: self.responses.clone(),
            permissions: self.cancellation.permissions.clone(),
            outbound: self.cancellation.outbound.clone(),
        }));
    }

    pub(crate) fn worker_result_reader(&self, id: String) -> impl Fn() -> CommandResult + 'static {
        let receipts = self.receipts.clone();
        move || {
            receipts
                .borrow()
                .0
                .get(&id)
                .map(|receipt| receipt.result.clone())
                .unwrap_or_else(|| rejected(&id, "missing worker receipt"))
        }
    }

    pub(crate) fn worker_failed_reader(&self) -> impl Fn() -> bool + 'static {
        let observed = self.observed.clone();
        move || observed.finished_outcome.get() == Some(TurnPresentationOutcome::Failed)
    }

    /// Attaches host-owned persistence to a fresh, idle session and restores its history.
    pub async fn attach_journal(
        &self,
        store: Arc<dyn trogonai_harness_host::journal::JournalStore>,
        id: trogonai_harness_host::journal::JournalId,
    ) -> Result<(), trogonai_harness_agent::portable_journal::JournalError> {
        self.active.journal.invalidate_recorded_read();
        if self.closed.get() || !self.receipts.borrow().0.is_empty() || self.busy.replace(true) {
            return Err(JournalError::Invalid);
        }
        let _admission = JournalAttachmentGuard(Rc::clone(&self.busy));
        let _state = self.state.lock().await;
        let state = self.active.attach_journal(store, id).await?;
        self.restore_journal_receipts(&state)
    }

    /// Attaches a host-authorized journal to the same loaded canonical session.
    /// Conflicting acknowledged history or checkpoints fail closed without work.
    pub async fn restore_journal(
        &self,
        store: Arc<dyn trogonai_harness_host::journal::JournalStore>,
        id: trogonai_harness_host::journal::JournalId,
    ) -> Result<(), trogonai_harness_agent::portable_journal::JournalError> {
        self.active.journal.invalidate_recorded_read();
        if self.closed.get() || !self.receipts.borrow().0.is_empty() || self.busy.replace(true) {
            return Err(JournalError::Invalid);
        }
        let _admission = JournalAttachmentGuard(Rc::clone(&self.busy));
        let server = self.state.lock().await;
        let restored = async {
            let restored = self.active.restore_journal(store, id).await?;
            let lagged = {
                let wasm = self.active.wasm.borrow();
                let canonical = &wasm.as_ref().ok_or(JournalError::Invalid)?.state;
                let mut usage = canonical.reply_usage.clone();
                for reply in restored.reply_usage().receipts() {
                    usage.record(reply.clone()).map_err(|_| JournalError::Invalid)?;
                }
                canonical.history.turns() != restored.history()
                    || canonical.history.context_start() != restored.context_history_start()
                    || usage != canonical.reply_usage
            };
            if lagged {
                let _write = self.active.log.lock().await;
                self.active
                    .history_turn_committer
                    .commit_context_history(&self.active, &server.host)
                    .await
                    .map_err(|_| JournalError::Store(trogonai_harness_host::journal::JournalStoreError::Unavailable))?;
            }
            self.restore_journal_receipts(&restored)
        }
        .await;
        if restored.is_err() {
            self.close();
        }
        restored
    }

    fn restore_journal_receipts(
        &self,
        state: &trogonai_harness_agent::portable_journal::JournalState,
    ) -> Result<(), trogonai_harness_agent::portable_journal::JournalError> {
        for input in state.inputs() {
            let (kind, id) = if let Some(id) = input.input.id.as_str().strip_prefix("prompt/") {
                ("prompt", id)
            } else if let Some(id) = input.input.id.as_str().strip_prefix("follow_up/") {
                ("follow_up", id)
            } else if let Some(id) = input.input.id.as_str().strip_prefix("steer/") {
                ("steer", id)
            } else {
                continue;
            };
            let fingerprint_input = if kind == "steer" {
                steer_fingerprint(&input.input.text, &[])
            } else {
                let blocks: serde_json::Value =
                    serde_json::from_str(&input.input.text).map_err(|_| JournalError::Invalid)?;
                persisted_fingerprint(&blocks)?
            };
            let _ = self.admit(id, kind, &fingerprint_input);
            self.receipts.borrow_mut().finish(id, Disposition::Accepted, None);
        }
        Ok(())
    }

    /// Reads acknowledged history, inputs, and ambiguous calls without effects.
    pub async fn journal_state(&self) -> Option<trogonai_harness_agent::portable_journal::JournalState> {
        self.active.journal.state().await
    }

    /// [`Self::journal_state`], keeping why the stored journal could not be confirmed.
    pub(crate) async fn confirmed_journal_state(
        &self,
    ) -> Result<
        trogonai_harness_agent::portable_journal::JournalState,
        trogonai_harness_agent::portable_journal::JournalError,
    > {
        self.active.journal.confirmed_state().await
    }

    /// Compacts the acknowledged journal prefix while retaining interrupted work.
    pub async fn snapshot_journal(&self) -> Result<(), trogonai_harness_agent::portable_journal::JournalError> {
        self.active.journal.snapshot().await
    }

    /// Durably queues a subsequent prompt without starting a turn.
    /// Prompt blocks, including inline images, must fit the journal's input bound.
    pub async fn follow_up(&self, request_id: &str, text: &str, images: &[PromptImage]) -> CommandResult {
        if let Err(result) = self.admit(request_id, "follow_up", &prompt_fingerprint(text, images)) {
            return result;
        }
        let result = async {
            if self.closed.get() {
                return Err(trogonai_harness_agent::portable_journal::JournalError::Poisoned);
            }
            self.active
                .journal
                .accept(trogonai_harness_agent::portable_journal::JournalInput {
                    id: trogonai_harness_agent::portable_journal::JournalInputId::new(format!(
                        "follow_up/{request_id}"
                    ))?,
                    operation: None,
                    kind: trogonai_harness_agent::portable_journal::InputKind::FollowUp,
                    text: serde_json::to_string(&crate::session_journal::prompt_blocks(text, images))
                        .map_err(|_| trogonai_harness_agent::portable_journal::JournalError::Invalid)?,
                })
                .await
        }
        .await;
        self.finish_journal_write(request_id, result)
    }

    /// Settles a journaled command's receipt. A write the store may have kept
    /// is unknown rather than rejected, so it is not sent again as if refused.
    fn finish_journal_write(&self, request_id: &str, result: Result<(), JournalError>) -> CommandResult {
        let disposition = match &result {
            Ok(()) => Disposition::Accepted,
            Err(error) if error.outcome_unknown() => Disposition::Unknown,
            Err(_) => Disposition::Rejected,
        };
        self.receipts.borrow_mut().finish(
            request_id,
            disposition,
            result.err().map(|error| format!("portable journal: {error}")),
        )
    }

    /// The durable session identity.
    #[must_use]
    pub fn id(&self) -> &SessionId {
        &self.active.session_id
    }

    /// Installs a source-data observer before any turn begins.
    pub async fn observe(&self, observer: Rc<dyn SessionObserver>) {
        *self.observed.listener.borrow_mut() = Some(observer);
    }

    /// Model identifier and provider label selected for the opening prompt.
    /// A closed session has no active route.
    #[must_use]
    pub fn opening_model(&self) -> Option<(String, String)> {
        if self.closed.get() {
            return None;
        }
        let settings = self.active.settings();
        Some((settings.model.as_str().to_owned(), settings.provider.label().to_owned()))
    }

    /// The directory this session keeps its files in, on a host that stores
    /// sessions on disk. It does not change for the life of the session.
    #[must_use]
    pub fn directory(&self) -> Option<std::path::PathBuf> {
        self.active.store.as_ref().map(|store| {
            trogonai_harness_session::layout::session_dir(store.root().display_root(), &self.active.session_id)
        })
    }

    /// Builds this session's turns from `policy` in place of the launch's
    /// prompt. Set it before the first prompt so every request carries it.
    pub fn use_prompt_policy(&self, policy: trogonai_harness_config::PromptPolicy) {
        *self.active.prompt_policy.borrow_mut() = Some(policy);
    }

    /// Lets `hook` see, and replace, every request this session's turns send
    /// to the model, in place of the launch's hook.
    pub fn use_model_call_hook(&self, hook: Arc<dyn trogonai_harness_agent::model_call_hook::ModelCallHook>) {
        *self.active.model_call_hook.borrow_mut() = Some(hook);
    }

    /// Makes no call to name this session, whatever the `session_titles`
    /// setting says. The session keeps the title taken from its first prompt.
    pub fn skip_title_call(&self) {
        self.active.title_call_off.set(true);
    }

    /// Returns cancellation capabilities without retaining the session runtime.
    #[must_use]
    pub fn cancellation_handle(&self) -> CancellationHandle {
        self.cancellation.clone()
    }

    fn admit<I: ReceiptInput + ?Sized>(&self, id: &str, kind: &str, input: &I) -> Result<OperationId, CommandResult> {
        if let Err(error) = self.active.journal.worker_check() {
            return Err(rejected(id, &error.to_string()));
        }
        let exhausted = {
            let receipts = self.receipts.borrow();
            receipts.0.len() >= MAX_COMMANDS && !receipts.0.contains_key(id)
        };
        if exhausted {
            self.cancellation.close();
        }
        self.receipts.borrow_mut().admit(id, kind, input)
    }

    /// Consume an idle session into one child-only turn binding.
    ///
    /// Parent history remains owned by the caller. Effective turn settings are
    /// captured before constructing the child context; durable rules are those
    /// restored with this exact session. No parent provider work is admitted.
    pub async fn into_child_turn(
        self,
        turn_id: TurnId,
        model: &ModelId,
        permission: trogonai_harness_contracts::PermissionMode,
        settings: &trogonai_harness_agent::prompt_queue::AgentTurnSettings,
        rules: &trogonai_harness_permissions::PermissionRuleSet,
        grants: &trogonai_harness_permissions::SessionGrants,
    ) -> Result<ChildTurn<T>, String> {
        if self.closed.get() || self.busy.replace(true) {
            return Err("child binding requires an open idle session".into());
        }
        let state = self.state.lock().await;
        let handles = state.prompt_handles().ok_or("child parent session is unavailable")?;
        let captured = {
            let mut effective = handles.session.settings_mut();
            effective.model = model.clone();
            effective.permission_mode = permission;
            effective.effort = settings.effort.clone();
            effective.fast_mode = settings.fast_mode;
            effective.service_tier.persisted = settings.service_tier;
            effective.max_tool_result_bytes = settings.result_limit;
            effective.first_call_tool_choice = settings.first_call_tool_choice.clone();
            effective.provider_routing = settings.routing.clone();
            effective.permission_rules = rules.clone();
            effective.session_grants = grants.clone();
            crate::prompt::context::CapturedTurnPolicy {
                mode: effective.mode.clone(),
                permission_mode: permission,
            }
        };
        if handles.subagent_provider.has_bound_turn() {
            return Err("child provider already has an owning turn".into());
        }
        {
            let mut connection = handles.connection.borrow_mut();
            connection.effort = settings.effort.clone();
            connection.fast_mode = settings.fast_mode;
        }
        let tools = crate::prompt::host_tools::ActiveToolSet::for_turn(&handles, Some(&handles.subagent_provider))
            .map_err(|error| error.to_string())?;
        let host = crate::prompt::subagent_host::try_install_subagent_host(&handles)
            .ok_or("child backend family was not admitted")?;
        let context = Rc::new(RefCell::new(
            crate::prompt::context::AcpContext::new(handles.clone(), captured)
                .with_active_tools(&tools)
                .with_turn(trogonai_harness_types::SourcedTurn::process(turn_id)),
        ));
        handles.subagent_provider.bind_turn(&context, &host);
        let provider = handles.subagent_provider.clone();
        drop(state);
        Ok(ChildTurn {
            runtime: self,
            provider,
        })
    }

    /// Admits a prompt once and returns ACP's turn future for the host to drive.
    pub async fn prompt(
        &self,
        request_id: &str,
        text: &str,
        images: &[PromptImage],
    ) -> (CommandResult, Option<TurnTask>) {
        self.submit_prompt(
            request_id,
            "prompt",
            &prompt_fingerprint(text, images),
            params::prompt(self.id().as_str(), crate::session_journal::prompt_blocks(text, images)),
        )
        .await
    }

    async fn submit_prompt<I: ReceiptInput + ?Sized>(
        &self,
        request_id: &str,
        kind: &str,
        fingerprint: &I,
        params: serde_json::Value,
    ) -> (CommandResult, Option<TurnTask>) {
        if let Err(result) = self.admit(request_id, kind, fingerprint) {
            return (result, None);
        }
        if self.closed.get() || self.busy.replace(true) {
            return (
                self.receipts.borrow_mut().finish(
                    request_id,
                    Disposition::Rejected,
                    Some("session is closed or a turn is active".to_owned()),
                ),
                None,
            );
        }
        self.observed.begin();
        let generation = self.cancellation.generation.get();
        let mut guard = TurnGuard {
            id: request_id.to_owned(),
            receipts: Rc::clone(&self.receipts),
            busy: Rc::clone(&self.busy),
            cancellation: self.cancellation.clone(),
            observed: Rc::clone(&self.observed),
            complete: false,
        };
        let mut state = self.state.lock().await;
        if self.closed.get() || generation != self.cancellation.generation.get() {
            self.observed.finish(TurnPresentationOutcome::Interrupted, None);
            guard.finish(
                Disposition::Rejected,
                Some("prompt cancelled before admission".to_owned()),
            );
            return (self.result(request_id), None);
        }
        let msg = Message {
            id: Some(RequestId::Text(request_id.to_owned())),
            method: "session/prompt".to_owned(),
            params: Some(params),
            ..Message::default()
        };
        let dispatched = dispatch(&mut state, &msg, &self.backend, &self.handler).await;
        if self.closed.get() || generation != self.cancellation.generation.get() {
            self.cancellation.cancel();
        }
        let active = state.active_prompt.take();
        let failure = dispatched
            .err()
            .map(|error| RequestFailure::rejected(error.to_string()))
            .or_else(|| self.responses.lock().ok()?.remove(request_id)?.err());
        let Some(active) = active else {
            let RequestFailure { disposition, message } =
                failure.unwrap_or_else(|| RequestFailure::rejected("prompt was not admitted"));
            self.observed.finish(TurnPresentationOutcome::Failed, Some(&message));
            guard.finish(disposition, Some(message));
            return (self.result(request_id), None);
        };
        drop(state);
        let state = Rc::clone(&self.state);
        let responses = Arc::clone(&self.responses);
        let id = request_id.to_owned();
        let task = Box::pin(async move {
            let outcome = active.future.await;
            let message = match &outcome {
                TerminalOutcome::RpcError(error) => Some(error.message.clone()),
                _ => None,
            };
            let terminal = match &outcome {
                TerminalOutcome::RpcError(_) => TurnPresentationOutcome::Failed,
                TerminalOutcome::StopReason(crate::wire::StopReason::Cancelled) => TurnPresentationOutcome::Interrupted,
                TerminalOutcome::StopReasonWithUsage(crate::wire::StopReason::Cancelled, _) => {
                    TurnPresentationOutcome::Interrupted
                }
                _ => TurnPresentationOutcome::Completed,
            };
            guard.observed.finish(terminal, message.as_deref());
            let _ = state
                .lock()
                .await
                .publish_prompt_outcome(active.id.as_ref(), &outcome, &active.lifecycle);
            lock_responses(&responses).remove(&id);
            guard.finish(
                if message.is_some() {
                    Disposition::Rejected
                } else {
                    Disposition::Accepted
                },
                message,
            );
        });
        (self.result(request_id), Some(task))
    }

    /// Explicitly resumes an interrupted turn without redispatching ambiguous calls.
    pub async fn resume(&self, request_id: &str) -> (CommandResult, Option<TurnTask>) {
        self.submit_prompt(request_id, "resume", "", params::resume(self.id().as_str()))
            .await
    }

    /// Resumes an interrupted turn for a host that holds none of the turn's
    /// earlier output, so a saved reply is sent as text again.
    pub async fn resume_in_fresh_host(&self, request_id: &str) -> (CommandResult, Option<TurnTask>) {
        self.submit_prompt(request_id, "resume", "", params::resume_fresh(self.id().as_str()))
            .await
    }

    /// Runs a retained pending prompt under the current session policy.
    pub async fn run_pending(
        &self,
        request_id: &str,
        input_id: &trogonai_harness_agent::portable_journal::JournalInputId,
    ) -> (CommandResult, Option<TurnTask>) {
        let state = self.active.journal.state().await;
        let Some(input) = state.as_ref().and_then(|state| {
            state.pending_inputs().find(|input| {
                input.input.id == *input_id
                    && input.input.kind == trogonai_harness_agent::portable_journal::InputKind::FollowUp
            })
        }) else {
            return (rejected(request_id, "no pending journal input"), None);
        };
        let Ok(blocks) = serde_json::from_str::<serde_json::Value>(&input.input.text) else {
            return (rejected(request_id, "invalid retained prompt"), None);
        };
        self.submit_prompt(
            request_id,
            "run_pending",
            input_id.as_str(),
            params::run_pending(self.id().as_str(), &blocks, input_id.as_str()),
        )
        .await
    }

    /// Explicitly reruns one ambiguous call through current typed admission.
    ///
    /// A call to a tool the embedding executes is refused unless that tool
    /// declares [`HostToolReplayPolicy::Idempotent`]; [`Self::resume`]
    /// answers such a call as possibly executed instead.
    ///
    /// [`HostToolReplayPolicy::Idempotent`]: trogonai_harness_contracts::HostToolReplayPolicy::Idempotent
    pub async fn rerun_tool(
        &self,
        request_id: &str,
        call_id: &trogonai_harness_types::ToolCallId,
    ) -> (CommandResult, Option<TurnTask>) {
        self.submit_prompt(
            request_id,
            "rerun_tool",
            call_id.as_str(),
            params::rerun_tool(self.id().as_str(), call_id.as_str()),
        )
        .await
    }

    /// Queues identified guidance at the same model boundary ACP uses.
    ///
    /// Steering carries no image channel: ACP's wire protocol admits only
    /// text for a steer, so a non-empty `images` is refused rather than
    /// silently dropped.
    pub fn steer(&self, request_id: &str, text: &str, images: &[SteerImageRef]) -> CommandResult {
        if self.active.journal.is_attached() {
            return rejected(request_id, "journaled steering requires steer_durable");
        }
        if !images.is_empty() {
            if let Err(result) = self.admit(request_id, "steer", &steer_fingerprint(text, images)) {
                return result;
            }
            return self.receipts.borrow_mut().finish(
                request_id,
                Disposition::Rejected,
                Some("steering carries no image channel".to_owned()),
            );
        }
        let id = match self.admit(request_id, "steer", &steer_fingerprint(text, images)) {
            Ok(id) => id,
            Err(result) => return result,
        };
        let accepted = !self.closed.get()
            && matches!(
                self.active.steering.admit(id.clone(), id, text.to_owned()),
                SteerAdmission::Queued { .. } | SteerAdmission::Replayed { .. }
            );
        self.receipts.borrow_mut().finish(
            request_id,
            if accepted {
                Disposition::Accepted
            } else {
                Disposition::Rejected
            },
            (!accepted).then(|| "no active turn accepts steering".to_owned()),
        )
    }

    /// Awaits durable steering acceptance before exposing its receipt.
    pub async fn steer_durable(&self, request_id: &str, text: &str, images: &[SteerImageRef]) -> CommandResult {
        if !self.active.journal.is_attached() {
            return self.steer(request_id, text, images);
        }
        let id = match self.admit(request_id, "steer", &steer_fingerprint(text, images)) {
            Ok(id) => id,
            Err(result) => return result,
        };
        let result = async {
            if self.closed.get() || !images.is_empty() || !self.active.steering.can_admit(&id, &id, text) {
                return Err(trogonai_harness_agent::portable_journal::JournalError::Invalid);
            }
            self.active
                .journal
                .accept(trogonai_harness_agent::portable_journal::JournalInput {
                    id: trogonai_harness_agent::portable_journal::JournalInputId::new(format!("steer/{request_id}"))?,
                    operation: Some(trogonai_harness_agent::portable_journal::JournalOperationId::new(
                        request_id,
                    )?),
                    kind: trogonai_harness_agent::portable_journal::InputKind::Steer,
                    text: text.to_owned(),
                })
                .await?;
            self.active.steering.admit(id.clone(), id, text.to_owned());
            Ok(())
        }
        .await;
        self.finish_journal_write(request_id, result)
    }

    /// Cancels the current turn and releases outstanding permission waits.
    pub async fn cancel(&self, request_id: &str) -> CommandResult {
        if let Err(result) = self.admit(request_id, "cancel", "") {
            return result;
        }
        self.cancellation.cancel();
        self.receipts
            .borrow_mut()
            .finish(request_id, Disposition::Accepted, None)
    }

    /// Answers one observed permission question using an idempotent command.
    pub fn respond_permission(
        &self,
        request_id: &str,
        permission_id: PermissionRequestId,
        choice: PermissionOption,
    ) -> CommandResult {
        let input = format!("{}:{}", permission_id.get(), choice.option_id());
        if let Err(result) = self.admit(request_id, "permission", input.as_str()) {
            return result;
        }
        let pending = !self.closed.get() && lock_permissions(&self.cancellation.permissions).remove(&permission_id);
        let delivered = pending
            && self.cancellation.outbound.deliver(
                permission_id.get(),
                Some(params::selected(choice.option_id())),
                None,
            );
        self.receipts.borrow_mut().finish(
            request_id,
            if delivered {
                Disposition::Accepted
            } else {
                Disposition::Rejected
            },
            (!delivered).then(|| "permission request is not pending in this session".to_owned()),
        )
    }

    /// Looks up a retained receipt without executing anything.
    #[must_use]
    pub fn result(&self, request_id: &str) -> CommandResult {
        self.receipts
            .borrow()
            .0
            .get(request_id)
            .map(|receipt| receipt.result.clone())
            .unwrap_or_else(|| CommandResult {
                request_id: request_id.to_owned(),
                disposition: Disposition::Unknown,
                message: None,
            })
    }

    /// Signals all ongoing work to stop when its owning resource disappears.
    pub fn close(&self) {
        self.active.journal.invalidate_recorded_read();
        self.cancellation.close();
    }
}

impl<T> Drop for SessionRuntime<T> {
    fn drop(&mut self) {
        self.cancellation.close();
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "embedding_journal_tests.rs"]
mod journal_tests;

#[cfg(test)]
#[path = "embedding_handoff_tests.rs"]
mod handoff_tests;

#[cfg(test)]
#[path = "embedding_steering_tests.rs"]
mod steering_tests;

#[cfg(test)]
#[path = "embedding_recovery_authority_tests.rs"]
mod recovery_authority_tests;

#[cfg(test)]
#[path = "embedding_fingerprint_tests.rs"]
mod fingerprint_tests;

#[cfg(test)]
mod child_turn_binding_tests;
