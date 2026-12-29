use crate::constants::{MAX_EMBEDDED_IMAGE_BYTES, MAX_EVENT_BYTES, MAX_EVENTS, MAX_SUBSCRIPTIONS};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
#[cfg(feature = "durable-worker")]
use std::sync::Arc;

use crate::embedding_journal as durable;
#[cfg(all(feature = "skills-embed", not(feature = "durable-worker")))]
#[path = "embedding_skills.rs"]
mod skills;
use std::task::{Poll, Waker};

use trogonai_harness_acp::embedding::{
    CancellationHandle, CommandResult, Disposition, PromptImage, SessionRuntime, SteerImageRef, TurnTask,
};
use trogonai_harness_acp::prompt::permission_option::PermissionOption;
use trogonai_harness_output::session_event::{
    EventEnvelope, EventJournal, EventSequence, PermissionRequestId, SessionEvent, SessionObserver, TextOrigin,
};
use trogonai_harness_types::lifecycle::{TurnPhase, TurnPresentationOutcome};
use trogonai_harness_types::result::ToolOutcomeKind;
use trogonai_harness_types::{ContentHash, SessionId, TokenCount, TurnId};
use wit_bindgen::rt::async_support::{StreamReader, spawn_local};

use super::bindings::exports::trogonstack::trogonai::agent as wit;
use super::bindings::trogonstack::trogonai::artifacts;
use super::{WasiHttpTransport, WasmSessionBackend, WitPromptHistoryHandler, WitSessionStore};

#[cfg(feature = "durable-worker")]
type JournalBinding = Arc<super::durable_store::BoundStore>;
#[cfg(feature = "durable-worker")]
type LiveRuntime = Rc<SessionRuntime<WasiHttpTransport>>;
#[cfg(not(feature = "durable-worker"))]
type LiveRuntime = SessionRuntime<WasiHttpTransport>;

struct Subscriber {
    abort: futures_util::future::AbortHandle,
    waker: Option<Waker>,
}

pub(super) struct Journal {
    events: RefCell<EventJournal>,
    bytes: Cell<usize>,
    exhausted: Cell<bool>,
    active: Cell<bool>,
    closed: Cell<bool>,
    cancellation: CancellationHandle,
    prompt_abort: RefCell<Option<futures_util::future::AbortHandle>>,
    next_subscriber: Cell<u64>,
    subscribers: RefCell<BTreeMap<u64, Subscriber>>,
}

impl Journal {
    #[cfg(feature = "durable-worker")]
    pub(super) fn is_closed(&self) -> bool {
        self.closed.get()
    }

    #[cfg(feature = "durable-worker")]
    pub(super) fn is_active(&self) -> bool {
        self.active.get()
    }

    pub(super) fn spawn(self: &Rc<Self>, task: TurnTask) {
        self.active.set(true);
        let (abort, registration) = futures_util::future::AbortHandle::new_pair();
        if self.closed.get() {
            abort.abort();
        }
        *self.prompt_abort.borrow_mut() = Some(abort);
        let completion = ActiveTurn(Rc::clone(self));
        spawn_local(async move {
            let _ = futures_util::future::Abortable::new(task, registration).await;
            drop(completion);
        });
    }

    fn wake(&self) {
        for subscriber in self.subscribers.borrow().values() {
            if let Some(waker) = &subscriber.waker {
                waker.wake_by_ref();
            }
        }
    }

    pub(super) fn close(&self) {
        self.closed.set(true);
        self.cancellation.close();
        if let Some(abort) = self.prompt_abort.borrow_mut().take() {
            abort.abort();
        }
        for subscriber in self.subscribers.borrow().values() {
            subscriber.abort.abort();
        }
        self.wake();
    }
}

struct Subscription {
    journal: Rc<Journal>,
    id: u64,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.journal.subscribers.borrow_mut().remove(&self.id);
    }
}

struct ActiveTurn(Rc<Journal>);

impl Drop for ActiveTurn {
    fn drop(&mut self) {
        self.0.active.set(false);
        self.0.prompt_abort.borrow_mut().take();
        self.0.wake();
    }
}

impl SessionObserver for Journal {
    fn observe(&self, _session: &SessionId, turn: TurnId, event: SessionEvent) {
        if self.exhausted.get() {
            return;
        }
        let size = serde_json::to_vec(&event).map_or(MAX_EVENT_BYTES, |bytes| bytes.len());
        let mut events = self.events.borrow_mut();
        if self.bytes.get().saturating_add(size) > MAX_EVENT_BYTES
            || events.events_after(None).map_or(MAX_EVENTS, |events| events.len()) >= MAX_EVENTS
        {
            self.exhausted.set(true);
            self.close();
            return;
        }
        self.bytes.set(self.bytes.get() + size);
        if events.append(turn, event).is_err() {
            self.exhausted.set(true);
            self.close();
        }
        self.wake();
    }
}

#[cfg(feature = "durable-worker")]
pub(super) enum Ownership {
    Unbound,
    Attaching,
    Attached(JournalBinding),
    Activated(JournalBinding, trogonai_harness_types::OperationId),
    Restored(JournalBinding),
    Suspended,
}

pub struct Session {
    #[cfg(feature = "durable-bound-worker")]
    profile: crate::host_provider::BoundRequestProfile,
    pub(super) runtime: LiveRuntime,
    pub(super) journal: Rc<Journal>,
    #[cfg(feature = "durable-worker")]
    pub(super) ownership: Rc<futures_util::lock::Mutex<Ownership>>,
    /// Image bytes resolved from artifact references this session has
    /// prompted with, shared with the [`WitSessionStore`] backing this
    /// session's commits so a turn's images are there to persist.
    pending_images: Rc<RefCell<BTreeMap<String, Vec<u8>>>>,
}

#[cfg(feature = "durable-worker")]
impl Session {
    async fn admit_turn(
        &self,
        ownership: &Ownership,
        request: &str,
        pending: Option<&trogonai_harness_agent::portable_journal::JournalInputId>,
    ) -> Result<(), String> {
        let binding = match ownership {
            Ownership::Unbound => return Ok(()),
            Ownership::Attaching | Ownership::Suspended => return Err("durable owner unavailable".into()),
            Ownership::Attached(binding) | Ownership::Restored(binding) | Ownership::Activated(binding, _) => binding,
        };
        if self.journal.is_closed()
            || self.runtime.is_cancelled()
            || trogonai_harness_types::OperationId::new(request).is_err()
        {
            return Err("closed session or invalid request".into());
        }
        if self.runtime.result(request).disposition != Disposition::Unknown {
            // The runtime compares the command fingerprint before returning any prior receipt.
            return binding
                .current(super::bindings::trogonstack::trogonai::durable_journal_v1::ClaimAccess::Execution)
                .await
                .map_err(|error| format!("durable owner refused: {error:?}"));
        }
        let state = self
            .runtime
            .journal_state()
            .await
            .ok_or("durable journal unavailable")?;
        if self.journal.is_active() || state.open_turn().is_some() {
            return Err("active or interrupted turn requires its worker".into());
        }
        if let Some(id) = pending
            && !state.pending_inputs().any(|item| {
                item.input.id == *id && item.input.kind == trogonai_harness_agent::portable_journal::InputKind::FollowUp
            })
        {
            return Err("no pending journal input".into());
        }
        drop(state);
        binding
            .begin()
            .await
            .map_err(|error| format!("durable owner start refused: {error:?}"))
    }

    pub(super) fn canonical_id(&self) -> &str {
        self.runtime.id().as_str()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.journal.close();
    }
}

impl wit::Guest for super::bindings::Component {
    type Session = Session;

    async fn open(configuration: Option<Vec<u8>>) -> Result<wit::Session, wit::SessionError> {
        open_session(configuration, None).await
    }

    async fn reopen(session_id: String, configuration: Option<Vec<u8>>) -> Result<wit::Session, wit::SessionError> {
        let id =
            SessionId::new(session_id).map_err(|_| wit::SessionError::Failed("invalid session identity".to_owned()))?;
        open_session(configuration, Some(id)).await
    }
}

async fn open_session(
    configuration: Option<Vec<u8>>,
    load: Option<SessionId>,
) -> Result<wit::Session, wit::SessionError> {
    let journal_store = match &load {
        Some(id) => Some(
            durable::WasmJournalStore::open(id)
                .await
                .map_err(|error| wit::SessionError::Failed(error.to_string()))?,
        ),
        None => None,
    };
    let value: serde_json::Value = configuration
        .as_deref()
        .map(serde_json::from_slice)
        .transpose()
        .map_err(|error| wit::SessionError::Failed(error.to_string()))?
        .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
    if value.get("credential").is_some() {
        return Err(wit::SessionError::Failed(
            "configuration cannot carry a credential".to_owned(),
        ));
    }
    let preferences = super::parse_model_preferences(configuration.as_deref())
        .map_err(|_| wit::SessionError::Failed("invalid model preferences".to_owned()))?;
    // Both checked here for their own errors; the runtime applies what they state.
    super::parse_permission_rules(&value)
        .map_err(|_| wit::SessionError::Failed("invalid permission rules".to_owned()))?;
    super::parse_permission_mode(&value)
        .map_err(|_| wit::SessionError::Failed("invalid permission mode".to_owned()))?;
    let mut component = super::create_runtime(configuration.clone())
        .await
        .map_err(|_| wit::SessionError::Failed("invalid configuration".to_owned()))?;
    let cfg = Rc::get_mut(&mut component.state.cfg)
        .ok_or_else(|| wit::SessionError::Failed("configuration is already shared".to_owned()))?;
    cfg.home_override = Some(PathBuf::from("/"));
    #[cfg(all(feature = "skills-embed", not(feature = "durable-worker")))]
    skills::install(&mut component.state)
        .await
        .map_err(wit::SessionError::Failed)?;
    let store = WitSessionStore::default();
    let pending_images = store.pending_images.clone();
    let backend = Rc::new(
        WasmSessionBackend::new(store)
            .with_subagent_backend_factory(Rc::new(crate::backend_family::WasmBackendFactory)),
    );
    let runtime = match &load {
        Some(id) => {
            SessionRuntime::load_with_preferences(
                component.state,
                backend,
                Rc::new(WitPromptHistoryHandler),
                id,
                &preferences,
            )
            .await
        }
        None => {
            SessionRuntime::open_with_preferences(
                component.state,
                backend,
                Rc::new(WitPromptHistoryHandler),
                &preferences,
            )
            .await
        }
    }
    .map_err(wit::SessionError::Failed)?;
    if let Some(store) = journal_store {
        runtime
            .restore_journal(store, durable::WasmJournalStore::id())
            .await
            .map_err(|error| wit::SessionError::Failed(error.to_string()))?;
    }
    let journal = Rc::new(Journal {
        events: RefCell::new(EventJournal::new(runtime.id().clone())),
        bytes: Cell::new(0),
        exhausted: Cell::new(false),
        active: Cell::new(false),
        closed: Cell::new(false),
        cancellation: runtime.cancellation_handle(),
        prompt_abort: RefCell::default(),
        next_subscriber: Cell::new(0),
        subscribers: RefCell::default(),
    });
    runtime.observe(journal.clone()).await;
    #[cfg(feature = "durable-worker")]
    let runtime = Rc::new(runtime);
    Ok(wit::Session::new(Session {
        #[cfg(feature = "durable-bound-worker")]
        profile: component.profile,
        runtime,
        journal,
        #[cfg(feature = "durable-worker")]
        ownership: Rc::new(futures_util::lock::Mutex::new(Ownership::Unbound)),
        pending_images,
    }))
}

impl Session {
    #[cfg(feature = "durable-worker")]
    pub(super) async fn open_bound(
        configuration: Option<Vec<u8>>,
        binding: JournalBinding,
    ) -> Result<Self, wit::SessionError> {
        let value: serde_json::Value = configuration
            .as_deref()
            .map(serde_json::from_slice)
            .transpose()
            .map_err(|error| wit::SessionError::Failed(error.to_string()))?
            .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
        if value.get("credential").is_some() {
            return Err(wit::SessionError::Failed(
                "configuration cannot carry a credential".to_owned(),
            ));
        }
        let preferences = super::parse_model_preferences(configuration.as_deref())
            .map_err(|_| wit::SessionError::Failed("invalid model preferences".to_owned()))?;
        // Both checked here for their own errors; the runtime applies what they state.
        super::parse_permission_rules(&value)
            .map_err(|_| wit::SessionError::Failed("invalid permission rules".to_owned()))?;
        super::parse_permission_mode(&value)
            .map_err(|_| wit::SessionError::Failed("invalid permission mode".to_owned()))?;
        let mut component = super::create_runtime(configuration.clone())
            .await
            .map_err(|_| wit::SessionError::Failed("invalid configuration".to_owned()))?;
        let cfg = Rc::get_mut(&mut component.state.cfg)
            .ok_or_else(|| wit::SessionError::Failed("configuration is already shared".to_owned()))?;
        cfg.home_override = Some(PathBuf::from("/"));
        let store = WitSessionStore::default();
        let pending_images = store.pending_images.clone();
        let backend = Rc::new(
            WasmSessionBackend::new(store)
                .with_subagent_backend_factory(Rc::new(crate::backend_family::WasmBackendFactory)),
        );
        let runtime = SessionRuntime::open_for_claim(
            component.state,
            backend,
            Rc::new(WitPromptHistoryHandler),
            &preferences,
            binding.session.clone(),
            binding.clone(),
            binding.claim.clone(),
        )
        .await
        .map_err(wit::SessionError::Failed)?;
        let journal = Rc::new(Journal {
            events: RefCell::new(EventJournal::new(runtime.id().clone())),
            bytes: Cell::new(0),
            exhausted: Cell::new(false),
            active: Cell::new(false),
            closed: Cell::new(false),
            cancellation: runtime.cancellation_handle(),
            prompt_abort: RefCell::default(),
            next_subscriber: Cell::new(0),
            subscribers: RefCell::default(),
        });
        runtime.observe(journal.clone()).await;
        #[cfg(feature = "durable-worker")]
        let runtime = Rc::new(runtime);
        Ok(Self {
            runtime,
            #[cfg(feature = "durable-bound-worker")]
            profile: component.profile,
            journal,
            ownership: Rc::new(futures_util::lock::Mutex::new(Ownership::Restored(binding))),
            pending_images,
        })
    }

    fn spawn_turn(&self, task: Option<TurnTask>) {
        if let Some(task) = task {
            self.journal.spawn(task);
        }
    }
}

impl wit::GuestSession for Session {
    fn id(&self) -> String {
        self.runtime.id().as_str().to_owned()
    }

    async fn attach_journal(&self) -> Result<(), wit::SessionError> {
        #[cfg(feature = "durable-worker")]
        let ownership = self.ownership.lock().await;
        #[cfg(feature = "durable-worker")]
        if !matches!(*ownership, Ownership::Unbound) {
            return Err(wit::SessionError::Failed("session already has a durable worker".into()));
        }
        let store = durable::WasmJournalStore::open(self.runtime.id())
            .await
            .map_err(|error| wit::SessionError::Failed(error.to_string()))?;
        self.runtime
            .attach_journal(store, durable::WasmJournalStore::id())
            .await
            .map_err(|error| wit::SessionError::Failed(error.to_string()))
    }

    async fn follow_up(&self, request_id: String, text: String, images: Vec<wit::EmbeddedImage>) -> wit::CommandResult {
        let images = match resolve_images(images, &self.pending_images).await {
            Ok(images) => images,
            Err(message) => return rejected(request_id, message),
        };
        command(self.runtime.follow_up(&request_id, &text, &images).await)
    }

    async fn pending_inputs(&self) -> Result<Vec<String>, wit::SessionError> {
        let state = self
            .runtime
            .journal_state()
            .await
            .ok_or_else(|| wit::SessionError::Failed("no attached journal".to_owned()))?;
        Ok(state
            .pending_inputs()
            .filter(|input| input.input.kind == trogonai_harness_agent::portable_journal::InputKind::FollowUp)
            .map(|input| input.input.id.as_str().to_owned())
            .collect())
    }

    async fn run_pending(&self, request_id: String, input_id: String) -> wit::CommandResult {
        let input = match trogonai_harness_agent::portable_journal::JournalInputId::new(input_id) {
            Ok(input) => input,
            Err(error) => return rejected(request_id, error.to_string()),
        };
        #[cfg(feature = "durable-worker")]
        let mut ownership = self.ownership.lock().await;
        #[cfg(feature = "durable-worker")]
        if let Err(message) = self.admit_turn(&ownership, &request_id, Some(&input)).await {
            return rejected(request_id, message);
        }
        let (result, task) = self.runtime.run_pending(&request_id, &input).await;
        #[cfg(feature = "durable-worker")]
        if task.is_some()
            && let Ownership::Restored(binding) = &*ownership
        {
            *ownership = Ownership::Attached(binding.clone());
        }
        self.spawn_turn(task);
        command(result)
    }

    async fn resume(&self, request_id: String) -> wit::CommandResult {
        #[cfg(feature = "durable-worker")]
        let ownership = self.ownership.lock().await;
        #[cfg(feature = "durable-worker")]
        if !matches!(*ownership, Ownership::Unbound) {
            return rejected(request_id, "use worker activation to resume a bound session".into());
        }
        let (result, task) = self.runtime.resume_in_fresh_host(&request_id).await;
        self.spawn_turn(task);
        command(result)
    }

    async fn snapshot_journal(&self) -> Result<(), wit::SessionError> {
        self.runtime
            .snapshot_journal()
            .await
            .map_err(|error| wit::SessionError::Failed(error.to_string()))
    }

    async fn prompt(&self, request_id: String, text: String, images: Vec<wit::EmbeddedImage>) -> wit::CommandResult {
        #[cfg(feature = "durable-bound-worker")]
        if self.profile.admit_prompt(&text, !images.is_empty()).is_err() {
            return rejected(request_id, "expected a single managed text prompt".into());
        }
        let images = match resolve_images(images, &self.pending_images).await {
            Ok(images) => images,
            Err(message) => return rejected(request_id, message),
        };
        #[cfg(feature = "durable-worker")]
        let mut ownership = self.ownership.lock().await;
        #[cfg(feature = "durable-worker")]
        if let Err(message) = self.admit_turn(&ownership, &request_id, None).await {
            return rejected(request_id, message);
        }
        let (result, task) = self.runtime.prompt(&request_id, &text, &images).await;
        #[cfg(feature = "durable-worker")]
        if task.is_some()
            && let Ownership::Restored(binding) = &*ownership
        {
            *ownership = Ownership::Attached(binding.clone());
        }
        self.spawn_turn(task);
        command(result)
    }

    async fn steer(&self, request_id: String, text: String, images: Vec<wit::ArtifactRef>) -> wit::CommandResult {
        command(
            self.runtime
                .steer_durable(&request_id, &text, &steer_refs(images))
                .await,
        )
    }

    async fn cancel(&self, request_id: String) -> wit::CommandResult {
        let result = command(self.runtime.cancel(&request_id).await);
        // The prompt task owns the in-flight host call. This export is a
        // different component task, so the token wake stays queued until this
        // task suspends. Yielding lets that task drop a still-pending host
        // call and finish its own cleanup before Accepted is visible.
        wit_bindgen::rt::async_support::yield_blocking();
        result
    }

    async fn respond_permission(
        &self,
        request_id: String,
        permission_id: u64,
        choice: wit::PermissionChoice,
    ) -> wit::CommandResult {
        let choice = match choice {
            wit::PermissionChoice::AllowOnce => PermissionOption::AllowOnce,
            wit::PermissionChoice::AllowAlways => PermissionOption::AllowAlways,
            wit::PermissionChoice::RejectOnce => PermissionOption::RejectOnce,
        };
        command(
            self.runtime
                .respond_permission(&request_id, PermissionRequestId::new(permission_id), choice),
        )
    }

    fn command_status(&self, request_id: String) -> wit::CommandResult {
        command(self.runtime.result(&request_id))
    }

    async fn events(&self, after_seq: Option<u64>) -> Result<StreamReader<wit::SessionEvent>, wit::SessionError> {
        if self.journal.exhausted.get() {
            self.runtime.close();
            return Err(wit::SessionError::RetentionLimit);
        }
        if self.journal.closed.get() {
            return Err(wit::SessionError::Closed);
        }
        self.journal
            .events
            .borrow()
            .events_after(after_seq.map(EventSequence::new))
            .map_err(|_| wit::SessionError::InvalidCursor)?;
        if self.journal.subscribers.borrow().len() >= MAX_SUBSCRIPTIONS {
            return Err(wit::SessionError::RetentionLimit);
        }
        let id = self
            .journal
            .next_subscriber
            .get()
            .checked_add(1)
            .ok_or(wit::SessionError::RetentionLimit)?;
        self.journal.next_subscriber.set(id);
        let (abort, registration) = futures_util::future::AbortHandle::new_pair();
        self.journal
            .subscribers
            .borrow_mut()
            .insert(id, Subscriber { abort, waker: None });
        let subscription = Subscription {
            journal: Rc::clone(&self.journal),
            id,
        };
        let (mut writer, reader) = super::bindings::event_stream();
        spawn_local(async move {
            let task = async {
                let mut cursor = after_seq.unwrap_or(0);
                loop {
                    let next = futures_util::future::poll_fn(|cx| {
                        let journal = &subscription.journal;
                        if let Some(subscriber) = journal.subscribers.borrow_mut().get_mut(&id) {
                            subscriber.waker = Some(cx.waker().clone());
                        }
                        if journal.closed.get() || journal.exhausted.get() {
                            return Poll::Ready(None);
                        }
                        let event = journal
                            .events
                            .borrow()
                            .events_after(Some(EventSequence::new(cursor)))
                            .ok()
                            .and_then(|events| events.first().cloned());
                        if event.is_some() || !journal.active.get() {
                            Poll::Ready(event)
                        } else {
                            Poll::Pending
                        }
                    })
                    .await;
                    let Some(next) = next else {
                        break;
                    };
                    cursor = next.seq.get();
                    if writer.write_one(envelope(next)).await.is_some() {
                        break;
                    }
                }
            };
            let _ = futures_util::future::Abortable::new(task, registration).await;
            drop(subscription);
        });
        Ok(reader)
    }
}

/// Why an embedded image's bytes were not trusted as what its transport
/// declared, bounded to a reason a caller can act on rather than a retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImageValidationError {
    Empty,
    TooLarge,
    UnsupportedMediaType,
    ContentMismatch,
    DigestMismatch,
}

impl ImageValidationError {
    fn guidance(self) -> &'static str {
        match self {
            Self::Empty => "the image has no bytes",
            Self::TooLarge => "the image exceeds the bounded embedded transport limit",
            Self::UnsupportedMediaType => "the image's media type is not one trogonai supports",
            Self::ContentMismatch => "the image's bytes are corrupt or do not match its declared media type",
            Self::DigestMismatch => "the image's bytes do not match its declared digest",
        }
    }
}

/// Validates an embedded image's bytes against what its transport declared,
/// returning the canonical media type trogonai trusts from here on.
fn validate_embedded_image(
    bytes: &[u8],
    declared_media_type: &str,
    declared_sha256: Option<&[u8]>,
) -> Result<String, ImageValidationError> {
    if bytes.is_empty() {
        return Err(ImageValidationError::Empty);
    }
    if bytes.len() > MAX_EMBEDDED_IMAGE_BYTES {
        return Err(ImageValidationError::TooLarge);
    }
    if !trogonai_harness_images::image_data::supported_media_type(declared_media_type) {
        return Err(ImageValidationError::UnsupportedMediaType);
    }
    let detected = trogonai_harness_images::image_data::detect_media_type_from_bytes(bytes)
        .ok_or(ImageValidationError::ContentMismatch)?;
    if detected != declared_media_type {
        return Err(ImageValidationError::ContentMismatch);
    }
    if let Some(expected) = declared_sha256
        && ContentHash::of(bytes).as_bytes().as_slice() != expected
    {
        return Err(ImageValidationError::DigestMismatch);
    }
    Ok(detected.to_owned())
}

/// Reads one artifact-ref's bytes back through the host's artifact scope,
/// following the chunked `read` loop `trogonai-harness-term`'s image attachments use, then
/// validates them the same way every other embedded image is validated.
///
/// The bytes are also deposited into `pending_images`, keyed by the
/// artifact's own digest, so the [`WitSessionStore`] backing this session
/// can find them by the same digest once the resulting `ImageAttachment`
/// reaches a committed turn.
async fn resolve_artifact_image(
    reference: artifacts::ArtifactRef,
    pending_images: &Rc<RefCell<BTreeMap<String, Vec<u8>>>>,
) -> Result<PromptImage, String> {
    let scope = artifacts::current_scope()
        .await
        .map_err(|_| "the image artifact scope is unavailable".to_owned())?;
    let artifact = scope
        .open(reference.clone())
        .await
        .map_err(|_| "the image artifact could not be found".to_owned())?;
    let mut bytes = Vec::new();
    let mut offset = 0_u64;
    loop {
        let chunk = artifact
            .read(offset, 64 * 1024)
            .await
            .map_err(|_| "the image artifact could not be read".to_owned())?;
        bytes.extend_from_slice(&chunk.bytes);
        offset = chunk.next_offset;
        if chunk.end {
            break;
        }
    }
    let media_type = validate_embedded_image(&bytes, &reference.media_type, Some(&reference.sha256))
        .map_err(|error| error.guidance().to_owned())?;
    let sha256_hex = trogonai_harness_types::hex::encode(&reference.sha256);
    pending_images.borrow_mut().insert(sha256_hex, bytes.clone());
    Ok(PromptImage { bytes, media_type })
}

/// Validates bounded inline bytes handed over directly, with no artifact
/// scope to open: the host-owned blob transport's only alternative.
///
/// The bytes are deposited into `pending_images` keyed by their own freshly
/// computed digest, the same way [`resolve_artifact_image`] keys by the
/// artifact's declared one, so a durable commit finds either kind of image
/// by the digest its `ImageAttachment` carries.
fn resolve_inline_image(
    inline: wit::InlineImage,
    pending_images: &Rc<RefCell<BTreeMap<String, Vec<u8>>>>,
) -> Result<PromptImage, String> {
    let media_type = validate_embedded_image(&inline.bytes, &inline.media_type, None)
        .map_err(|error| error.guidance().to_owned())?;
    let sha256_hex = ContentHash::of(&inline.bytes).to_string();
    pending_images.borrow_mut().insert(sha256_hex, inline.bytes.clone());
    Ok(PromptImage {
        bytes: inline.bytes,
        media_type,
    })
}

async fn resolve_image(
    image: wit::EmbeddedImage,
    pending_images: &Rc<RefCell<BTreeMap<String, Vec<u8>>>>,
) -> Result<PromptImage, String> {
    match image {
        wit::EmbeddedImage::Artifact(reference) => resolve_artifact_image(reference, pending_images).await,
        wit::EmbeddedImage::Inline(inline) => resolve_inline_image(inline, pending_images),
    }
}

async fn resolve_images(
    images: Vec<wit::EmbeddedImage>,
    pending_images: &Rc<RefCell<BTreeMap<String, Vec<u8>>>>,
) -> Result<Vec<PromptImage>, String> {
    let mut resolved = Vec::with_capacity(images.len());
    for image in images {
        resolved.push(resolve_image(image, pending_images).await?);
    }
    Ok(resolved)
}

fn steer_refs(images: Vec<artifacts::ArtifactRef>) -> Vec<SteerImageRef> {
    images
        .into_iter()
        .map(|reference| SteerImageRef {
            sha256_hex: trogonai_harness_types::hex::encode(&reference.sha256),
            media_type: reference.media_type,
            byte_length: reference.byte_length,
        })
        .collect()
}

fn rejected(request_id: String, message: String) -> wit::CommandResult {
    wit::CommandResult {
        request_id,
        disposition: wit::Disposition::Rejected,
        message: Some(message),
    }
}

pub(super) fn command(result: CommandResult) -> wit::CommandResult {
    wit::CommandResult {
        request_id: result.request_id,
        disposition: match result.disposition {
            Disposition::Accepted => wit::Disposition::Accepted,
            Disposition::Rejected => wit::Disposition::Rejected,
            Disposition::Pending => wit::Disposition::Pending,
            Disposition::Unknown => wit::Disposition::Unknown,
        },
        message: result.message,
    }
}

fn envelope(value: EventEnvelope) -> wit::SessionEvent {
    wit::SessionEvent {
        protocol_version: value.protocol_version,
        seq: value.seq.get(),
        session_id: value.session_id.as_str().to_owned(),
        turn_id: value.turn_id.get(),
        event: observation(value.event),
    }
}

fn observation(value: SessionEvent) -> wit::Observation {
    match value {
        SessionEvent::TextChunk { origin, text } => wit::Observation::TextChunk(wit::TextChunk {
            origin: match origin {
                TextOrigin::Assistant => wit::TextOrigin::Assistant,
                TextOrigin::Operational => wit::TextOrigin::Operational,
            },
            text,
        }),
        SessionEvent::ReasoningChunk { text } => wit::Observation::ReasoningChunk(text),
        SessionEvent::ToolStarted {
            call_id,
            tool_name,
            arguments_json,
        } => wit::Observation::ToolStarted(wit::ToolStarted {
            call_id: call_id.as_str().to_owned(),
            tool_name: tool_name.as_str().to_owned(),
            arguments_json,
        }),
        SessionEvent::ToolOutput { call_id, text } => wit::Observation::ToolOutput(wit::ToolOutput {
            call_id: call_id.map(|id| id.as_str().to_owned()),
            text,
        }),
        SessionEvent::ToolFinished {
            call_id,
            outcome,
            result,
        } => wit::Observation::ToolFinished(wit::ToolFinished {
            call_id: call_id.as_str().to_owned(),
            outcome: match outcome {
                ToolOutcomeKind::Completed => wit::ToolOutcome::Completed,
                ToolOutcomeKind::Denied => wit::ToolOutcome::Denied,
                ToolOutcomeKind::Cancelled => wit::ToolOutcome::Cancelled,
                ToolOutcomeKind::Failed => wit::ToolOutcome::Failed,
                ToolOutcomeKind::Deferred => wit::ToolOutcome::Deferred,
                ToolOutcomeKind::Unknown => wit::ToolOutcome::Unknown,
            },
            result,
        }),
        SessionEvent::PermissionRequested {
            request_id,
            call_id,
            tool_name,
            arguments_json,
            command,
            repository_git_programs,
            repository_git_programs_incomplete,
        } => wit::Observation::PermissionRequested(wit::PermissionRequested {
            request_id: request_id.get(),
            call_id: call_id.as_str().to_owned(),
            tool_name: tool_name.as_str().to_owned(),
            arguments_json,
            command,
            repository_git_programs,
            repository_git_programs_incomplete,
        }),
        SessionEvent::TokenUsage { tokens } => wit::Observation::TokenUsage(wit::TokenUsage {
            input: token(tokens.input),
            output: token(tokens.output),
        }),
        SessionEvent::TurnPhase { step_id, phase } => wit::Observation::TurnPhase(wit::PhaseUpdate {
            step_id: step_id.get(),
            phase: match phase {
                TurnPhase::Thinking => wit::TurnPhase::Thinking,
                TurnPhase::Generating => wit::TurnPhase::Generating,
                TurnPhase::Running => wit::TurnPhase::Running,
                TurnPhase::WaitingForSubagent => wit::TurnPhase::WaitingForSubagent,
            },
        }),
        SessionEvent::Compaction {
            summary,
            removed_turn_count,
            compaction_count,
        } => wit::Observation::Compaction(wit::Compaction {
            summary,
            removed_turn_count,
            compaction_count,
        }),
        SessionEvent::TurnFinished { outcome } => wit::Observation::TurnFinished(match outcome {
            TurnPresentationOutcome::Completed => wit::TurnOutcome::Completed,
            TurnPresentationOutcome::Interrupted => wit::TurnOutcome::Interrupted,
            TurnPresentationOutcome::Failed => wit::TurnOutcome::Failed,
            TurnPresentationOutcome::Paused => wit::TurnOutcome::Paused,
        }),
        SessionEvent::Error { message } => wit::Observation::Error(message),
    }
}

fn token(value: TokenCount) -> wit::TokenCount {
    match value {
        TokenCount::Estimated(value) => wit::TokenCount::Estimated(value),
        TokenCount::Exact(value) => wit::TokenCount::Exact(value),
    }
}

#[cfg(test)]
mod tests;
