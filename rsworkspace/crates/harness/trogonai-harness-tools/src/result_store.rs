//! What the model is shown when a tool result is too large to show it.
//!
//! The handle is chosen from the call that produced the result and from the
//! bytes themselves, so the same result written twice lands on the same name and
//! a file that is no longer those bytes can be told apart from one that is
//! without being read.
//!
//! The decision between the two shapes, the names and the text are all here,
//! and so is the filing itself: a result goes under `tool_results` in the
//! session's own keeping, and comes back as a window, a search, or the whole of
//! what a turn produced. The half that decides compiles for WebAssembly on its
//! own, because a surface with nowhere to file a result still has to say what
//! the model is shown.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Serialize;
use trogonai_harness_contracts::tool::ShellSession;
use trogonai_harness_contracts::{ToolResultFailure, ToolResultStore};
use trogonai_harness_host::private_state::{LeafName, PrivateDirHandle, PrivateStore};
use trogonai_harness_session::child_store::{
    ChildStoreError, ManagedChildKind, ManagedFile, ManagedName, ManagedStat, SessionChildCapability,
};
use trogonai_harness_text::{backward_boundary, clip_head_tail, forward_boundary};
use trogonai_harness_tooling::OutputLimit;
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::{ArtifactHandle, ContentHash, ToolImage};

use crate::read_tool_result::{READ_DEFAULT_BYTES, READ_MAX_BYTES};

mod command_replay_results;
mod constants;
pub use constants::{
    FULL_READ_CHUNK_BYTES, LARGE_RESULT_THRESHOLD_BYTES, MAX_RESULT_FRAME_BYTES, PREVIEW_BYTES, STORED_TEXT_MAX_BYTES,
};
use constants::{RESULT_SUFFIX, SEARCH_MATCH_LIMIT, TOOL_NAME_BUDGET, UNNAMED_TOOL};

/// Text that could not name a stored result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a stored result handle is not one")]
pub struct InvalidResultHandleError;

/// The name a stored result is held under.
///
/// A handle is matched against a directory entry, so it may only be the
/// characters a name is allowed and may never walk out of that directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultHandle(String);

impl ResultHandle {
    /// The most a handle may be.
    pub const MAX_BYTES: usize = 160;

    /// The handle text names, if it names one at all.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidResultHandleError`] for text that is empty, longer than a
    /// handle may be, carries a character a name may not, or walks upward.
    pub fn parse(raw: &str) -> Result<Self, InvalidResultHandleError> {
        if raw.is_empty() || raw.len() > Self::MAX_BYTES || raw.contains("..") {
            return Err(InvalidResultHandleError);
        }
        if !raw.bytes().all(is_handle_byte) {
            return Err(InvalidResultHandleError);
        }
        Ok(Self(raw.to_owned()))
    }

    /// The handle a call's result is written under.
    ///
    /// The same bytes from the same call always land on the same name, so a
    /// result stored twice is stored once.
    #[must_use]
    pub fn for_call(tool_call_id: &str, tool_name: &str, text: &str) -> Self {
        let mut stem = String::from("result-");
        stem.push_str(&safe_handle_part(tool_name));
        stem.push('-');
        stem.push_str(&digest_prefix(tool_call_id));
        stem.push_str(RESULT_SUFFIX);
        #[expect(
            clippy::expect_used,
            reason = "the stem was just built ending with RESULT_SUFFIX, which is not empty"
        )]
        let handle = ArtifactHandle::new(stem, RESULT_SUFFIX)
            .expect("a handle built with its own suffix ends with it")
            .content_addressed(&ContentHash::of(text.as_bytes()));
        Self(handle.as_str().to_owned())
    }

    /// The handle as it appears on disk.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A result, ready to go into the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreparedResult {
    /// Small enough to keep, capped to what the caller allowed.
    Inline {
        /// What the model is shown.
        model_output: String,
        /// What the session remembers about it.
        memory: ToolResultMemory,
    },
    /// Too large to keep, so these bytes belong under this handle.
    Stored {
        /// The name to write the result under.
        handle: ResultHandle,
        /// What the model is shown in its place.
        model_output: String,
        /// What the session remembers about it.
        memory: ToolResultMemory,
    },
}

/// Decides which of the two shapes a result takes.
///
/// `store_available` is whether there is anywhere to put a large result. With
/// nowhere to put one, even a large result is capped and kept, because a
/// truncated result the model can read beats a handle nothing can resolve.
#[must_use]
pub fn prepare(
    store_available: bool,
    tool_call_id: &str,
    tool_name: &str,
    output_bytes: usize,
    durable_output: &str,
    inline_cap: usize,
) -> PreparedResult {
    if store_available {
        if output_bytes > LARGE_RESULT_THRESHOLD_BYTES || durable_output.len() > inline_cap {
            return stored_result(tool_call_id, tool_name, output_bytes, durable_output, inline_cap);
        }
        return externally_backed_inline_result(tool_call_id, tool_name, output_bytes, durable_output);
    }
    let model_output = capped_inline_output(tool_name, durable_output, inline_cap);
    let truncated = model_output.len() < durable_output.len();
    PreparedResult::Inline {
        memory: ToolResultMemory::inline(output_bytes, durable_output.len(), truncated),
        model_output,
    }
}

/// Prepares already sanitized text that fits the caller's inline budget.
/// The handle stays in session memory for replay, outside the model's text.
#[must_use]
pub fn externally_backed_inline_result(
    tool_call_id: &str,
    tool_name: &str,
    output_bytes: usize,
    durable_output: &str,
) -> PreparedResult {
    let handle = ResultHandle::for_call(tool_call_id, tool_name, durable_output);
    let preview = preview_text(durable_output, PREVIEW_BYTES);
    PreparedResult::Inline {
        model_output: durable_output.to_owned(),
        memory: ToolResultMemory::inline(output_bytes, durable_output.len(), false).stored(handle.as_str(), preview),
    }
}

fn stored_result(
    tool_call_id: &str,
    tool_name: &str,
    output_bytes: usize,
    durable_output: &str,
    inline_cap: usize,
) -> PreparedResult {
    let handle = ResultHandle::for_call(tool_call_id, tool_name, durable_output);
    let framing_bytes = format_stored_result_output(&handle, "", durable_output.len()).len();
    let preview = preview_text(
        durable_output,
        PREVIEW_BYTES.min(inline_cap.saturating_sub(framing_bytes)),
    );
    let model_output = format_stored_result_output(&handle, &preview, durable_output.len());
    PreparedResult::Stored {
        model_output: trogonai_harness_text::prefix_by_bytes(&model_output, inline_cap).to_owned(),
        memory: ToolResultMemory::inline(output_bytes, durable_output.len(), true).stored(handle.as_str(), preview),
        handle,
    }
}

impl PreparedResult {
    /// What the model is shown, whichever shape the result took.
    #[must_use]
    pub fn model_output(&self) -> &str {
        match self {
            Self::Inline { model_output, .. } | Self::Stored { model_output, .. } => model_output,
        }
    }

    /// What the session remembers, whichever shape the result took.
    #[must_use]
    pub const fn memory(&self) -> &ToolResultMemory {
        match self {
            Self::Inline { memory, .. } | Self::Stored { memory, .. } => memory,
        }
    }

    /// The name a large result was filed under, when it was filed at all.
    #[must_use]
    pub const fn handle(&self) -> Option<&ResultHandle> {
        match self {
            Self::Inline { .. } => None,
            Self::Stored { handle, .. } => Some(handle),
        }
    }
}

/// What the model is shown in place of a result held out of line.
#[must_use]
pub fn format_stored_result_output(handle: &ResultHandle, preview: &str, stored_bytes: usize) -> String {
    let handle = handle.as_str();
    let mut out = String::new();
    let _ = write!(
        out,
        "<tool_result_preview handle=\"{handle}\" stored_bytes=\"{stored_bytes}\">\n\
         {preview}\n\
         </tool_result_preview>\n\
         <tool_result_handle>{handle}</tool_result_handle>\n\
         Full result is stored outside session JSON. \
         Use read_tool_result with this handle to inspect a byte range or literal query."
    );
    out
}

/// A result kept in the transcript, cut to `max_bytes` with a line saying so.
///
/// The line is part of the budget: a cap is what the transcript can hold, and a
/// result that fills it exactly and then explains itself has gone over. When
/// even the line does not fit, the line is all that is left, because a model
/// told nothing about a missing result will act as though there was none.
#[must_use]
pub fn capped_inline_output(tool_name: &str, text: &str, max_bytes: usize) -> String {
    OutputLimit { max_bytes }.apply_named(tool_name, text).text
}

/// The two ends of a result, shown in place of the whole of it, with a line
/// between them saying how much the stored result holds that is not shown.
///
/// The end is kept as well as the start because the end of long output is
/// where its verdict usually is: the final test summary, the error that ended
/// the run.
#[must_use]
pub fn preview_text(text: &str, max_bytes: usize) -> Cow<'_, str> {
    clip_head_tail(text, max_bytes, |omitted| {
        format!("\n[... {omitted} bytes omitted from this preview; read_tool_result reads them ...]\n")
    })
    .text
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

fn digest_prefix(text: &str) -> String {
    let digest = ContentHash::of(text.as_bytes());
    trogonai_harness_types::hex::encode(&digest.as_bytes()[..8])
}

const fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

const fn is_handle_byte(byte: u8) -> bool {
    is_name_byte(byte) || byte == b'.'
}

/// Something that stopped a stored result from being written or read back.
#[derive(Debug, thiserror::Error)]
pub enum ResultStoreError {
    /// Nothing is filed under that handle.
    #[error("no stored result is held under that handle")]
    HandleNotFound,
    /// The handle does not name a stored image artifact.
    #[error("the handle does not name a stored image artifact")]
    InvalidImageHandle,
    /// What is filed under the handle is not the image artifact it was written as.
    #[error("the stored image artifact is not the one the handle names")]
    ImageArtifactChanged,
    /// What is filed under the handle is not a well-formed image artifact.
    #[error("the stored image artifact is not well formed")]
    InvalidImageArtifact,
    /// The saved command's framing is not a complete replay.
    #[error("the saved command output is not a complete replay")]
    InvalidCommandReplay,
    /// The saved command's bytes differ from the sealed handle.
    #[error("the saved command output differs from its handle")]
    CommandReplayChanged,
    /// The result exceeds what one recoverable artifact may hold.
    #[error("the result exceeds what one recoverable artifact may hold")]
    ResultTooLarge,
    /// What is filed under the handle is not the length it was recorded as.
    #[error("the stored result is not the length it was recorded as")]
    SizeMismatch,
    /// More was asked for than is ever read back in one go.
    #[error("a result that large is never read back whole")]
    SizeUnsupported,
    /// The stored result is longer than this machine can address.
    #[error("the stored result is longer than this machine can address")]
    TooLarge,
    /// A search was asked for with nothing to search for.
    #[error("a search of a stored result needs something to search for")]
    EmptyQuery,
    /// What is filed under the handle is not text.
    ///
    /// Everything the runtime files is text it wrote from a string. A file that is not
    /// has been replaced by something else since, and the byte offsets a caller
    /// asks for mean nothing in it.
    #[error("the stored result is not text")]
    NotText,
    /// The store refused.
    #[error(transparent)]
    Store(#[from] ChildStoreError),
}

impl ResultStoreError {
    /// The word a report gives this refusal.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::HandleNotFound => "ResultHandleNotFound",
            Self::InvalidImageHandle => "InvalidResultHandle",
            Self::ImageArtifactChanged => "ImageArtifactChanged",
            Self::InvalidImageArtifact => "InvalidImageArtifact",
            Self::InvalidCommandReplay => "InvalidCommandReplay",
            Self::CommandReplayChanged => "CommandReplayChanged",
            Self::ResultTooLarge => "ResultTooLarge",
            Self::SizeMismatch => "ResultSizeMismatch",
            Self::SizeUnsupported => "ResultSizeUnsupported",
            Self::TooLarge => "ResultTooLarge",
            Self::EmptyQuery => "InvalidQuery",
            Self::NotText => "ResultNotText",
            Self::Store(error) => error.name(),
        }
    }
}

fn image_handle_for(base: &ResultHandle) -> Result<ResultHandle, ResultStoreError> {
    ResultHandle::parse(&format!("image-{}", base.as_str())).map_err(|_| ResultStoreError::InvalidImageHandle)
}

/// One image as it is filed, in the order its keys are written.
#[derive(Serialize)]
struct ImageItem<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(rename = "mimeType")]
    mime_type: &'a str,
    data: &'a str,
}

fn encode_tool_images(images: &[ToolImage]) -> Result<String, ResultStoreError> {
    let mut items = Vec::with_capacity(images.len());
    for image in images {
        items.push(ImageItem {
            kind: "image",
            mime_type: &image.mime_type,
            data: &image.data,
        });
    }
    #[expect(clippy::expect_used, reason = "a list of string fields always serializes as JSON")]
    let encoded = serde_json::to_string(&items).expect("tool images serialize as JSON");
    if encoded.len() > MAX_RESULT_FRAME_BYTES {
        return Err(ResultStoreError::ResultTooLarge);
    }
    Ok(encoded)
}

/// Files tool images under a content-addressed handle derived from their JSON.
///
/// # Errors
///
/// Returns [`ResultStoreError::ResultTooLarge`] when the encoded frame exceeds
/// [`MAX_RESULT_FRAME_BYTES`], and other [`ResultStoreError`]s when the store
/// refuses the write.
pub async fn store_tool_images(
    capability: &mut SessionChildCapability,
    call_id: &str,
    tool_name: &str,
    images: &[ToolImage],
) -> Result<ResultHandle, ResultStoreError> {
    let encoded = encode_tool_images(images)?;
    let base = ResultHandle::for_call(call_id, tool_name, &encoded);
    let handle = image_handle_for(&base)?;
    store_at_handle(capability, &handle, &encoded).await?;
    Ok(handle)
}

fn managed_name(handle: &ResultHandle) -> Result<ManagedName, ResultStoreError> {
    Ok(ManagedName::new(handle.as_str())?)
}

pub(crate) fn missing_is_missing(error: ChildStoreError) -> ResultStoreError {
    match error {
        ChildStoreError::NotFound => ResultStoreError::HandleNotFound,
        other => other.into(),
    }
}

/// Reads a result back for bounded pages without holding all of it.
///
/// The length is taken once, on the way in, so a caller paging through a result
/// is paging through the one it opened rather than through whatever the file
/// has become since.
pub struct ResultReader {
    file: ManagedFile,
    size: usize,
}

impl ResultReader {
    /// How much the result holds.
    #[must_use]
    pub const fn size(&self) -> usize {
        self.size
    }

    /// At most `max_bytes` of the result, starting at `offset`.
    ///
    /// An offset at or past the end answers with nothing, which is how a caller
    /// paging forward learns it is done.
    ///
    /// # Errors
    ///
    /// Returns [`ResultStoreError`] when the host refuses the read.
    pub async fn read_page(&self, offset: usize, max_bytes: usize) -> Result<Vec<u8>, ResultStoreError> {
        if offset >= self.size || max_bytes == 0 {
            return Ok(Vec::new());
        }
        let len = max_bytes.min(self.size - offset);
        let bytes = self
            .file
            .read_range(offset as u64, len)
            .await
            .map_err(missing_is_missing)?;
        Ok(bytes)
    }
}

/// Files a result too large for the transcript, and says what it was filed as.
///
/// # Errors
///
/// Returns [`ResultStoreError`] when the store refuses the write.
pub async fn store_large_result(
    capability: &mut SessionChildCapability,
    tool_call_id: &str,
    tool_name: &str,
    text: &str,
) -> Result<ResultHandle, ResultStoreError> {
    let handle = ResultHandle::for_call(tool_call_id, tool_name, text);
    store_at_handle(capability, &handle, text).await?;
    Ok(handle)
}

pub(crate) async fn store_at_handle(
    capability: &mut SessionChildCapability,
    handle: &ResultHandle,
    text: &str,
) -> Result<(), ResultStoreError> {
    if text.len() > STORED_TEXT_MAX_BYTES {
        return Err(ResultStoreError::ResultTooLarge);
    }
    let name = managed_name(handle)?;
    capability
        .atomic_replace(ManagedChildKind::ToolResults, &name, text.as_bytes())
        .await?;
    Ok(())
}

/// A window onto a stored result, framed so the model can ask for the next one.
///
/// `start_byte` is one-based, because it is what a model was shown in the frame
/// before. A `byte_count` of zero means the usual window.
///
/// # Errors
///
/// Returns [`ResultStoreError::HandleNotFound`] when nothing is filed under the
/// handle, [`ResultStoreError::NotText`] when what is filed is not text, and
/// other [`ResultStoreError`]s when the store refuses.
pub async fn read_by_range(
    capability: &mut SessionChildCapability,
    handle: &ResultHandle,
    start_byte: usize,
    byte_count: usize,
) -> Result<String, ResultStoreError> {
    let text = read_stored_text(capability, handle).await?;
    let start = if start_byte == 0 {
        0
    } else {
        (start_byte - 1).min(text.len())
    };
    let requested = if byte_count == 0 {
        READ_DEFAULT_BYTES
    } else {
        byte_count
    }
    .min(READ_MAX_BYTES);
    let end = text.len().min(start + requested);
    let safe_start = forward_boundary(&text, start);
    let safe_end = backward_boundary(&text, end).max(safe_start);
    let window = &text[safe_start..safe_end];
    let handle = handle.as_str();
    let total = text.len();
    let mut out = String::new();
    let _ = write!(
        out,
        "<tool_result handle=\"{handle}\" start_byte=\"{}\" end_byte=\"{safe_end}\" \
         total_bytes=\"{total}\">\n{window}\n</tool_result>",
        safe_start + 1
    );
    Ok(out)
}

/// The whole of a stored result, for putting a turn back together.
///
/// The length the log recorded is checked against what is on disk before and
/// after the read, because a result that is no longer what the turn produced is
/// worse to replay than one that is missing.
///
/// # Errors
///
/// Returns [`ResultStoreError::SizeUnsupported`] when the recorded length is
/// past what is ever read back whole, [`ResultStoreError::SizeMismatch`] when
/// what is there is a different length, and other [`ResultStoreError`]s when
/// the store refuses.
pub async fn read_for_replay(
    capability: &mut SessionChildCapability,
    handle: &ResultHandle,
    expected_bytes: usize,
) -> Result<String, ResultStoreError> {
    if expected_bytes > STORED_TEXT_MAX_BYTES {
        return Err(ResultStoreError::SizeUnsupported);
    }
    let found = stat(capability, handle).await?;
    if found.size != expected_bytes as u64 {
        return Err(ResultStoreError::SizeMismatch);
    }
    let text = read_stored_text(capability, handle).await?;
    if text.len() != expected_bytes {
        return Err(ResultStoreError::SizeMismatch);
    }
    Ok(text)
}

/// Every line of a stored result that carries `query`, numbered and with the
/// `start_byte` a read of the text from that line on would take.
///
/// The query is literal text, not a pattern, and the answer stops at fifty
/// lines or at the byte ceiling, including framing and continuation details.
///
/// # Errors
///
/// Returns [`ResultStoreError::EmptyQuery`] for a query that is only spaces,
/// [`ResultStoreError::HandleNotFound`] when nothing is filed under the handle,
/// and other [`ResultStoreError`]s when the store refuses.
pub async fn search_by_query(
    capability: &mut SessionChildCapability,
    handle: &ResultHandle,
    query: &str,
) -> Result<String, ResultStoreError> {
    let trimmed = query.trim_matches([' ', '\t', '\r', '\n']);
    if trimmed.is_empty() {
        return Err(ResultStoreError::EmptyQuery);
    }
    let text = read_stored_text(capability, handle).await?;
    let displayed_query = trogonai_harness_text::prefix_by_bytes(trimmed, PREVIEW_BYTES);
    #[expect(clippy::expect_used, reason = "a string always serializes as JSON")]
    let quoted = serde_json::to_string(displayed_query).expect("a string is always JSON");
    let mut out = String::new();
    let _ = writeln!(out, "<tool_result_query handle=\"{}\">", handle.as_str());
    let _ = writeln!(out, "query: {quoted}");
    if displayed_query.len() < trimmed.len() {
        out.push_str("[query display truncated; matching uses the full query]\n");
    }

    const FOOTER: &str = "</tool_result_query>";
    let content_limit = READ_MAX_BYTES - FOOTER.len() - query_truncation_notice(usize::MAX).len();
    let mut matches = 0usize;
    let mut line_start = 0usize;
    let mut continuation = None;
    for (index, line) in text.split('\n').enumerate() {
        let start_byte = line_start + 1;
        line_start += line.len() + 1;
        if !line.contains(trimmed) {
            continue;
        }
        if matches >= SEARCH_MATCH_LIMIT {
            continuation = Some(start_byte);
            break;
        }
        matches += 1;
        let label = format!("{}|start_byte={start_byte}|", index + 1);
        let room = content_limit.saturating_sub(out.len());
        if label.len() + line.len() + 1 > room {
            let end = backward_boundary(line, room.saturating_sub(label.len() + 1));
            if end > 0 {
                let _ = writeln!(out, "{label}{}", &line[..end]);
            }
            continuation = Some(start_byte + end);
            break;
        }
        let _ = writeln!(out, "{label}{line}");
    }
    if matches == 0 {
        out.push_str("(no matches)\n");
    }
    if let Some(start_byte) = continuation {
        out.push_str(&query_truncation_notice(start_byte));
    }
    out.push_str(FOOTER);
    Ok(out)
}

fn query_truncation_notice(start_byte: usize) -> String {
    format!(
        "... [query output truncated; use start_byte={start_byte} and byte_count={READ_DEFAULT_BYTES} to read more]\n"
    )
}

/// What is known about a stored result without reading it.
///
/// # Errors
///
/// Returns [`ResultStoreError::HandleNotFound`] when nothing is filed under the
/// handle, and other [`ResultStoreError`]s when the store refuses.
pub async fn stat(
    capability: &mut SessionChildCapability,
    handle: &ResultHandle,
) -> Result<ManagedStat, ResultStoreError> {
    let name = managed_name(handle)?;
    capability
        .stat(ManagedChildKind::ToolResults, &name)
        .await
        .map_err(missing_is_missing)
}

/// Opens a stored result for bounded pages, never holding all of it.
///
/// # Errors
///
/// Returns [`ResultStoreError::HandleNotFound`] when nothing is filed under the
/// handle, [`ResultStoreError::TooLarge`] when the result is longer than this
/// machine can address, and other [`ResultStoreError`]s when the store refuses.
pub async fn open_reader(
    capability: &mut SessionChildCapability,
    handle: &ResultHandle,
) -> Result<ResultReader, ResultStoreError> {
    let name = managed_name(handle)?;
    let file = capability
        .open_file_read_only(ManagedChildKind::ToolResults, &name)
        .await
        .map_err(missing_is_missing)?;
    let size = usize::try_from(file.stat().await?.size).map_err(|_| ResultStoreError::TooLarge)?;
    Ok(ResultReader { file, size })
}

/// Takes a stored result out of the session's keeping.
///
/// # Errors
///
/// Returns [`ResultStoreError::HandleNotFound`] when nothing is filed under the
/// handle, and other [`ResultStoreError`]s when the store refuses.
pub async fn delete(capability: &mut SessionChildCapability, handle: &ResultHandle) -> Result<(), ResultStoreError> {
    let name = managed_name(handle)?;
    capability
        .delete(ManagedChildKind::ToolResults, &name)
        .await
        .map_err(missing_is_missing)
}

async fn read_stored_text(
    capability: &mut SessionChildCapability,
    handle: &ResultHandle,
) -> Result<String, ResultStoreError> {
    if command_replay_results::is_command_handle(handle.as_str()) {
        return command_replay_results::read(capability, handle).await;
    }
    let name = managed_name(handle)?;
    let file = capability
        .open_file_read_only(ManagedChildKind::ToolResults, &name)
        .await
        .map_err(missing_is_missing)?;
    let bytes = file.read_to_end(STORED_TEXT_MAX_BYTES).await?;
    String::from_utf8(bytes).map_err(|_| ResultStoreError::NotText)
}

/// A session's own keeping, as the seam a tool reads a stored result through.
///
/// A hold on the branch is taken for each read rather than kept open, because
/// what a hold caches is which directories it has opened, and a reader that
/// keeps one across a whole session goes on reading the branch it opened after
/// something else has replaced it.
pub struct SessionToolResults {
    session_dir: Arc<dyn PrivateDirHandle>,
    display_session_path: String,
    shell: Option<ShellSession>,
}

impl SessionToolResults {
    /// Reads the stored results of the session kept in this directory.
    #[must_use]
    pub fn new(session_dir: Arc<dyn PrivateDirHandle>, display_session_path: impl Into<String>) -> Self {
        Self {
            session_dir,
            display_session_path: display_session_path.into(),
            shell: None,
        }
    }

    /// Grants an opted-in shell the current session's public model settings,
    /// event log path and private recovery directory.
    #[must_use]
    pub fn with_shell_session(mut self, provider: &str, model: &str, reasoning: Option<&str>) -> Self {
        let directory = std::path::Path::new(&self.display_session_path);
        if trogonai_harness_types::path::is_absolute(directory) {
            self.shell = Some(ShellSession {
                log: directory.join(trogonai_harness_session::log_markers::EVENTS_FILE),
                provider: provider.to_owned(),
                model: model.to_owned(),
                reasoning: reasoning.map(str::to_owned),
            });
        }
        self
    }

    async fn holding(&self) -> Result<SessionChildCapability, ToolResultFailure> {
        SessionChildCapability::init(
            Arc::clone(&self.session_dir),
            &self.display_session_path,
            trogonai_harness_session::child_store::Mode::ReadOnly,
        )
        .await
        .map_err(|error| ToolResultFailure::Refused(error.name().to_owned()))
    }
}

impl std::fmt::Debug for SessionToolResults {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionToolResults")
            .field("display_session_path", &self.display_session_path)
            .finish_non_exhaustive()
    }
}

fn told(failure: ResultStoreError) -> ToolResultFailure {
    match failure {
        ResultStoreError::HandleNotFound => ToolResultFailure::HandleNotFound,
        other => ToolResultFailure::Refused(other.name().to_owned()),
    }
}

fn named(handle: &str) -> Result<ResultHandle, ToolResultFailure> {
    ResultHandle::parse(handle).map_err(|_| ToolResultFailure::Refused("InvalidHandle".to_owned()))
}

#[async_trait]
impl ToolResultStore for SessionToolResults {
    fn shell_session(&self) -> Option<&ShellSession> {
        self.shell.as_ref()
    }

    async fn bash_output_directory(&self) -> Result<(PrivateStore, std::path::PathBuf), ToolResultFailure> {
        if self.shell.is_none() {
            return Err(ToolResultFailure::Refused(
                "no private shell output directory".to_owned(),
            ));
        }
        let name = LeafName::from_static(".bash-output");
        let directory = PrivateStore::new(Arc::clone(&self.session_dir))
            .child(&name)
            .await
            .map_err(|error| ToolResultFailure::Refused(error.to_string()))?;
        let path = std::path::Path::new(&self.display_session_path).join(name.as_str());
        Ok((directory, path))
    }

    async fn read_window(
        &self,
        handle: &str,
        start_byte: usize,
        byte_count: usize,
    ) -> Result<String, ToolResultFailure> {
        let handle = named(handle)?;
        let mut capability = self.holding().await?;
        read_by_range(&mut capability, &handle, start_byte, byte_count)
            .await
            .map_err(told)
    }

    async fn search(&self, handle: &str, query: &str) -> Result<String, ToolResultFailure> {
        let handle = named(handle)?;
        let mut capability = self.holding().await?;
        search_by_query(&mut capability, &handle, query).await.map_err(told)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod store_tests;
