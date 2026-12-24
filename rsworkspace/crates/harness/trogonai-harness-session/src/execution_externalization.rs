//! Filing tool results beside a session during legacy import.

use crate::constants::COMMITTED_FILE_ARTIFACT_PREFIX;
use crate::constants::COMMITTED_FILE_SNAPSHOT_INLINE_MAX_BYTES;
use crate::constants::COMMITTED_FILE_SNAPSHOT_WRITE_ATTEMPTS;
pub(crate) use crate::constants::MAX_RESULT_FRAME_BYTES;
use crate::constants::PREVIEW_BYTES;
pub(crate) use crate::constants::RECOVERY_CHECKPOINT_INLINE_OUTPUT_MAX_BYTES;
use crate::constants::RESULT_SUFFIX;
use crate::constants::TOOL_NAME_BUDGET;
use crate::constants::UNNAMED_TOOL;
use std::path::Path;

use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_text::prefix_by_bytes;
use trogonai_harness_types::execution::ExecutionMemory;
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::persisted_result::PersistedToolResult;
use trogonai_harness_types::result::{CommittedFileContent, CommittedFilePresentation};
use trogonai_harness_types::{ArtifactHandle, ToolImage};

use crate::child_store::{ChildStoreError, ManagedChildKind, ManagedName, Mode, SessionChildCapability};
use crate::durable_state::RecoveryCheckpoint;
use crate::turn::project_snapshot_locator;

/// Why execution memory could not be externalized during import.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExternalizationError {
    /// The session has no hold on what sits beside its log.
    #[error("this session has no hold on what is kept beside its log")]
    ChildCapabilityUnavailable,
    /// A result or image artifact could not be written.
    #[error(transparent)]
    Store(#[from] ChildStoreError),
}

/// Projects absolute snapshot paths to locators under the session directory.
pub fn project_conversation_snapshot_locators(history: &mut [HistoryTurn]) {
    for turn in history {
        let images = match turn {
            HistoryTurn::Assistant(entry) => &mut entry.user.images,
            HistoryTurn::Interrupted(entry) => &mut entry.user.images,
            HistoryTurn::CompactedSummary(_) => continue,
        };
        for image in images.iter_mut() {
            if let Some(path) = image.snapshot_path.as_deref()
                && Path::new(path).is_absolute()
            {
                image.snapshot_path = Some(project_snapshot_locator(Path::new(path)).into_owned());
            }
        }
    }
}

/// Drops file evidence rows whose path is empty.
pub fn discard_empty_legacy_file_evidence(history: &mut [HistoryTurn]) -> usize {
    let mut discarded = 0usize;
    for turn in history {
        let execution = match turn {
            HistoryTurn::Assistant(entry) => &mut entry.execution,
            HistoryTurn::Interrupted(entry) => &mut entry.execution,
            HistoryTurn::CompactedSummary(_) => continue,
        };
        let retained: Vec<_> = execution
            .files
            .drain(..)
            .filter(|file| {
                if file.path.is_empty() {
                    discarded += 1;
                    false
                } else {
                    true
                }
            })
            .collect();
        execution.files = retained;
    }
    discarded
}

/// Files tool results and images for every turn in `state`.
///
/// `legacy_completeness_unknown` marks every result as possibly cut short,
/// for formats that did not record whether a result was kept whole.
pub async fn externalize_conversation_results(
    state: &mut crate::durable_state::DurableSessionState,
    capability: &mut SessionChildCapability,
    legacy_completeness_unknown: bool,
) -> Result<(), ExternalizationError> {
    for turn in state.history.turns_mut() {
        externalize_conversation_turn_results(turn, Some(capability), legacy_completeness_unknown).await?;
    }
    Ok(())
}

/// Files tool results for one turn before it is committed to the log.
pub async fn externalize_conversation_turn_results(
    turn: &mut HistoryTurn,
    mut capability: Option<&mut SessionChildCapability>,
    legacy_completeness_unknown: bool,
) -> Result<(), ExternalizationError> {
    let execution = match turn {
        HistoryTurn::Assistant(entry) => &mut entry.execution,
        HistoryTurn::Interrupted(entry) => &mut entry.execution,
        HistoryTurn::CompactedSummary(_) => return Ok(()),
    };
    if !execution_has_results(execution) {
        return Ok(());
    }
    let capability = capability
        .as_mut()
        .ok_or(ExternalizationError::ChildCapabilityUnavailable)?;
    externalize_execution_results(execution, capability, legacy_completeness_unknown).await
}

fn execution_has_results(execution: &ExecutionMemory) -> bool {
    execution.tool_steps.iter().any(|step| !step.tool_results.is_empty())
}

pub(crate) fn plan_raw_migration_results(
    state: &mut crate::durable_state::DurableSessionState,
    completeness_unknown: bool,
) -> Result<(), ExternalizationError> {
    let projection = if completeness_unknown {
        RawResultProjection::LegacyImport
    } else {
        RawResultProjection::ConversationTurn
    };
    for execution in state
        .history
        .turns_mut()
        .iter_mut()
        .filter_map(HistoryTurn::execution_mut)
    {
        for result in execution.tool_steps.iter_mut().flat_map(|step| &mut step.tool_results) {
            plan_raw_result(result, projection)?;
        }
    }
    if let Some(checkpoint) = &mut state.recovery_checkpoint {
        for result in checkpoint
            .execution
            .tool_steps
            .iter_mut()
            .flat_map(|step| &mut step.tool_results)
        {
            plan_raw_result(result, RawResultProjection::RecoveryCheckpoint)?;
        }
    }
    Ok(())
}

pub(crate) fn plan_raw_resumed_turn(turn: &mut HistoryTurn) -> Result<(), ExternalizationError> {
    if let Some(execution) = turn.execution_mut() {
        for result in execution.tool_steps.iter_mut().flat_map(|step| &mut step.tool_results) {
            plan_raw_result(result, RawResultProjection::ConversationTurn)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum RawResultProjection {
    LegacyImport,
    RecoveryCheckpoint,
    ConversationTurn,
}

fn plan_raw_result(
    result: &mut PersistedToolResult,
    projection: RawResultProjection,
) -> Result<(), ExternalizationError> {
    let legacy = matches!(projection, RawResultProjection::LegacyImport);
    if !result.memory.images().is_empty() && result.memory.image_handle().is_none() {
        let images = encode_tool_images(result.memory.images())?;
        let base = result_handle_for_call(result.call.as_str(), result.tool_name.as_str(), &images);
        result.memory = result.memory.clone().saving_images(image_handle_for(&base));
    }
    if result.memory.output().handle().is_none()
        && (!matches!(projection, RawResultProjection::RecoveryCheckpoint)
            || result.output.len() > RECOVERY_CHECKPOINT_INLINE_OUTPUT_MAX_BYTES)
    {
        let handle = result_handle_for_call(result.call.as_str(), result.tool_name.as_str(), &result.output);
        let preview = preview_text(&result.output, PREVIEW_BYTES).to_owned();
        result.memory = memory_with_stored_output(&result.memory, result.output.len(), handle, preview, legacy);
    } else if matches!(projection, RawResultProjection::ConversationTurn)
        && result.memory.output().preview().is_none()
        && !result.output.is_empty()
        && let Some(handle) = result.memory.output().handle()
    {
        result.memory = result
            .memory
            .clone()
            .stored(handle, preview_text(&result.output, PREVIEW_BYTES));
    }
    if result.memory.was_truncated()
        && let Some(handle) = result.memory.output().handle()
    {
        result.output = crate::conversation_storage::format_stored_result_output(
            handle,
            result.memory.output().preview().unwrap_or(&result.output),
            result.memory.stored_output_bytes(),
        );
    }
    Ok(())
}

async fn externalize_execution_results(
    execution: &mut ExecutionMemory,
    capability: &mut SessionChildCapability,
    legacy_completeness_unknown: bool,
) -> Result<(), ExternalizationError> {
    for step in &mut execution.tool_steps {
        for result in &mut step.tool_results {
            externalize_one_result(result, capability, legacy_completeness_unknown).await?;
        }
    }
    Ok(())
}

fn memory_with_stored_output(
    memory: &ToolResultMemory,
    stored_output_bytes: usize,
    handle: String,
    preview: String,
    legacy_completeness_unknown: bool,
) -> ToolResultMemory {
    let next = if legacy_completeness_unknown {
        let mut next = ToolResultMemory::inline(memory.output_bytes(), stored_output_bytes, true)
            .with_review_feedback(memory.review_feedback())
            .carrying(memory.images().to_vec())
            .carrying_output_fragments(memory.output_fragments().to_vec());
        if let Some(coverage) = memory.coverage() {
            next = next.covering(coverage);
        }
        if let Some(observations) = memory.observations() {
            next = next.observing(observations.clone());
        }
        if let Some(handle) = memory.image_handle() {
            next = next.saving_images(handle);
        }
        if memory.images_unavailable() {
            next = next.marking_images_unavailable_because(memory.image_unavailable_cause());
        }
        if let Some(committed) = memory.committed_file() {
            next = next.committing(committed.clone());
        }
        if let Some(replay) = memory.command_output_replay() {
            next = next.replayable(replay.clone());
        }
        if let Some(process) = memory.command_process() {
            next = next.ending(process);
        }
        if let Some(terminal) = memory.terminal_action() {
            next = next.terminating(terminal);
        }
        next
    } else {
        memory.clone()
    };
    next.stored(handle, preview)
}

async fn externalize_one_result(
    result: &mut PersistedToolResult,
    capability: &mut SessionChildCapability,
    legacy_completeness_unknown: bool,
) -> Result<(), ExternalizationError> {
    let memory = &mut result.memory;
    if !memory.images().is_empty() && memory.image_handle().is_none() {
        let handle = store_tool_images(
            capability,
            result.call.as_str(),
            result.tool_name.as_str(),
            memory.images(),
        )
        .await?;
        *memory = memory.clone().saving_images(handle);
    }
    if memory.output().handle().is_none() {
        let handle = store_large_result(
            capability,
            result.call.as_str(),
            result.tool_name.as_str(),
            &result.output,
        )
        .await?;
        let preview = preview_text(&result.output, PREVIEW_BYTES).to_owned();
        *memory = memory_with_stored_output(
            memory,
            result.output.len(),
            handle,
            preview,
            legacy_completeness_unknown,
        );
    } else if let Some(handle) = memory.output().handle()
        && memory.output().preview().is_none()
        && !result.output.is_empty()
    {
        let preview = preview_text(&result.output, PREVIEW_BYTES).to_owned();
        *memory = memory.clone().stored(handle, preview);
    }
    if let Some(committed) = memory.committed_file() {
        let spilled = spill_committed_file_snapshots(committed.clone(), result.call.as_str(), capability).await;
        *memory = memory.clone().committing(spilled);
    }
    Ok(())
}

/// Spills whichever of `committed`'s two whole-file snapshots are larger than
/// [`COMMITTED_FILE_SNAPSHOT_INLINE_MAX_BYTES`] to a session artifact, leaving
/// a typed reference and a bounded preview in their place.
///
/// A snapshot that is already spilled, or whose write fails, is left exactly
/// as it was: a write failure never loses the committed mutation's evidence,
/// it only keeps it where it already was.
async fn spill_committed_file_snapshots(
    mut committed: CommittedFilePresentation,
    tool_call_id: &str,
    capability: &mut SessionChildCapability,
) -> CommittedFilePresentation {
    committed.previous_content =
        spill_one_committed_file_snapshot(committed.previous_content.take(), tool_call_id, "before", capability).await;
    committed.after_content =
        spill_one_committed_file_snapshot(committed.after_content.take(), tool_call_id, "after", capability).await;
    if let Some(trogonai_harness_types::CommittedFileReview::Inline(rows)) = &committed.review_lines {
        let text = crate::plain_json::plain_text(&rows);
        if text.len() > COMMITTED_FILE_SNAPSHOT_INLINE_MAX_BYTES {
            let digest = ContentHash::of(text.as_bytes());
            if let Ok(handle) = store_committed_file_snapshot(capability, tool_call_id, "review", &text, &digest).await
            {
                committed.review_lines = Some(trogonai_harness_types::CommittedFileReview::Artifact(
                    trogonai_harness_types::CommittedFileReviewArtifact {
                        handle,
                        length: text.len(),
                        digest,
                    },
                ));
            }
        }
    }
    committed
}

async fn spill_one_committed_file_snapshot(
    content: Option<CommittedFileContent>,
    tool_call_id: &str,
    side: &str,
    capability: &mut SessionChildCapability,
) -> Option<CommittedFileContent> {
    let content = content?;
    let Some(text) = content.as_inline() else {
        return Some(content);
    };
    if text.len() <= COMMITTED_FILE_SNAPSHOT_INLINE_MAX_BYTES {
        return Some(content);
    }
    let digest = ContentHash::of(text.as_bytes());
    let preview = preview_text(text, PREVIEW_BYTES).to_owned();
    let length = text.len();
    match store_committed_file_snapshot(capability, tool_call_id, side, text, &digest).await {
        Ok(handle) => Some(CommittedFileContent::spilled(handle, length, digest, preview)),
        Err(error) => {
            trace_log!(
                Tracer::disabled(),
                "session",
                "event=committed_file_snapshot_spill_failed tool_call_id={tool_call_id} side={side} err={error:?}; keeping snapshot inline"
            );
            Some(content)
        }
    }
}

/// Whether a failed write is worth retrying, as opposed to a permanent
/// failure (bad name, read-only store, missing capability, ...) that will
/// not resolve itself on a second attempt.
fn is_transient_store_error(error: &ChildStoreError) -> bool {
    matches!(
        error,
        ChildStoreError::LockBusy | ChildStoreError::CommitIndeterminate | ChildStoreError::Host(_)
    )
}

async fn store_committed_file_snapshot(
    capability: &mut SessionChildCapability,
    tool_call_id: &str,
    side: &str,
    text: &str,
    digest: &ContentHash,
) -> Result<String, ExternalizationError> {
    let mut stem = String::from(COMMITTED_FILE_ARTIFACT_PREFIX);
    stem.push_str(side);
    stem.push('-');
    stem.push_str(&digest_prefix(tool_call_id));
    let handle = result_suffixed_handle(stem)
        .content_addressed(digest)
        .as_str()
        .to_owned();
    let name = ManagedName::new(handle.as_str())?;

    let mut attempt = 0u32;
    loop {
        attempt += 1;
        match capability
            .atomic_replace(ManagedChildKind::ToolResults, &name, text.as_bytes())
            .await
        {
            Ok(_) => return Ok(handle),
            Err(error) if attempt < COMMITTED_FILE_SNAPSHOT_WRITE_ATTEMPTS && is_transient_store_error(&error) => {
                trace_log!(
                    Tracer::disabled(),
                    "session",
                    "event=committed_file_snapshot_write_retry tool_call_id={tool_call_id} side={side} attempt={attempt} err={error:?}"
                );
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// Why a spilled committed-file snapshot could not be read back.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CommittedFileSnapshotLoadError {
    /// The content was never spilled, so there is no artifact to load.
    #[error("this snapshot was kept inline and was never spilled")]
    NotSpilled,
    /// The handle does not carry the committed-file snapshot family prefix.
    #[error("this handle does not name a committed-file snapshot artifact")]
    WrongFamily,
    /// The artifact could not be opened or read.
    #[error(transparent)]
    Store(#[from] ChildStoreError),
}

/// Reads back the full bytes of a spilled committed-file snapshot, verifying
/// that the artifact's contents still match the digest the record carries.
///
/// # Errors
///
/// Returns [`CommittedFileSnapshotLoadError::NotSpilled`] when `content` was
/// never spilled, [`CommittedFileSnapshotLoadError::WrongFamily`] when the
/// handle names an artifact from a different family, and
/// [`CommittedFileSnapshotLoadError::Store`] when the artifact is missing or
/// its bytes no longer match the digest.
pub async fn load_externalized_committed_file_snapshot(
    capability: &mut SessionChildCapability,
    content: &CommittedFileContent,
) -> Result<String, CommittedFileSnapshotLoadError> {
    let (Some(handle), Some(digest)) = (content.handle(), content.digest()) else {
        return Err(CommittedFileSnapshotLoadError::NotSpilled);
    };
    if !handle.starts_with(COMMITTED_FILE_ARTIFACT_PREFIX) {
        return Err(CommittedFileSnapshotLoadError::WrongFamily);
    }
    let name = ManagedName::new(handle)?;
    let file = capability
        .open_file_read_only(ManagedChildKind::ToolResults, &name)
        .await?;
    let bytes = file.read_to_end(MAX_RESULT_FRAME_BYTES).await?;
    if ContentHash::of(&bytes) != *digest {
        return Err(CommittedFileSnapshotLoadError::Store(ChildStoreError::Corrupt));
    }
    String::from_utf8(bytes).map_err(|_| CommittedFileSnapshotLoadError::Store(ChildStoreError::Corrupt))
}

/// Resolves a committed-file snapshot's full text for resume-time rendering,
/// matching upstream's `loadResumeDiffContent`: expansion is synchronous and
/// bounded to this one read, and any failure degrades silently to `None`
/// (preview-only rendering) rather than failing resume. Inline snapshots
/// return immediately without touching the store.
pub async fn resolve_committed_file_snapshot_for_resume(
    capability: &mut SessionChildCapability,
    content: &CommittedFileContent,
) -> Option<String> {
    if let Some(text) = content.as_inline() {
        return Some(text.to_owned());
    }
    match load_externalized_committed_file_snapshot(capability, content).await {
        Ok(text) => Some(text),
        Err(error) => {
            trace_log!(
                Tracer::disabled(),
                "session",
                "event=committed_file_snapshot_resume_expansion_failed err={error:?}; falling back to preview-only rendering"
            );
            None
        }
    }
}

/// Resolves retained review rows without failing session replay when their artifact is unavailable.
pub async fn resolve_committed_file_review_for_resume(
    capability: &mut SessionChildCapability,
    review: &trogonai_harness_types::CommittedFileReview,
) -> Option<Vec<trogonai_harness_types::CommittedFileLine>> {
    match review {
        trogonai_harness_types::CommittedFileReview::Inline(rows) => Some(rows.clone()),
        trogonai_harness_types::CommittedFileReview::Artifact(artifact) => {
            if !artifact.handle.starts_with("diff-review-") || artifact.length > 4 * 1024 * 1024 {
                return None;
            }
            let content = CommittedFileContent::spilled(&artifact.handle, artifact.length, artifact.digest, "");
            let text = load_externalized_committed_file_snapshot(capability, &content)
                .await
                .ok()?;
            if text.len() != artifact.length {
                return None;
            }
            serde_json::from_str(&text).ok()
        }
    }
}

async fn store_large_result(
    capability: &mut SessionChildCapability,
    tool_call_id: &str,
    tool_name: &str,
    text: &str,
) -> Result<String, ExternalizationError> {
    let handle = result_handle_for_call(tool_call_id, tool_name, text);
    let name = ManagedName::new(handle.as_str())?;
    capability
        .atomic_replace(ManagedChildKind::ToolResults, &name, text.as_bytes())
        .await?;
    Ok(handle)
}

async fn store_tool_images(
    capability: &mut SessionChildCapability,
    call_id: &str,
    tool_name: &str,
    images: &[ToolImage],
) -> Result<String, ExternalizationError> {
    let encoded = encode_tool_images(images)?;
    let base = result_handle_for_call(call_id, tool_name, &encoded);
    let handle = image_handle_for(&base);
    let name = ManagedName::new(handle.as_str())?;
    capability
        .atomic_replace(ManagedChildKind::ToolResults, &name, encoded.as_bytes())
        .await?;
    Ok(handle)
}

#[derive(serde::Serialize)]
struct ToolImageRecord<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    data: &'a str,
    #[serde(rename = "mimeType")]
    mime_type: &'a str,
}

pub(crate) fn encode_tool_images(images: &[ToolImage]) -> Result<String, ExternalizationError> {
    let items: Vec<_> = images
        .iter()
        .map(|image| {
            crate::plain_json::plain_value(&ToolImageRecord {
                kind: "image",
                data: &image.data,
                mime_type: &image.mime_type,
            })
        })
        .collect();
    let encoded = serde_json::to_string(&items)
        .map_err(|_| ExternalizationError::Store(ChildStoreError::InvalidName("tool images".into())))?;
    if encoded.len() > MAX_RESULT_FRAME_BYTES {
        return Err(ExternalizationError::Store(ChildStoreError::InvalidName(
            "tool images too large".into(),
        )));
    }
    Ok(encoded)
}

pub(crate) async fn load_externalized_tool_images(
    capability: &mut SessionChildCapability,
    handle: &str,
) -> Result<Vec<ToolImage>, ChildStoreError> {
    load_externalized_tool_images_bounded(capability, handle, MAX_RESULT_FRAME_BYTES).await
}

pub(crate) async fn load_externalized_tool_images_bounded(
    capability: &mut SessionChildCapability,
    handle: &str,
    max_bytes: usize,
) -> Result<Vec<ToolImage>, ChildStoreError> {
    if !handle.starts_with("image-") {
        return Err(ChildStoreError::InvalidName(handle.to_owned()));
    }
    let artifact = ArtifactHandle::new(handle.to_owned(), RESULT_SUFFIX)
        .map_err(|_| ChildStoreError::InvalidName(handle.to_owned()))?;
    let name = ManagedName::new(handle)?;
    let file = capability
        .open_file_read_only(ManagedChildKind::ToolResults, &name)
        .await?;
    let bytes = file.read_to_end(max_bytes).await?;
    if !artifact.matches_digest(&ContentHash::of(&bytes)) {
        return Err(ChildStoreError::Corrupt);
    }
    decode_tool_images(&bytes)
}

fn decode_tool_images(bytes: &[u8]) -> Result<Vec<ToolImage>, ChildStoreError> {
    let parsed: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| ChildStoreError::Corrupt)?;
    let items = parsed.as_array().ok_or(ChildStoreError::Corrupt)?;
    let mut images = Vec::with_capacity(items.len());
    for item in items {
        let object = item.as_object().ok_or(ChildStoreError::Corrupt)?;
        if object
            .get("type")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|kind| kind != "image")
        {
            return Err(ChildStoreError::Corrupt);
        }
        let data = object
            .get("data")
            .and_then(serde_json::Value::as_str)
            .ok_or(ChildStoreError::Corrupt)?;
        let mime_type = object
            .get("mimeType")
            .or_else(|| object.get("mime_type"))
            .and_then(serde_json::Value::as_str)
            .ok_or(ChildStoreError::Corrupt)?;
        images.push(ToolImage {
            data: data.to_owned(),
            mime_type: mime_type.to_owned(),
        });
    }
    Ok(images)
}

/// A handle whose name is `stem` followed by the result suffix.
#[expect(
    clippy::expect_used,
    reason = "the text is built here to end with RESULT_SUFFIX, which is not empty, and that is all the handle check asks"
)]
fn result_suffixed_handle(mut stem: String) -> ArtifactHandle {
    stem.push_str(RESULT_SUFFIX);
    ArtifactHandle::new(stem, RESULT_SUFFIX).expect("a handle built with its own suffix ends with it")
}

pub(crate) fn result_handle_for_call(tool_call_id: &str, tool_name: &str, text: &str) -> String {
    let mut stem = String::from("result-");
    stem.push_str(&safe_handle_part(tool_name));
    stem.push('-');
    stem.push_str(&digest_prefix(tool_call_id));
    result_suffixed_handle(stem)
        .content_addressed(&ContentHash::of(text.as_bytes()))
        .as_str()
        .to_owned()
}

pub(crate) fn image_handle_for(base: &str) -> String {
    format!("image-{base}")
}

fn safe_handle_part(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes().take(TOOL_NAME_BUDGET) {
        out.push(if is_name_byte(byte) { char::from(byte) } else { '-' });
    }
    if out.is_empty() {
        out.push_str(UNNAMED_TOOL);
    }
    out
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
}

fn digest_prefix(text: &str) -> String {
    ContentHash::of(text.as_bytes()).to_string().chars().take(8).collect()
}

pub(crate) fn preview_text(text: &str, max_bytes: usize) -> &str {
    prefix_by_bytes(text, max_bytes)
}

fn result_needs_recovery_spill(result: &PersistedToolResult) -> bool {
    result.memory.output().handle().is_some()
        || result.output.len() > RECOVERY_CHECKPOINT_INLINE_OUTPUT_MAX_BYTES
        || (!result.memory.images().is_empty() && result.memory.image_handle().is_none())
}

fn recovery_checkpoint_needs_spill(checkpoint: &RecoveryCheckpoint) -> bool {
    checkpoint
        .execution
        .tool_steps
        .iter()
        .flat_map(|step| step.tool_results.iter())
        .any(result_needs_recovery_spill)
}

/// Returns a copy of the checkpoint whose oversized tool-result outputs are
/// spilled to the session result store and replaced by their handle.
pub(crate) async fn spill_recovery_checkpoint_outputs(
    store: &PrivateStore,
    checkpoint: &RecoveryCheckpoint,
) -> Result<RecoveryCheckpoint, ExternalizationError> {
    if !recovery_checkpoint_needs_spill(checkpoint) {
        return Ok(checkpoint.clone());
    }
    let mut capability = SessionChildCapability::init(store.handle().clone(), ".".to_owned(), Mode::Writable).await?;
    let mut projected = checkpoint.clone();
    for step in &mut projected.execution.tool_steps {
        if !step.tool_results.iter().any(result_needs_recovery_spill) {
            continue;
        }
        for result in &mut step.tool_results {
            project_recovery_checkpoint_result(result, &mut capability).await?;
        }
    }
    Ok(projected)
}

async fn project_recovery_checkpoint_result(
    result: &mut PersistedToolResult,
    capability: &mut SessionChildCapability,
) -> Result<(), ExternalizationError> {
    if !result.memory.images().is_empty() && result.memory.image_handle().is_none() {
        match store_tool_images(
            capability,
            result.call.as_str(),
            result.tool_name.as_str(),
            result.memory.images(),
        )
        .await
        {
            Ok(handle) => {
                result.memory = result.memory.clone().saving_images(handle).carrying(Vec::new());
            }
            Err(error) => {
                trace_log!(
                    Tracer::disabled(),
                    "session",
                    "event=recovery_checkpoint_image_spill_failed tool_call_id={} err={error:?}; keeping images inline",
                    result.call.as_str()
                );
            }
        }
    }
    if result.memory.output().handle().is_none()
        && result.output.len() > RECOVERY_CHECKPOINT_INLINE_OUTPUT_MAX_BYTES
        && result.output.len() <= MAX_RESULT_FRAME_BYTES
    {
        match store_large_result(
            capability,
            result.call.as_str(),
            result.tool_name.as_str(),
            &result.output,
        )
        .await
        {
            Ok(handle) => {
                let preview = preview_text(&result.output, PREVIEW_BYTES).to_owned();
                result.memory = result.memory.clone().stored(handle, preview);
            }
            Err(error) => {
                trace_log!(
                    Tracer::disabled(),
                    "session",
                    "event=recovery_checkpoint_spill_failed tool_call_id={} err={error:?}; keeping result inline",
                    result.call.as_str()
                );
            }
        }
    }
    if let Some(handle) = result.memory.output().handle().map(str::to_owned)
        && !result.output.is_empty()
    {
        let preview = result
            .memory
            .output()
            .preview()
            .map(str::to_owned)
            .unwrap_or_else(|| preview_text(&result.output, PREVIEW_BYTES).to_owned());
        result.output.clear();
        result.memory = result.memory.clone().stored(handle, preview);
    }
    Ok(())
}

#[cfg(test)]
#[path = "execution_externalization_tests.rs"]
mod tests;
