//! Background session title generation around the first ACP prompt.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use futures_util::StreamExt;
use trogonai_harness_contracts::provider::{
    ProviderRequest, RequestOptions, StreamEvent, StreamProvider, ToolChoice, VerifiedImages,
};
use trogonai_harness_session::title_generation::{
    DEFAULT_TIMEOUT_MS, install_generated_title, prompt_excerpt, sanitize_generated_title,
};
use trogonai_harness_session::{DisplayMetadata, NativeWritableSession};
use trogonai_harness_types::{Message, ModelId, SessionId};

use crate::active_session::ActiveSessionState;
use crate::server::Connection;

mod constants;
use constants::{MAX_OUTPUT_TOKENS, TITLE_INSTRUCTIONS};

struct TitleTask {
    session_id: SessionId,
    worker: JoinHandle<Option<String>>,
}

/// A background title-generation attempt owned by the active session.
#[derive(Clone, Default)]
pub struct TitleTaskSlot {
    task: Rc<RefCell<Option<TitleTask>>>,
}

impl std::fmt::Debug for TitleTaskSlot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TitleTaskSlot")
            .field("running", &self.is_running())
            .finish()
    }
}

impl TitleTaskSlot {
    /// No background title task is running.
    #[must_use]
    pub fn new() -> Self {
        Self {
            task: Rc::new(RefCell::new(None)),
        }
    }

    /// Whether a task is already in flight.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.task.borrow().is_some()
    }
}

/// Starts background title generation for a fresh persisted ACP session when
/// every gate is open.
///
/// The title model is the route's own, from [`trogonai_harness_gateway::title_model`]; a
/// configured provider has none and keeps the title taken from its first prompt. Provider and
/// spawn failures are intentionally silent so that locally derived title remains available.
pub fn maybe_start_acp_title_task(
    connection: &Connection,
    provider: Arc<dyn StreamProvider>,
    session: &ActiveSessionState,
    prompt_text: &str,
    recovery: bool,
) {
    if cfg!(test) || cfg!(target_arch = "wasm32") {
        return;
    }
    if !connection.session_titles || recovery || session.title_call_off.get() {
        return;
    }
    if session.title_task.is_running() {
        return;
    }
    let history = session.runtime.borrow().snapshot_history();
    if !history.is_empty() {
        return;
    }
    if !session.log.is_writable() {
        return;
    }
    let Some(excerpt) = prompt_excerpt(prompt_text) else {
        return;
    };
    let Some(model) =
        trogonai_harness_gateway::title_model(session.settings().provider).and_then(|model| ModelId::new(model).ok())
    else {
        return;
    };
    let task = spawn_title_task(provider, session.session_id.clone(), model, excerpt.to_owned());
    *session.title_task.task.borrow_mut() = task;
}

/// Joins a bounded title task and installs the generated title when one exists.
///
/// A result is discarded when the active writable changed or when the user replaced its
/// automatically derived title.
pub async fn complete_acp_title_task(session: &ActiveSessionState) {
    let Some(task) = session.title_task.task.borrow_mut().take() else {
        return;
    };
    let Ok(Some(title)) = task.worker.join() else {
        return;
    };
    let history = session.runtime.borrow().snapshot_history();
    let mut log = session.log.lock().await;
    let Some(writable) = log.as_mut() else {
        return;
    };
    if writable.active_id() != &task.session_id {
        return;
    }
    match writable {
        NativeWritableSession::Conversation(loaded) => {
            let _ = install_generated_title(loaded, &history, &title).await;
        }
        NativeWritableSession::EventLog(loaded) => {
            let derived = DisplayMetadata::derive_from_history(&history);
            let Ok(persisted) = DisplayMetadata::read_sidecar_or_fallback(loaded.store()).await else {
                return;
            };
            let Some(replacement) = generated_event_log_metadata(&persisted, &derived, title) else {
                return;
            };
            let _ = replacement.write_sidecar(loaded.store()).await;
        }
    }
}

fn generated_event_log_metadata(
    persisted: &DisplayMetadata,
    derived: &DisplayMetadata,
    title: String,
) -> Option<DisplayMetadata> {
    if persisted.is_present() && (!derived.is_present() || persisted.title() != derived.title()) {
        return None;
    }
    Some(DisplayMetadata::Present {
        title,
        preview: derived.preview().map(str::to_owned),
        origin_workspace_root: derived.origin_workspace_root().map(str::to_owned),
    })
}

fn spawn_title_task(
    provider: Arc<dyn StreamProvider>,
    session_id: SessionId,
    model: ModelId,
    excerpt: String,
) -> Option<TitleTask> {
    let worker = thread::Builder::new()
        .name("trogonai-acp-session-title".to_owned())
        .spawn(move || futures_executor::block_on(generate_title(provider.as_ref(), model, excerpt)))
        .ok()?;
    Some(TitleTask { session_id, worker })
}

async fn generate_title(provider: &dyn StreamProvider, model: ModelId, excerpt: String) -> Option<String> {
    let request = ProviderRequest {
        model,
        messages: vec![Message::system(TITLE_INSTRUCTIONS), Message::user(excerpt)],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::None,
        options: RequestOptions {
            max_output_tokens: Some(MAX_OUTPUT_TOKENS),
            deadline: Some(Duration::from_millis(u64::from(DEFAULT_TIMEOUT_MS))),
            ..RequestOptions::default()
        },
        images: VerifiedImages::none(),
    };
    let mut stream = provider.stream(request).await.ok()?;
    let mut content = String::new();
    while let Some(event) = stream.next().await {
        match event.ok()? {
            StreamEvent::Content(chunk) => content.push_str(&chunk),
            StreamEvent::Reasoning(_)
            | StreamEvent::ToolCallStarted { .. }
            | StreamEvent::ToolArguments { .. }
            | StreamEvent::Finished(_) => {}
        }
    }
    sanitize_generated_title(&content)
}

#[cfg(test)]
mod tests;
