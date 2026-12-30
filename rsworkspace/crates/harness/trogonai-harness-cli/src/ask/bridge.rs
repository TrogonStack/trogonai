//! Session, tool, image, and final-result composition for headless `trogonai-agent ask`.
//!
//! MCP browser, question, and input-response paths await their futures directly. The process entry
//! point already drives the enclosing turn future, so nesting another `futures_executor::block_on`
//! here would panic.

#![expect(
    dead_code,
    reason = "render_final_json_result and render_error_json_result are called \
              from runPromptInternal's equivalent, which ask/agent_deps.rs has not \
              landed yet; on_background_url_ready is called from \
              initializeSessionStores's subagent-host wiring, blocked in this file \
              on the ChildRunner/HostResolver routing named above; \
              capture_image_attachment and capture_image_attachments are called \
              from toolContext's image-attachment wiring, which is not written yet; \
              TerminalInputResponder and its constructor are called from \
              toolContext's equivalent, which is blocked on the same routing. \
              This stays true while any item here has no caller."
)]

mod constants;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::future::{self, Either};

use serde_json::{Map, Value};
use trogonai_harness_auth::credentials::source_label;
use trogonai_harness_auth::failure::FailureSnapshot;
use trogonai_harness_host::{Clock, DurableError, HostFailureError, HttpTransport, LeafName, StandardInput, Timer};
use trogonai_harness_images::budget::CaptureBudget;
use trogonai_harness_images::source::ImageReader;
use trogonai_harness_images::store::{SnapshotDirectory, SnapshotFailureError, create_temp_snapshot_dir};
use trogonai_harness_mcp::call_result::{InputOrigin, InputRequired};
use trogonai_harness_mcp::elicitation::Capabilities as McpElicitationCapabilities;
use trogonai_harness_mcp::elicitation_interaction::{
    self, Browser, BrowserError, Options as ElicitationOptions, QuestionError, Questioner,
};
use trogonai_harness_mcp::runtime::{InputResponder, RuntimeError};
use trogonai_harness_mcp::server_runtime::access_view::{RevokedTools, Viewer};
use trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime as McpRuntime;
use trogonai_harness_mcp::stdio::elapsed_millis;
use trogonai_harness_permissions::PermissionRuleSet;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_session::NativeWritableSession;
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::layout::{self, WorkspaceRoot};
use trogonai_harness_session::legacy_background_migration;
use trogonai_harness_session::log::SessionOpenError;
use trogonai_harness_session::log_markers::OpenMode as SessionOpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::resume::{LegacyImageRepair, NoImageRepair, SessionImageRepair};
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::runtime::{RestoredSession, SessionRuntime};
use trogonai_harness_session::start::start_writable_session;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::store_types::ResumeOptions;
use trogonai_harness_session::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_subagent::authority::{HostAuthority, HostResolveError, HostResolver};
use trogonai_harness_subagent::resume_admission::{ExternalPromptError, resume_for_external_prompt};
use trogonai_harness_subagent::tool_host::authority::{
    CapabilityPolicy, HostCapabilities, ModePolicy, capture_host_authority,
};
use trogonai_harness_tooling::Registry as ToolRegistry;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::id::ModelId;
use trogonai_harness_types::question::{QuestionBatchEntry, QuestionOption};
use trogonai_harness_types::recovery::{ModelRecoveryAction, RouteRecoveryKind, RouteRecoveryStatus};
use trogonai_harness_types::{ModeId, SessionId, ToolName};

use super::run::{
    AskContext, InitializeSessionStoresError, ONE_OFF_SESSION_NOT_RESUMABLE, PromptRunResult, ToolCallRecord,
};
use constants::{
    ABSENT_SESSION_DEFAULT_MODEL, ASK_ABANDONMENT_POLL_INTERVAL, HELD_COMMIT_WAIT, STDIN_READ_CHUNK_BYTES,
    TEMP_SNAPSHOT_PARENT_PATH,
};
use trogonai_harness_types::recovery::RouteRecoveryUnsafeReason;

/// Turns a person's typed answer to a terminal MCP question into the option label it selects.
///
/// A number in range picks that option by position; otherwise the trimmed
/// text is matched against the option labels verbatim; otherwise the trimmed
/// text is returned as a free-form answer.
pub(crate) fn map_terminal_answer(options: &[QuestionOption], line: &str) -> String {
    let trimmed = line.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
    if let Ok(ordinal) = trimmed.parse::<usize>()
        && ordinal > 0
        && ordinal <= options.len()
    {
        return options[ordinal - 1].label.clone();
    }
    for option in options {
        if option.label == trimmed {
            return option.label.clone();
        }
    }
    trimmed.to_string()
}

/// Reports that a background task's server is ready at a URL.
pub(crate) fn on_background_url_ready<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
    task_id: u64,
    url: &str,
) {
    let line = format!("[notice] task #{task_id} server ready at {url}\n");
    let _ = (ctx.deps.write_stderr)(&line);
}

/// The current time on the clock [`wait_for_ask_abandonment`] and [`AskContext::read_ask_terminal_line`] measure a deadline against.
pub(crate) fn ask_awake_millis(clock: &dyn Clock) -> i64 {
    elapsed_millis(clock)
}

/// Waits until `deadline_ms` passes, `lifecycle_cancel_flag` is set, or
/// `cancel_requested` reports true, whichever comes first.
pub(crate) async fn wait_for_ask_abandonment(
    deadline_ms: i64,
    lifecycle_cancel_flag: Option<&AtomicBool>,
    cancel_requested: impl Fn() -> bool,
    clock: &dyn Clock,
    timer: &dyn Timer,
) {
    loop {
        if ask_awake_millis(clock) >= deadline_ms {
            return;
        }
        if lifecycle_cancel_flag.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
            || cancel_requested()
        {
            return;
        }
        timer.sleep(ASK_ABANDONMENT_POLL_INTERVAL).await;
    }
}

/// Reads one line from standard input, or `None` once it ends or a read
/// fails.
///
/// Canonical terminal input delivers at most one newline-terminated line per read, so this interactive-only reader needs no persistent carry-over buffer.
#[expect(
    clippy::await_holding_refcell_ref,
    reason = "the borrow spans the read await because standard input has to stay \
              exclusively borrowed for the syscall's duration; this function's only \
              caller, read_ask_terminal_line, drives it as one leg of a single \
              future::select against wait_for_ask_abandonment, whose parameters \
              (a deadline, an optional flag, a cancel predicate, a clock and a \
              timer) carry no reference to this cell, so the other future alive \
              while the borrow is held cannot re-enter it; read_ask_terminal_line \
              itself is never awaited from two places at once, so no third future \
              exists that could hold a second borrow concurrently"
)]
pub(crate) async fn read_owned_stdin_line(stdin: &RefCell<Box<dyn StandardInput>>) -> Option<String> {
    let mut collected = Vec::new();
    let mut chunk = [0u8; STDIN_READ_CHUNK_BYTES];
    loop {
        let read = stdin.borrow_mut().read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        if let Some(newline_index) = chunk[..read].iter().position(|&byte| byte == b'\n') {
            collected.extend_from_slice(&chunk[..newline_index]);
            return Some(String::from_utf8_lossy(&collected).into_owned());
        }
        collected.extend_from_slice(&chunk[..read]);
    }
}

/// Renders one finished `trogonai-agent ask` invocation as the JSON object `--json` reports.
#[must_use]
pub(crate) fn render_final_json_result(result: &PromptRunResult) -> String {
    finish_json_line(final_json_object(result), false)
}

/// Renders the last line of an `--output-format stream-json` run: the same
/// object `--json` reports, tagged `"type":"result"` so a reader can tell it
/// from the observation envelopes before it.
#[must_use]
pub(crate) fn render_stream_result_line(result: &PromptRunResult) -> String {
    finish_json_line(final_json_object(result), true)
}

/// Renders a run that never produced a [`PromptRunResult`], ending with
/// `exit_code`, tagged as a stream result when `stream` is set.
#[must_use]
pub(crate) fn render_error_result(err_name: &str, stream: bool, exit_code: u8) -> String {
    finish_json_line(error_json_object(err_name, exit_code), stream)
}

fn finish_json_line(root: Map<String, Value>, stream: bool) -> String {
    let root = if stream {
        let mut tagged = Map::new();
        tagged.insert("type".to_string(), Value::from("result"));
        tagged.extend(root);
        tagged
    } else {
        root
    };
    let mut out = Value::Object(root).to_string();
    out.push('\n');
    out
}

fn final_json_object(result: &PromptRunResult) -> Map<String, Value> {
    let mut root = Map::new();
    root.insert("output".to_string(), Value::from(result.assistant_output.clone()));
    root.insert("final_output".to_string(), Value::from(result.final_output.clone()));
    root.insert("exit_code".to_string(), Value::from(result.exit_code));
    if let Some(status) = result.final_verification {
        root.insert("final_verification".into(), Value::from(status.label()));
    }
    root.insert("model".to_string(), Value::from(result.model.clone()));
    root.insert(
        "resolved_provider".to_string(),
        result
            .resolved_provider
            .as_ref()
            .map_or(Value::Null, |provider| Value::from(provider.as_str())),
    );
    root.insert("session_id".to_string(), Value::from(result.session_id.clone()));
    root.insert("steps".to_string(), Value::from(result.step_count as u64));
    root.insert(
        "tool_calls".to_string(),
        Value::Array(result.tool_calls.iter().map(tool_call_json).collect()),
    );
    root.insert("usage".to_string(), usage_json(result.usage));
    if let Some(counts) = &result.model_calls {
        root.insert("model_calls".to_string(), model_calls_json(counts));
    }
    root.insert(
        "loaded_files".to_string(),
        super::loaded_files::loaded_files_json(&result.loaded_files),
    );
    if let Some(error_code) = &result.error_code {
        root.insert("error".to_string(), Value::from(error_code.clone()));
    }
    if let Some(failure) = &result.auth_failure {
        root.insert("auth_failure".to_string(), failure_snapshot_json(failure));
    }
    if let Some(recovery) = &result.recovery {
        root.insert("recovery".to_string(), recovery_json(recovery, result.recovery_durable));
    }
    root
}

/// Renders a run that never produced a [`PromptRunResult`] at all.
#[must_use]
pub(crate) fn render_error_json_result(err_name: &str) -> String {
    finish_json_line(error_json_object(err_name, 1), false)
}

fn error_json_object(err_name: &str, exit_code: u8) -> Map<String, Value> {
    let mut root = Map::new();
    root.insert("output".to_string(), Value::from(""));
    root.insert("final_output".to_string(), Value::from(""));
    root.insert("exit_code".to_string(), Value::from(exit_code));
    root.insert("model".to_string(), Value::from(""));
    root.insert("resolved_provider".to_string(), Value::Null);
    root.insert("session_id".to_string(), Value::from(""));
    root.insert("steps".to_string(), Value::from(0));
    root.insert("tool_calls".to_string(), Value::Array(Vec::new()));
    root.insert(
        "usage".to_string(),
        usage_json(trogonai_harness_types::ProviderUsage::default()),
    );
    root.insert("error".to_string(), Value::from(err_name));
    root
}

/// The run's model calls: each call counted once however many requests its retries
/// took, so `total` is the number of times the model was asked, and `requests` what that
/// cost on the wire. `by_purpose` names only the purposes the run used.
fn model_calls_json(counts: &trogonai_harness_gateway::ModelCallCounts) -> Value {
    let by_purpose: Map<String, Value> = trogonai_harness_gateway::ModelPurpose::ALL
        .into_iter()
        .filter(|purpose| counts.get(*purpose) > 0)
        .map(|purpose| (purpose.label().to_string(), Value::from(counts.get(purpose))))
        .collect();
    let mut root = Map::new();
    root.insert("total".to_string(), Value::from(counts.total()));
    root.insert("requests".to_string(), Value::from(counts.requests()));
    root.insert("by_purpose".to_string(), Value::Object(by_purpose));
    Value::Object(root)
}

fn usage_json(usage: trogonai_harness_types::ProviderUsage) -> Value {
    let mut obj = Map::new();
    obj.insert("input_tokens".to_string(), Value::from(usage.input_tokens));
    obj.insert("output_tokens".to_string(), Value::from(usage.output_tokens));
    if let Some(tokens) = usage.cache_read_tokens {
        obj.insert("cache_read_tokens".to_string(), Value::from(tokens));
    }
    if let Some(tokens) = usage.cache_write_tokens {
        obj.insert("cache_write_tokens".to_string(), Value::from(tokens));
    }
    Value::Object(obj)
}

fn tool_call_json(tc: &ToolCallRecord) -> Value {
    let mut obj = Map::new();
    obj.insert("name".to_string(), Value::from(tc.name.clone()));
    obj.insert("status".to_string(), Value::from(tc.status.clone()));
    if let Some(action) = tc.action {
        obj.insert("action".to_string(), Value::from(action.as_str()));
    }
    if let Some(category) = tc.error_category {
        let mut error = Map::new();
        error.insert("category".to_string(), Value::from(category.label()));
        error.insert(
            "code".to_string(),
            Value::from(tc.error_code.as_deref().unwrap_or("tool_failed").to_owned()),
        );
        obj.insert("error".to_string(), Value::Object(error));
    }
    if let Some(json) = &tc.command_result_json {
        let embedded = serde_json::from_str(json).unwrap_or(Value::Null);
        obj.insert("command_result".to_string(), embedded);
    }
    if let Some(text) = &tc.ask_question_text {
        obj.insert("question".to_string(), Value::from(text.clone()));
    }
    if let Some(completion) = &tc.web_search_completion {
        let mut web_search = Map::new();
        web_search.insert("searches".to_string(), Value::from(completion.searches));
        web_search.insert(
            "duration_ms".to_string(),
            Value::from(completion.duration.as_millis() as u64),
        );
        obj.insert("web_search".to_string(), Value::Object(web_search));
    }
    if let Some(completion) = &tc.web_fetch_completion {
        let mut web_fetch = Map::new();
        web_fetch.insert("url".to_string(), Value::from(completion.url.as_str().to_string()));
        web_fetch.insert("bytes".to_string(), Value::from(completion.bytes));
        web_fetch.insert("status".to_string(), Value::from(completion.status.unwrap_or(0)));
        web_fetch.insert(
            "duration_ms".to_string(),
            Value::from(completion.duration.as_millis() as u64),
        );
        web_fetch.insert("cache_hit".to_string(), Value::from(completion.cache_hit));
        web_fetch.insert(
            "artifact".to_string(),
            serde_json::to_value(completion.artifact_state).unwrap_or(Value::Null),
        );
        obj.insert("web_fetch".to_string(), Value::Object(web_fetch));
    }
    Value::Object(obj)
}

fn failure_snapshot_json(failure: &FailureSnapshot) -> Value {
    let mut obj = Map::new();
    obj.insert("source".to_string(), Value::from(source_label(failure.source())));
    obj.insert("reason".to_string(), Value::from(failure.reason().label()));
    if let Some(status) = failure.http_status() {
        obj.insert("http_status".to_string(), Value::from(status.code()));
    }
    Value::Object(obj)
}

/// Renders the `recovery` block of [`render_final_json_result`].
fn recovery_json(recovery: &RouteRecoveryStatus, durable: bool) -> Value {
    let mut obj = Map::new();

    let state = if let RouteRecoveryKind::TerminalProviderError(paused) = &recovery.kind {
        if paused.action == Some(trogonai_harness_types::recovery::ModelRecoveryAction::Paused) {
            "paused"
        } else {
            "failed"
        }
    } else if recovery.is_recovered() {
        "recovered"
    } else {
        "active"
    };
    obj.insert("state".to_string(), Value::from(state));

    obj.insert("kind".to_string(), Value::from(recovery_kind_tag(recovery)));

    if let Some(cause) = recovery_cause(recovery) {
        obj.insert("cause".to_string(), serde_json::to_value(cause).unwrap_or(Value::Null));
    }
    if let Some(action) = recovery_action(recovery) {
        obj.insert(
            "action".to_string(),
            serde_json::to_value(action).unwrap_or(Value::Null),
        );
    }
    if recovery.required_action != trogonai_harness_types::recovery::ModelRecoveryRequiredAction::None {
        obj.insert(
            "required_action".to_string(),
            serde_json::to_value(recovery.required_action).unwrap_or(Value::Null),
        );
    }

    let (attempt, attempt_limit) = match recovery.reported_attempt() {
        Some(attempt) => (u64::from(attempt.number()), u64::from(attempt.limit())),
        None => (0, 0),
    };
    obj.insert("attempt".to_string(), Value::from(attempt));
    obj.insert("attempt_limit".to_string(), Value::from(attempt_limit));

    let delay_seconds = match &recovery.kind {
        RouteRecoveryKind::AutoRetry(progress) => progress.delay.as_secs(),
        _ => 0,
    };
    obj.insert("delay_seconds".to_string(), Value::from(delay_seconds));

    obj.insert("durable".to_string(), Value::from(durable));
    obj.insert("message".to_string(), Value::from(recovery.label()));

    Value::Object(obj)
}

fn recovery_kind_tag(recovery: &RouteRecoveryStatus) -> &'static str {
    match &recovery.kind {
        RouteRecoveryKind::AutoRetry(_) => "auto_retry",
        RouteRecoveryKind::AutoRecovered { .. } => "auto_recovered",
        RouteRecoveryKind::ManualRetryWithoutFast { .. } => "manual_retry_without_fast",
        RouteRecoveryKind::ManualRecoveredWithoutFast => "manual_recovered_without_fast",
        RouteRecoveryKind::TerminalProviderError(_) => "terminal_provider_error",
        RouteRecoveryKind::Unsafe { reason, .. } => match reason {
            RouteRecoveryUnsafeReason::AssistantOutput => "unsafe_assistant_output",
            RouteRecoveryUnsafeReason::ToolStart => "unsafe_tool_start",
        },
        RouteRecoveryKind::ContentFilter { .. } => "content_filter",
    }
}

fn recovery_cause(recovery: &RouteRecoveryStatus) -> Option<trogonai_harness_types::recovery::ModelRecoveryCause> {
    match &recovery.kind {
        RouteRecoveryKind::AutoRetry(progress) => Some(progress.cause),
        RouteRecoveryKind::TerminalProviderError(paused) => Some(paused.cause),
        _ => None,
    }
}

fn recovery_action(recovery: &RouteRecoveryStatus) -> Option<ModelRecoveryAction> {
    match &recovery.kind {
        RouteRecoveryKind::AutoRetry(progress) => Some(progress.action),
        RouteRecoveryKind::TerminalProviderError(paused) => paused.action,
        _ => None,
    }
}

/// Turns a refusal to open a session directory into the closest
/// [`SnapshotFailureError`] a caller further up already knows how to report.
fn session_open_error_to_snapshot_failure(error: SessionOpenError) -> SnapshotFailureError {
    match error {
        SessionOpenError::PathUnsafe => SnapshotFailureError::PathUnsafe,
        SessionOpenError::PermissionsUnsupported => {
            SnapshotFailureError::Host(HostFailureError::PermissionsUnsupported)
        }
        SessionOpenError::NotFound => SnapshotFailureError::NotFound,
        SessionOpenError::AlreadyExists => SnapshotFailureError::Host(HostFailureError::AlreadyExists),
        SessionOpenError::Host(failure) => SnapshotFailureError::from(failure),
    }
}

/// Turns a refusal to open or make a private subdirectory into the closest
/// [`SnapshotFailureError`] a caller further up already knows how to report.
fn durable_error_to_snapshot_failure(error: DurableError) -> SnapshotFailureError {
    match error {
        DurableError::PathUnsafe => SnapshotFailureError::PathUnsafe,
        DurableError::PermissionsUnsupported => SnapshotFailureError::Host(HostFailureError::PermissionsUnsupported),
        DurableError::AccessDenied => SnapshotFailureError::Host(HostFailureError::PermissionDenied),
        DurableError::NotWritten(failure) | DurableError::Indeterminate(failure) | DurableError::Host(failure) => {
            SnapshotFailureError::from(failure)
        }
    }
}

/// A [`MigrationSettings`] that always answers with the built-in default
/// model, standing in for `crate::session_seams::WorkspaceMigrationSettings`.
///
/// The real seam needs an already-open home directory to read a workspace's
/// merged settings from; `AskContext` has no handle for one yet, only
/// `RunDeps.home: PathBuf`, a bare path (see
/// [`AskContext::initialize_session_stores`]'s doc comment for the seam this
/// is standing in for and why). This always takes the same fallback branch
/// `WorkspaceMigrationSettings::for_workspace` itself takes when it cannot
/// resolve a workspace's config paths.
#[derive(Debug)]
struct AbsentMigrationSettings;

#[async_trait::async_trait]
impl MigrationSettings for AbsentMigrationSettings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences::new(const { ModelId::from_static(ABSENT_SESSION_DEFAULT_MODEL) })
    }
}

/// `runWithDeps` compares the error `runPromptInternal` raised against
/// `error.OneOffSessionNotResumable` to decide whether to explain that a
/// one-off child cannot take another prompt, and the `--json` path renders
/// `@errorName` into the `error` field for every other refusal. Neither
/// survives [`ExternalPromptError`]'s own `Display`, which is prose, so the
/// one name the caller tests for is reproduced here and everything else keeps
/// its prose, the same trade [`InitializeSessionStoresError`]'s own doc
/// comment records.
fn external_prompt_error_name(error: &ExternalPromptError) -> String {
    match error {
        ExternalPromptError::OneOffSessionNotResumable => ONE_OFF_SESSION_NOT_RESUMABLE.to_owned(),
        other => other.to_string(),
    }
}

impl<'ctx, T: HttpTransport + Clone + 'static> AskContext<'ctx, T> {
    /// Where an image submitted this turn gets its bytes written down.
    ///
    /// A durable session answers with its own `images` directory, opened (and made, if this is the first image of the session) under the sessions root.
    ///
    /// A private directory here is a capability rather than a path, so what is cached and
    /// returned is the capability itself, opened once and reopened by the leaf name recorded
    /// alongside it.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotFailureError::NotFound`] when there is neither a durable
    /// session nor a private directory to fall back to, and whatever the host
    /// or the store refused otherwise.
    pub(crate) async fn image_snapshot_storage_dir(&mut self) -> Result<SnapshotDirectory, SnapshotFailureError> {
        let session_id = self
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|writable| writable.active_id().clone());
        if let (Some(store), Some(session_id)) = (self.store.as_ref(), session_id) {
            let root = store.root();
            let sessions = root
                .require_writable()
                .map_err(session_open_error_to_snapshot_failure)?;
            let session_leaf = LeafName::new(session_id.as_str()).map_err(|_error| SnapshotFailureError::PathUnsafe)?;
            let session_dir = sessions
                .child(&session_leaf)
                .await
                .map_err(durable_error_to_snapshot_failure)?;

            let display_path =
                trogonai_harness_session::recover_copy::image_snapshot_storage_dir(root.display_root(), &session_id);
            let images_leaf_name = display_path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or(SnapshotFailureError::PathUnsafe)?;
            let images_leaf = LeafName::new(images_leaf_name).map_err(|_error| SnapshotFailureError::PathUnsafe)?;
            let images = session_dir
                .child(&images_leaf)
                .await
                .map_err(durable_error_to_snapshot_failure)?;

            return Ok(SnapshotDirectory::new(images.handle().clone(), display_path));
        }

        if let Some(cached_path) = self.image_snapshot_temp_dir.clone() {
            let parent = self
                .deps
                .image_snapshot_private_dir
                .as_ref()
                .ok_or(SnapshotFailureError::Host(HostFailureError::NotFound))?;
            let leaf_name = cached_path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or(SnapshotFailureError::PathUnsafe)?;
            let leaf = LeafName::new(leaf_name).map_err(|_error| SnapshotFailureError::PathUnsafe)?;
            let handle = parent
                .open_child_dir(&leaf)
                .await?
                .ok_or(SnapshotFailureError::NotFound)?;
            return Ok(SnapshotDirectory::new(handle, cached_path));
        }

        let parent = self
            .deps
            .image_snapshot_private_dir
            .as_ref()
            .ok_or(SnapshotFailureError::Host(HostFailureError::NotFound))?;
        let directory = create_temp_snapshot_dir(parent, TEMP_SNAPSHOT_PARENT_PATH, self.deps.entropy.as_ref()).await?;
        self.image_snapshot_temp_dir = Some(directory.path().to_path_buf());
        Ok(directory)
    }

    /// Snapshots one image submitted this turn into the run's snapshot
    /// directory, stoppable by this run's own cancellation.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotFailureError`] naming the one thing that stopped it,
    /// including a failure to resolve
    /// [`AskContext::image_snapshot_storage_dir`] itself.
    pub(crate) async fn capture_image_attachment(
        &mut self,
        attachment: &mut ImageAttachment,
    ) -> Result<(), SnapshotFailureError> {
        let snapshot_dir = self.image_snapshot_storage_dir().await?;
        let reader = ImageReader::new(self.files.clone());
        let budget = CaptureBudget::unbounded().cancelled_by(self.cancel.clone());
        snapshot_dir.capture(&reader, attachment, &budget).await
    }

    /// Snapshots every image submitted this turn, rolling the finished ones
    /// back if one fails.
    ///
    /// # Errors
    ///
    /// Returns whatever stopped the image that failed, after the snapshots
    /// taken before it have been let go of, or a failure to resolve
    /// [`AskContext::image_snapshot_storage_dir`] itself.
    pub(crate) async fn capture_image_attachments(
        &mut self,
        attachments: &mut [ImageAttachment],
    ) -> Result<(), SnapshotFailureError> {
        let snapshot_dir = self.image_snapshot_storage_dir().await?;
        let reader = ImageReader::new(self.files.clone());
        let budget = CaptureBudget::unbounded().cancelled_by(self.cancel.clone());
        snapshot_dir.capture_all(&reader, attachments, &budget).await
    }

    /// Reads one line typed in answer to a terminal MCP question, unless
    /// `deadline_ms` passes or this run is cancelled from either
    /// `lifecycle_cancel_flag` or its own cancellation flag first.
    pub(crate) async fn read_ask_terminal_line(
        &self,
        deadline_ms: i64,
        lifecycle_cancel_flag: Option<&AtomicBool>,
    ) -> Option<String> {
        let line = Box::pin(read_owned_stdin_line(&self.deps.stdin_reader));
        let abandonment = Box::pin(wait_for_ask_abandonment(
            deadline_ms,
            lifecycle_cancel_flag,
            || self.cancel_requested(),
            self.deps.clock.as_ref(),
            self.deps.timer.as_ref(),
        ));
        match future::select(line, abandonment).await {
            Either::Left((line, _)) => line,
            Either::Right(((), _)) => None,
        }
    }

    /// Opens the session stores this run reads and writes through, so a prompt has somewhere
    /// durable to land.
    ///
    /// The workspace variant additionally needs a read-only session-listing call `trogonai_harness_session::runtime::BackgroundRuntime::restore_workspace_sessions`'s own doc comment says `trogonai-harness-session` does not yet expose.
    ///
    /// A real home directory handle would also unblock
    /// [`AbsentMigrationSettings`] above and [`NoImageRepair`], both
    /// stand-ins for real seams that need one; until then, a resume whose
    /// session predates event logs may lose images it would otherwise have
    /// repaired, and every session's settings come from the built-in
    /// default rather than a person's own configuration. Neither placeholder
    /// changes the fresh-session path, which never reads settings at all.
    ///
    /// # Errors
    #[expect(
        clippy::await_holding_lock,
        clippy::await_holding_refcell_ref,
        reason = "configure_web_fetch_artifacts takes &mut SessionRuntime behind the session \
                  mutex and is async; statusline identity refresh borrows its RefCell across \
                  one filesystem await. Both are awaited directly by run_prompt_internal's \
                  single block_on, which drives no other future concurrently"
    )]
    pub(crate) async fn initialize_session_stores(&mut self) -> Result<(), InitializeSessionStoresError> {
        let selected = self
            .deps
            .host
            .profile()
            .cloned()
            .unwrap_or_else(|| trogonai_harness_types::Profile::in_home(&self.deps.home));
        let display_root = selected.sessions_dir();
        let workspace_root =
            WorkspaceRoot::new(&self.workspace_root.to_string_lossy()).ok_or_else(|| InitializeSessionStoresError {
                message: "trogonai-agent ask: the workspace root cannot name a session workspace".to_owned(),
            })?;

        let store_host = trogonai_harness_config::settings_store::StoreHost::new(
            Arc::clone(&self.deps.clock),
            Arc::clone(&self.deps.timer),
            Arc::clone(&self.deps.entropy),
        );
        let (root, migration): (SessionsRoot, Arc<dyn MigrationSettings>) = match self.deps.home_dir.as_ref() {
            Some(handle) => {
                let home = trogonai_harness_host::PrivateStore::new(Arc::clone(handle))
                    .with_profile(&selected)
                    .map_err(|error| InitializeSessionStoresError {
                        message: format!("trogonai-agent ask: cannot open the selected profile: {error}"),
                    })?;
                let root = SessionsRoot::from_profile(handle.as_ref(), &selected, SessionOpenMode::Writable)
                    .await
                    .unwrap_or_else(|_| SessionsRoot::absent(display_root.clone()));
                let migration = Arc::new(crate::session_seams::WorkspaceMigrationSettings::new(
                    home,
                    self.deps.home.clone(),
                    Arc::clone(&self.deps.files),
                    store_host,
                ));
                (root, migration)
            }
            None => (
                SessionsRoot::absent(display_root.clone()),
                Arc::new(AbsentMigrationSettings),
            ),
        };
        let images: Box<dyn LegacyImageRepair> = match root.require_writable() {
            Ok(sessions) => Box::new(SessionImageRepair::new(
                sessions.clone(),
                ImageReader::new(Arc::clone(&self.deps.files)),
            )),
            // [`SessionImageRepair`] needs an open home directory this run
            // does not have, so a session whose images need repair loses
            // them rather than failing the resume outright.
            Err(_) => Box::new(NoImageRepair),
        };
        let sessions_root = root.display_root().to_path_buf();
        let store = SessionStore::new(root, workspace_root, migration);

        let model = ModelId::new(self.seed_model.clone()).map_err(|error| InitializeSessionStoresError {
            message: format!("trogonai-agent ask: invalid seed model: {error}"),
        })?;
        let seed_preferences = DurableSessionPreferences {
            // A session carried over from an older format says nothing
            // about the provider it ran on.
            provider: None,
            model,
            effort: self.effort.clone(),
            fast_mode: self.fast_mode,
            service_tier: self.service_tier.persisted,
        };

        let wait = HeldCommitWait {
            within: HELD_COMMIT_WAIT,
            clock: Arc::clone(&self.clock),
            timer: Arc::clone(&self.timer),
            cancel: self.cancel.clone(),
        };
        let host = self.session_host();

        let mut writable = if let Some(target) = self.requested_resume.clone() {
            let resume_options = ResumeOptions {
                allow_large_legacy: false,
                seed_preferences: Some(seed_preferences),
                log: self.log_options.clone(),
                keep_recorded_workspace: false,
            };
            NativeWritableSession::from_conversation(
                resume_for_external_prompt(&store, &target, &resume_options, images.as_ref(), &wait, &host)
                    .await
                    .map_err(|error| InitializeSessionStoresError {
                        message: external_prompt_error_name(&error),
                    })?,
            )
        } else {
            let (conversation_language, permissions) = {
                let session = self.session.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                (session.conversation_language().clone(), session.permissions().clone())
            };
            let state: DurableSessionState = super::run::fresh_ask_state(
                self.clock.as_ref(),
                self.entropy.as_ref(),
                &self.workspace_root,
                &conversation_language,
                &permissions,
                // A new session keeps the provider it starts on, so resuming
                // it under other settings does not send it somewhere else.
                DurableSessionPreferences {
                    provider: self.seed_provider.map(Box::new),
                    ..seed_preferences
                },
            );
            match start_writable_session(&store, state, &self.log_options, wait, &host).await {
                Ok(writable) => NativeWritableSession::from_conversation(writable),
                Err(error) => {
                    let line = format!(
                        "trogonai-agent ask: warning: session persistence unavailable; error={error}; \
                         continuing without saving\n"
                    );
                    let _ = (self.deps.write_stderr)(&line);
                    return Ok(());
                }
            }
        };

        if self.requested_resume.is_some() {
            let restored = RestoredSession::new(
                writable.state().conversation_language.clone(),
                writable.state().history.turns().to_vec(),
            )
            .with_context_history_start(writable.state().history.context_start())
            .with_permissions(writable.state().permission_state.clone());
            self.session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .restore(restored)
                .map_err(|error| InitializeSessionStoresError {
                    message: error.to_string(),
                })?;
            self.update_stale_shell_handles(writable.state().history.turns());

            let preferences = &writable.state().preferences;
            self.model = preferences.model.as_str().to_owned();
            self.effort = preferences.effort.clone();
            self.fast_mode = preferences.fast_mode;
            self.service_tier.persisted = preferences.service_tier;
            self.saved_provider = preferences.provider.as_deref().copied();
        }

        let session_path = layout::session_dir(store.root().display_root(), writable.active_id());
        self.session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .configure_web_fetch_artifacts(writable.log().store(), &session_path.to_string_lossy())
            .await;
        self.migrate_legacy_background(&mut writable).await;

        self.store = Some(store);
        *self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
        self.register_shell_tool(Some(sessions_root)).await;
        self.register_mcp_catalog_tools();
        self.register_task_contract_tool();
        self.read_earlier_sessions().await;
        self.remember_tool_session_id_from_writable();
        super::subagent_host::recover_managed_children_after_parent_open(self)
            .await
            .map_err(|error| InitializeSessionStoresError {
                message: error.to_string(),
            })?;
        super::subagent_host::try_install_subagent_host(self);
        if self.statusline_workspace {
            let _ = self
                .statusline_identity
                .borrow_mut()
                .refresh(&self.workspace_root.to_string_lossy())
                .await;
        }

        Ok(())
    }

    /// Registers `task_contract`, through which the model proposes a contract
    /// for approval or makes the active one stricter.
    ///
    /// A person is asked only when this run may prompt one (a terminal run, or
    /// a quiet or JSON run given `--prompt-permissions` on a tty); otherwise the
    /// selected approver component decides; with neither, a proposal stays a
    /// proposal. The tool is not offered without a contract checker.
    ///
    /// Nor is it offered to an unattended run that names no contract and whose only
    /// approver is the one the binary was built with. That policy admits a short list
    /// of build and test programs the model is never shown, so most proposals are
    /// refused, and each costs a model call that changes nothing about the run.
    pub(crate) fn register_task_contract_tool(&mut self) {
        let person = self
            .cli_context_permission_prompt_allowed()
            .then(|| super::task_contract_tool::PersonPrompt {
                write: self.deps.write_permission_prompt.clone(),
                read: self.deps.read_permission_approval.clone(),
            });
        if !task_contract_offered(
            person.is_some(),
            self.contract_requested,
            crate::contract_approver_selection::named_by_operator(),
        ) {
            return;
        }
        let checker_for: Option<super::task_contract_tool::CheckerFor> = crate::contract_checker_selection::available()
            .then_some(crate::contract_checker_selection::checker as super::task_contract_tool::CheckerFor);
        let Some(tool) = super::task_contract_tool::TaskContractTool::offered(
            self.contract_slot.clone(),
            checker_for,
            person,
            crate::contract_approver_selection::approver(),
        ) else {
            return;
        };
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the person prompt holds Rc closures over the terminal; Arc is forced only \
                      because Registry::register takes Arc<dyn Tool>"
        )]
        let tool = Arc::new(tool);
        if let Err(error) = self.deps.tool_registry.register(tool) {
            let _ = self.write_stderr(&format!(
                "trogonai-agent ask: the task_contract tool was not registered: {error}\n"
            ));
        }
    }

    /// Offers the transcripts of the project's earlier sessions to search, when
    /// the `session_history` setting asks for it, and keeps them for the review
    /// of the project notes, when the `notes_review` setting asks for that.
    ///
    /// They are read once here: an earlier session does not change while this
    /// one runs. The note each turn opens with is built from them here too.
    ///
    /// A resumed session is never reviewed, so it reads them only to search
    /// them, and a review alone reads only the ones written since it last
    /// checked them: in a project with many earlier sessions, reading them all
    /// costs seconds.
    pub(crate) async fn read_earlier_sessions(&mut self) {
        let asked = self.notes_review && self.project_notes;
        if !self.session_history && !asked {
            return;
        }
        let Some(store) = self.store.clone() else {
            return;
        };
        let (current, reviewed) = {
            let writable = self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let writable = writable.as_ref();
            let current = writable.map(|writable| writable.active_id().clone());
            (
                current,
                notes_reviewed(asked, writable.map(NativeWritableSession::state)),
            )
        };
        if !self.session_history && !reviewed {
            return;
        }
        // A search needs every earlier session; a review only the ones written
        // since it last checked them.
        let host = self.session_host();
        let transcripts = if self.session_history {
            trogonai_harness_session::project_transcripts::earlier_transcripts(&store, &host, current.as_ref(), |_| {
                false
            })
            .await
        } else {
            let notes = trogonai_harness_agent::project_notes::ProjectNotes::under(
                self.deps.host.file_system(),
                &self.workspace_root,
            );
            trogonai_harness_agent::notes_review::unchecked_sessions(&notes, &store, &host, current.as_ref()).await
        };
        let transcripts: Arc<[_]> = transcripts.into();
        if reviewed {
            self.notes_review_earlier = Some(Arc::clone(&transcripts));
        }
        if !self.session_history {
            return;
        }
        let note = trogonai_harness_agent::session_history::note(&transcripts);
        let tool = trogonai_harness_tools::SessionHistoryTool::new(transcripts);
        if let Err(error) = self.deps.tool_registry.register(Arc::new(tool)) {
            let _ = self.write_stderr(&format!(
                "trogonai-agent ask: the search_session_history tool was not registered: {error}\n"
            ));
            return;
        }
        self.session_history_note = note;
    }

    /// Registers the `shell` tool on the headless path.
    ///
    /// A `--no-save` run still registers captured shell execution, but has no durable terminal source to attach.
    ///
    /// A failed [`trogonai_harness_tools::shell::ShellTerminalSource::new`] degrades to "no TTY behind `shell` this run" rather than failing session-store init or the tool's plain `exec`/captured path: every other unavailable-seam branch in [`Self::initialize_session_stores`] (missing home directory, failed persistence) degrades the same way, and a terminal action is no more load-bearing to `trogonai-agent ask`'s primary job than those are.
    pub(crate) async fn register_shell_tool(&mut self, sessions_root: Option<std::path::PathBuf>) {
        let mut shell_tool = trogonai_harness_tools::shell::ShellTool::new()
            .served_by(Arc::clone(&self.managed_executions))
            .spilling_replay_to(Arc::new(
                trogonai_harness_tools::session_replay::SessionReplayStore::following(
                    Arc::clone(&self.writable),
                    Arc::clone(&self.deps.entropy),
                ),
            ));
        if let Some(timeout_ms) = self.command_timeout_ms {
            shell_tool = shell_tool.command_timeout_ms(timeout_ms as u64);
        }
        let isolated = crate::execution_backend::is_docker(self.environment.as_ref());
        if let Some(login_shell) = self.cfg.command_shell.command_shell().await.configured() {
            shell_tool = shell_tool.login_shell(login_shell);
        }
        if let Some(sessions_root) = sessions_root.filter(|_| !isolated) {
            match trogonai_harness_tools::shell::ShellTerminalSource::new(
                Arc::clone(&self.writable) as Arc<dyn trogonai_harness_tools::shell::TerminalOwnerSession>,
                sessions_root,
                trogonai_harness_terminal::TransportRole::Headless,
                Arc::clone(&self.tracer),
            ) {
                Ok(source) => {
                    #[expect(
                        clippy::arc_with_non_send_sync,
                        reason = "shell carries a terminal owner seam that is not Send/Sync on an ACP host"
                    )]
                    let source = Arc::new(source);
                    shell_tool = shell_tool.terminal_served_by(source);
                }
                Err(error) => {
                    let _ = (self.deps.write_stderr)(&format!(
                        "trogonai-agent ask: warning: shell tty unavailable; error={error}\n"
                    ));
                }
            }
        }
        #[expect(
            clippy::arc_with_non_send_sync,
            reason = "shell_session carries the same terminal owner seam as shell"
        )]
        let shell_session = Arc::new(shell_tool.session());
        #[expect(
            clippy::arc_with_non_send_sync,
            reason = "shell carries a terminal owner seam that is not Send/Sync on an ACP host"
        )]
        let shell_tool = Arc::new(shell_tool);
        if let Err(error) = self.deps.tool_registry.register(shell_tool) {
            let _ = (self.deps.write_stderr)(&format!(
                "trogonai-agent ask: warning: shell tool registration failed; error={error}\n"
            ));
        }
        if let Err(error) = self.deps.tool_registry.register(shell_session) {
            let _ = (self.deps.write_stderr)(&format!(
                "trogonai-agent ask: warning: shell_session tool registration failed; error={error}\n"
            ));
        }
    }

    /// Registers `capability_search` and `mcp_select_tool` on the headless
    /// path, once `self.mcp` is live enough to back a
    /// [`super::mcp_bridge::HeadlessMcpCatalog`].
    ///
    /// This is the first point in the headless run where `self.mcp` is a real handle onto that cell, so it is where both tools' catalogue dependency finally has something live to close over. The adapter reads through the handle at call time rather than snapshotting it here, so a server connecting or retiring after this registration is still reflected in the next search or schema call.
    ///
    /// A registration failure (a name collision with an already-registered
    /// tool) is reported the same way [`Self::register_shell_tool`] reports
    /// one: a warning to stderr, not a hard failure of the run, since
    /// neither meta-tool is required for a turn that never needed one.
    pub(crate) fn register_mcp_catalog_tools(&mut self) {
        if crate::execution_backend::is_docker(self.environment.as_ref()) {
            return;
        }
        let managed_skills_dir = trogonai_harness_host::selected_profile(self.environment.as_ref())
            .ok()
            .flatten()
            .map(|profile| profile.managed_skills_dir())
            .unwrap_or_default();
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "HeadlessMcpCallSeams holds Rc<AskMcpSeams> and Rc<RefCell<Box<dyn StandardInput>>>, \
                      so HeadlessMcpCatalog is !Send regardless of the pointer type wrapping it; Arc is \
                      forced only because Registry::register takes Arc<dyn Tool>, not chosen for sharing \
                      across threads"
        )]
        let catalog: Arc<super::mcp_bridge::HeadlessMcpCatalog> = Arc::new(super::mcp_bridge::HeadlessMcpCatalog {
            seams: super::mcp_bridge::HeadlessMcpCallSeams::from_ctx(self),
        });

        let mut search_tool = trogonai_harness_tools::capability_search::CapabilitySearchTool::new(managed_skills_dir)
            .with_symlink_authorities(self.cfg.skill_symlink_authorities.clone())
            .with_catalog(catalog.clone());
        if self.no_skills {
            search_tool = search_tool.without_skills();
        }
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "CapabilitySearchTool is Arc'd only to satisfy Registry::register's Arc<dyn Tool>; \
                      it closes over the same !Send catalog as the Arc above"
        )]
        let search_tool = Arc::new(search_tool);
        if let Err(error) = self.deps.tool_registry.register(search_tool) {
            let _ = (self.deps.write_stderr)(&format!(
                "trogonai-agent ask: warning: capability_search tool registration failed; error={error}\n"
            ));
        }
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "McpSelectToolTool is Arc'd only to satisfy Registry::register's Arc<dyn Tool>; \
                      it closes over the same !Send catalog as the Arc above"
        )]
        let select_tool = Arc::new(trogonai_harness_tools::mcp_meta::McpSelectToolTool::new().selecting(catalog));
        if let Err(error) = self.deps.tool_registry.register(select_tool) {
            let _ = (self.deps.write_stderr)(&format!(
                "trogonai-agent ask: warning: mcp_select_tool tool registration failed; error={error}\n"
            ));
        }
        // Language servers, when the person configured any and this process
        // opened them; skipped above for the isolated backend.
        if let Some(language) = self.language.as_ref() {
            let lsp_tool = Arc::new(trogonai_harness_tools::lsp::LspTool::new(
                Arc::clone(&language.services),
                language.deadline,
            ));
            if let Err(error) = self.deps.tool_registry.register(lsp_tool) {
                let _ = (self.deps.write_stderr)(&format!(
                    "trogonai-agent ask: warning: lsp tool registration failed; error={error}\n"
                ));
            }
        }
    }

    /// Offers code mode when this run's programs have something to call.
    ///
    /// The tool's description names what that is, so this runs once every
    /// other tool is registered and the MCP runtime is loaded. It is advertised
    /// only when the host has a script sandbox, because the tool is unavailable
    /// without one.
    pub(crate) fn offer_script_tool(&mut self) {
        if crate::execution_backend::is_docker(self.environment.as_ref()) {
            return;
        }
        let rules = trogonai_harness_permissions::RuleProjection::new(self.permission_rules.clone());
        let reach = trogonai_harness_tools::run_script::ScriptReach::of(
            &self.deps.tool_registry,
            |spec| {
                trogonai_harness_contracts::ToolAdvertisement::advertises(&rules, spec, self.permission_mode)
                    && self
                        .deps
                        .tool_registry
                        .get(&spec.name)
                        .is_some_and(|tool| tool.is_available(&self.deps.host))
            },
            self.mcp_servers_configured(),
        );
        let Some(script_tool) = trogonai_harness_tools::run_script::RunScriptTool::reaching(&reach) else {
            return;
        };
        if let Err(error) = self.deps.tool_registry.register(Arc::new(script_tool)) {
            let _ = (self.deps.write_stderr)(&format!(
                "trogonai-agent ask: warning: run_script tool registration failed; error={error}\n"
            ));
        }
    }

    /// Offers code mode again over the tools `--tools` left, unless it took
    /// code mode away too: a description must not name a tool the run dropped.
    pub(crate) fn redescribe_script_tool(&mut self) {
        const NAME: ToolName = ToolName::from_static(trogonai_harness_tools::run_script::SCRIPT_TOOL_NAME);
        if self.deps.tool_registry.remove(&NAME).is_some() {
            self.offer_script_tool();
        }
    }

    /// Unregisters the tools [`Self::register_mcp_catalog_tools`] offered
    /// for MCP, once the runtime is loaded and shows no server is configured.
    ///
    /// Registration runs before the runtime loads, so this is where a run with
    /// no server stops paying for their schemas on every request.
    /// `capability_search` also searches installed skills, so it stays when the
    /// skills section left some out for size: then it is the only way to find
    /// them. [`Self::offer_script_tool`] settles `run_script`, whose programs
    /// may have built-ins to call without any server.
    pub(crate) fn prune_mcp_tools_without_servers(&mut self, skills_omitted: bool) {
        if self.mcp_servers_configured() {
            return;
        }
        let unused: Vec<&str> = [
            trogonai_harness_tooling::MCP_SELECT_TOOL,
            trogonai_harness_tooling::CAPABILITY_SEARCH,
        ]
        .into_iter()
        .filter(|name| trogonai_harness_tooling::is_idle_search_tool(name, skills_omitted))
        .collect();
        for name in unused {
            if let Ok(name) = ToolName::new(name) {
                self.deps.tool_registry.remove(&name);
            }
        }
    }

    /// Retires whatever managed processes an older trogonai left filed beside this session, now that
    /// trogonai no longer owns them.
    ///
    /// A session that has nothing filed costs nothing, so this runs on every
    /// start rather than being gated on a version, and a session opened
    /// without a child capability of its own is simply not migrated.
    async fn migrate_legacy_background(&self, writable: &mut NativeWritableSession) {
        let session_id = writable.active_id().as_str().to_owned();
        let Ok(capability) = writable.child_capability() else {
            return;
        };
        match legacy_background_migration::migrate(
            capability,
            self.cfg.background_process_provider,
            self.clock.as_ref(),
            self.timer.as_ref(),
            &self.cancel,
            self.tracer.as_ref(),
        )
        .await
        {
            Ok(migrated) => {
                if migrated.records_removed != 0 || migrated.logs_removed != 0 {
                    self.tracer.log(
                        "session",
                        &format!(
                            "legacy process migration committed session={session_id} \
                             records={} logs={} signaled={} unavailable={}",
                            migrated.records_removed,
                            migrated.logs_removed,
                            migrated.processes_signaled,
                            migrated.identities_unavailable
                        ),
                    );
                }
            }
            Err(error) => {
                self.tracer.log(
                    "session",
                    &format!("legacy process migration deferred session={session_id} err={error}"),
                );
            }
        }
    }
}

/// Puts one MCP server question at a time to whoever is at the terminal.
struct TerminalQuestioner<'responder, 'ctx, T: HttpTransport + Clone + 'static> {
    ctx: &'responder AskContext<'ctx, T>,
}

#[async_trait(?Send)]
impl<T: HttpTransport + Clone + 'static> Questioner for TerminalQuestioner<'_, '_, T> {
    async fn ask(
        &self,
        entries: &[QuestionBatchEntry],
        deadline_ms: i64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Option<Vec<String>>, QuestionError> {
        if !self.ctx.mcp_elicitation_capabilities.any() {
            return Ok(None);
        }
        let mut answers = Vec::with_capacity(entries.len());
        for entry in entries {
            write_question_prompt(&mut |text| self.ctx.write_stderr(text), entry)?;
            let line = match self.ctx.read_ask_terminal_line(deadline_ms, cancel).await {
                Some(line) => line,
                None => {
                    if ask_awake_millis(self.ctx.deps.clock.as_ref()) >= deadline_ms {
                        return Err(QuestionError::TimedOut);
                    }
                    return Ok(None);
                }
            };
            answers.push(map_terminal_answer(&entry.options, &line));
        }
        Ok(Some(answers))
    }
}

/// Writes one question and its numbered options through `write`, matching the
/// layout `askTerminalMcpQuestion` writes to standard error before every
/// terminal read.
///
/// Takes a writer rather than [`AskContext`] directly so this can be pinned by
/// a test without a full context fixture, which nothing in this workspace can
/// build yet; [`TerminalQuestioner::ask`] is what closes over
/// [`AskContext::write_stderr`] to call this for real.
pub(crate) fn write_question_prompt(
    write: &mut dyn FnMut(&str) -> std::io::Result<()>,
    entry: &QuestionBatchEntry,
) -> Result<(), QuestionError> {
    let to_failure = |_: std::io::Error| QuestionError::Failed;
    write("\n").map_err(to_failure)?;
    write(&entry.question).map_err(to_failure)?;
    write("\n").map_err(to_failure)?;
    for (index, option) in entry.options.iter().enumerate() {
        write(&format!("  {}. ", index + 1)).map_err(to_failure)?;
        write(&option.label).map_err(to_failure)?;
        if let Some(description) = &option.description {
            write(" - ").map_err(to_failure)?;
            write(description).map_err(to_failure)?;
        }
        write("\n").map_err(to_failure)?;
    }
    let prompt = if entry.options.is_empty() {
        "Enter a value: "
    } else {
        "Choose a number or enter a value: "
    };
    write(prompt).map_err(to_failure)
}

/// Opens a URL an MCP server's question asked to be opened, in whatever the
/// host considers a browser.
struct TerminalBrowser<'responder, 'ctx, T: HttpTransport + Clone + 'static> {
    ctx: &'responder AskContext<'ctx, T>,
}

#[async_trait(?Send)]
impl<T: HttpTransport + Clone + 'static> Browser for TerminalBrowser<'_, '_, T> {
    async fn open(&self, url: &str) -> Result<bool, BrowserError> {
        Ok(self.ctx.cfg.url_opener.open(url).await)
    }
}

/// Answers what an MCP server asks in the middle of a dynamic tool call, by
/// putting the question to whoever is at the terminal.
///
/// `trogonai_harness_tooling::mcp_tool_run`'s production call path plugs a call's question-answering in through the async [`InputResponder`] trait instead, the same trait `crates/harness/trogonai-harness-acp/src/prompt/elicitation_responder.rs`'s `AcpElicitationResponder` implements for the ACP frontend, so [`Self::respond`] is a thin async wrapper over [`elicitation_interaction::respond`], bridging its synchronous `Questioner`/`Browser` seams to the terminal's own async line read and URL opener with `futures_executor::block_on`. The shared helper's per-mode dispatch, legacy URL completion handling and form retry limit are reused as-is rather than reimplemented here.
pub(crate) struct TerminalInputResponder<'responder, 'ctx, T: HttpTransport + Clone + 'static> {
    ctx: &'responder AskContext<'ctx, T>,
}

impl<'responder, 'ctx, T: HttpTransport + Clone + 'static> TerminalInputResponder<'responder, 'ctx, T> {
    pub fn new(ctx: &'responder AskContext<'ctx, T>) -> Self {
        Self { ctx }
    }
}

#[async_trait(?Send)]
impl<T: HttpTransport + Clone + 'static> InputResponder for TerminalInputResponder<'_, '_, T> {
    fn capabilities(&self) -> McpElicitationCapabilities {
        self.ctx.mcp_elicitation_capabilities
    }

    fn legacy_url_manual_completion(&self) -> bool {
        true
    }

    async fn respond(&self, origin: &InputOrigin<'_>, required: &InputRequired) -> Result<String, RuntimeError> {
        if !self.ctx.mcp_elicitation_capabilities.any() {
            return Err(RuntimeError::failed("no elicitation mode is available to answer with"));
        }
        let questioner = TerminalQuestioner { ctx: self.ctx };
        let browser = TerminalBrowser { ctx: self.ctx };
        let options = ElicitationOptions::new(&questioner, &browser, self.ctx.mcp_elicitation_capabilities);
        elicitation_interaction::respond(origin, required, options)
            .await
            .map_err(|error| RuntimeError::failed(error.to_string()))
    }
}

/// A tool name whose parsed form fails closed rather than being treated as
/// visible.
///
/// A private mirror of `crates/harness/trogonai-harness-acp/src/subagent_authority.rs`'s own
/// `RuleRevocation`, which cannot be imported from here: it is private to
/// that crate. `ToolName::new` only rejects a name that could never have been
/// registered in the first place, so treating that as revoked rather than
/// visible cannot hide a real tool; it only refuses to vouch for a string the
/// rules were never able to describe.
pub struct RuleRevocation<'rules>(pub(super) &'rules PermissionRuleSet);

impl RevokedTools for RuleRevocation<'_> {
    fn revoked(&self, prefixed_name: &str) -> bool {
        match ToolName::new(prefixed_name) {
            Ok(name) => self.0.denies_all_targets_for_tool(&name),
            Err(_) => true,
        }
    }
}

/// The tool name `mcp_features` is dispatched under.
///
/// A private mirror of `crates/harness/trogonai-harness-acp/src/subagent_authority.rs`'s own
/// `mcp_features_tool_name`, for the same reason [`RuleRevocation`] is
/// mirrored rather than imported.
fn mcp_features_tool_name() -> ToolName {
    const { ToolName::from_static(trogonai_harness_tooling::mcp_features::MCP_FEATURES) }
}

/// Resolves the authority a headless `trogonai-agent ask` run's subagents inherit from
/// their host.
///
/// A mode id that fails to parse cannot have been looked up in the mode registry at all, so it is treated the same as a resolution failure: [`HostResolveError::Unavailable`].
///
/// Until that adapter exists, this reads whatever discovery has already completed rather than
/// forcing a fresh pass, which under-reports a server whose deferred connect has not run yet
/// rather than reporting one falsely.
///
/// Holds cloned `Arc<Mutex<..>>` handles and small owned/`'call`-scoped values instead of `&'call AskContext` (team-lead ruling, option B): `initialize_session_stores` stores the `Runtime` this authority resolves for back onto `AskContext.subagent_host`, so the authority itself cannot hold a borrow of the very struct it ends up living inside.
pub(crate) struct AskSubagentAuthority<'call> {
    writable: Arc<Mutex<Option<NativeWritableSession>>>,
    mcp: Arc<Mutex<Option<McpRuntime>>>,
    mcp_seams: Option<Rc<crate::ask::mcp_seams::AskMcpSeams>>,
    session: Arc<Mutex<SessionRuntime>>,
    permission_rules: PermissionRuleSet,
    mode_id: String,
    mode_registry: &'call trogonai_harness_tooling::modes::Modes,
    tool_registry: Rc<ToolRegistry>,
}

impl<'call> AskSubagentAuthority<'call> {
    pub fn new<T: HttpTransport + Clone + 'static>(ctx: &AskContext<'call, T>) -> Self {
        Self {
            writable: Arc::clone(&ctx.writable),
            mcp: Arc::clone(&ctx.mcp),
            mcp_seams: ctx.deps.mcp_seams.clone(),
            session: Arc::clone(&ctx.session),
            permission_rules: ctx.permission_rules.clone(),
            mode_id: ctx.mode_id.clone(),
            mode_registry: ctx.cfg.mode_registry,
            tool_registry: Rc::new(ctx.deps.tool_registry.clone()),
        }
    }
}

impl HostResolver for AskSubagentAuthority<'_> {
    fn resolve(&self, root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        let writable_guard = self.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(writable) = writable_guard.as_ref() else {
            return Err(HostResolveError::Unavailable);
        };
        if writable.active_id() != root_id {
            return Err(HostResolveError::Unavailable);
        }

        let rules = &self.permission_rules;
        let revoked = RuleRevocation(rules);
        let mode_id = ModeId::new(&self.mode_id).map_err(|_| HostResolveError::Unavailable)?;

        let catalog = self
            .mcp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(trogonai_harness_mcp::server_runtime::catalog_snapshot::CatalogSnapshot::of);
        let catalog = catalog.or_else(|| {
            self.mcp_seams
                .as_ref()
                .and_then(|seams| seams.leased_catalog(&self.mcp))
        });
        let (integrations, mcp_view) = match catalog {
            Some(catalog) => {
                let integrations = catalog
                    .tool_names(&revoked)
                    .into_iter()
                    .filter_map(|name| ToolName::new(name).ok())
                    .collect();
                let mcp_features = mcp_features_tool_name();
                let features_visible = self.mode_registry.admits(&self.tool_registry, &mode_id, &mcp_features)
                    && !rules.denies_all_targets_for_tool(&mcp_features);
                let viewer = Viewer {
                    owner_id: root_id.as_str(),
                    parent_id: root_id.as_str(),
                    features_visible,
                };
                (integrations, Some(catalog.access_view(viewer, &revoked)))
            }
            None => (Vec::new(), None),
        };

        let permission_state = self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .permissions()
            .clone();

        let policy = CapabilityPolicy {
            tools: &self.tool_registry,
            mode: ModePolicy::Active {
                modes: self.mode_registry,
                id: &mode_id,
            },
        };
        let capabilities = HostCapabilities {
            integrations,
            rules: rules.clone(),
            grants: SessionGrants::new(),
            permission_state,
            mcp_view,
        };
        Ok(capture_host_authority(policy, capabilities))
    }
}

/// Whether `task_contract` is worth offering: when a person can be asked, when the run
/// is held to a contract it may tighten, or when the operator chose the policy that
/// judges proposals.
fn task_contract_offered(person: bool, contract_requested: bool, approver_named: bool) -> bool {
    person || contract_requested || approver_named
}

/// Whether the notes are reviewed before this run's first turn: when the
/// settings ask for it and `state` has not run a turn yet.
fn notes_reviewed(asked: bool, state: Option<&trogonai_harness_session::DurableSessionState>) -> bool {
    if state.is_some_and(|state| !state.history.is_empty() || state.recovery_checkpoint.is_some()) {
        return false;
    }
    asked
}

#[cfg(test)]
mod tests;
