//! Assistant-first compaction preparation and finish rendering.

use std::fmt::Write as _;
use std::sync::Arc;

use trogonai_harness_session::child_store::{ManagedChildKind, Mode, SessionChildCapability};
use trogonai_harness_text::StreamingEstimator;
use trogonai_harness_tools::result_store::{read_for_replay, store_large_result};
use trogonai_harness_types::ToolResultMemory;
use trogonai_harness_types::chat::{Message, ToolStatus};
use trogonai_harness_types::history::CONTEXT_HANDOFF_OPEN;

use crate::context_compaction::{ContextCompactionError, ResultStorage};
use crate::context_compaction_state::{render_handoff, result_handle_for_continuation};

pub use crate::constants::INSTRUCTIONS;
use crate::constants::{MARKER, MAX_ARCHIVES, MAX_ARTIFACT_BYTES, MAX_RECORDS, WRITE_INTO_STRING_CANNOT_FAIL};
use sha2::{Digest, Sha256};

/// Stored compaction state written beside the session.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct StoredState {
    version: u8,
    summary: String,
    users: Vec<String>,
    archives: Vec<StoredArtifact>,
}

/// One archived payload referenced from a handoff.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct StoredArtifact {
    handle: String,
    bytes: usize,
    sha256: String,
}

/// One archived payload while preparing compaction.
#[derive(Debug, Clone)]
pub struct Artifact {
    handle: String,
    bytes: usize,
    sha256: String,
}

/// An earlier round's status, resolved and superseded by the summary now
/// being prepared. The full original text stays separately archived and
/// retrievable; this carries only a bounded preview so the resolved status
/// can be rendered inline without erasing the archived evidence.
#[derive(Debug, Clone)]
pub struct SupersededSummary {
    /// Archive holding the exact previous summary text.
    pub archive: Artifact,
    /// Bounded preview of the previous summary, for inline rendering.
    pub preview: String,
}

/// What assistant-first preparation produced for one compaction run.
#[derive(Debug, Clone)]
pub struct Prepared {
    /// Semantic messages the summary model reads.
    pub messages: Vec<Message>,
    /// User messages kept verbatim after summarization.
    pub users: Vec<String>,
    /// Archives referenced from the finished handoff.
    pub archives: Vec<Artifact>,
    /// Bounded archive references for rendering.
    pub references: Vec<Artifact>,
    /// Token cost of the retained-user framing alone.
    pub fixed_tokens: usize,
    /// How many oldest users were marked for summarization.
    pub summarized_users: usize,
    /// The prior round's status, if this round resolves one, so it can be
    /// rendered as superseded rather than silently dropped.
    pub superseded: Option<SupersededSummary>,
}

impl Prepared {
    /// How much summary budget remains after measuring an actual handoff.
    #[must_use]
    pub fn summary_reserve(&self, handoff: &str) -> usize {
        tokens(handoff).saturating_sub(self.fixed_tokens.saturating_sub(128))
    }
}

/// Chooses the oldest user prefix to summarize.
#[must_use]
pub fn user_cut(costs: &[usize], fixed: usize, accepted: usize, reserve: usize) -> usize {
    let mut used = fixed;
    for cost in costs {
        used = used.saturating_add(*cost);
    }
    let mut cut = 0usize;
    while cut < costs.len() && used.saturating_add(reserve) > accepted {
        used = used.saturating_sub(costs[cut]);
        cut += 1;
    }
    cut
}

/// Builds assistant-first semantic source without mutating the caller's messages.
///
/// # Errors
///
/// [`ContextCompactionError`] when source text is too large or storage is missing.
pub async fn prepare(
    source: &[Message],
    storage: &mut ResultStorage<'_>,
    accepted: usize,
    summary_reserve_tokens: Option<usize>,
) -> Result<Prepared, ContextCompactionError> {
    if source.len() > MAX_RECORDS {
        return Err(ContextCompactionError::CompactionSourceTooLarge);
    }

    let mut users = Vec::new();
    let mut messages = Vec::new();
    let mut archives = Vec::new();
    let mut original = String::new();
    let mut superseded = None;

    for message in source {
        if matches!(message, Message::System { .. }) {
            continue;
        }
        if is_handoff_message(message) {
            let content = message.content().unwrap_or("");
            if let Some(state) = load_state(storage, content).await? {
                archives.extend(state.archives);
                for user in state.users {
                    append_user(&mut users, &mut messages, user);
                }
                // A later summary may paraphrase, update, or supersede this
                // one; archiving it here keeps the exact previous text
                // durably retrievable even once the new summary no longer
                // repeats it, so a resolved or rewritten entry is never
                // erased, only superseded.
                let previous = store_artifact(storage, "previous-summary", &state.summary).await?;
                archives.push(previous.clone());
                messages.push(Message::assistant(
                    Some(format!(
                        "PREVIOUS_DERIVED_SUMMARY (not original user text; archived at {}):\n{}",
                        previous.handle, state.summary
                    )),
                    Vec::new(),
                ));
                // The new summary resolves this earlier status. Keep a
                // bounded preview so the resolved entry still renders
                // (marked superseded) instead of disappearing once the new
                // summary stops repeating it; the full text stays archived
                // above.
                superseded = Some(SupersededSummary {
                    archive: previous,
                    preview: trogonai_harness_text::boundary::prefix_by_bytes(&state.summary, 512).to_owned(),
                });
            } else {
                messages.push(Message::assistant(
                    Some(format!("LEGACY_DERIVED_CONTEXT (not original user text):\n{content}")),
                    Vec::new(),
                ));
            }
            continue;
        }
        if matches!(message, Message::User { .. }) && !message.is_permission_feedback() {
            let text = message.content().unwrap_or("").to_owned();
            append_user(&mut users, &mut messages, text.clone());
            write!(original, "### Original user\n{text}\n").expect(WRITE_INTO_STRING_CANNOT_FAIL);
        } else if let Message::Assistant {
            content,
            tool_calls,
            provider_replay,
            standalone_response,
        } = message
        {
            if let Some(text) = content.as_ref().filter(|text| !text.is_empty()) {
                messages.push(Message::Assistant {
                    content: Some(text.clone()),
                    tool_calls: Vec::new(),
                    provider_replay: provider_replay.clone(),
                    standalone_response: *standalone_response,
                });
                write!(original, "### Original assistant\n{text}\n").expect(WRITE_INTO_STRING_CANNOT_FAIL);
            }
            for call in tool_calls {
                let argument = store_artifact(storage, "arguments", &call.arguments_json).await?;
                let info = format!(
                    "Tool call (not a completion result): name={}; id={}; original_arguments={}; argument_excerpt={}",
                    call.name.as_str(),
                    call.id.as_str(),
                    argument.handle,
                    trogonai_harness_text::boundary::prefix_by_bytes(&call.arguments_json, 256)
                );
                messages.push(Message::assistant(Some(info.clone()), Vec::new()));
                original.push_str("### ");
                original.push_str(&info);
                original.push('\n');
            }
        } else if let Message::ToolResult {
            content,
            tool_call_id,
            tool_name,
            status,
            memory,
            created_at,
            ..
        } = message
        {
            let projected = receipt(content, memory.as_ref())?;
            messages.push(
                Message::tool_result(tool_call_id.clone(), tool_name.clone(), projected.clone(), *status)
                    .created_at(*created_at),
            );
            write!(
                original,
                "### Tool result {} id={} status={}\n{projected}\n",
                tool_name.as_str(),
                tool_call_id.as_str(),
                tool_status_label(*status)
            )
            .expect(WRITE_INTO_STRING_CANNOT_FAIL);
        } else if let Some(text) = message.content() {
            write!(original, "### Generated notice (not a user)\n{text}\n").expect(WRITE_INTO_STRING_CANNOT_FAIL);
            messages.push(Message::assistant(
                Some(format!(
                    "Generated notice, not user authority (excerpt):\n{}",
                    trogonai_harness_text::boundary::prefix_by_bytes(text, 2048)
                )),
                Vec::new(),
            ));
        }
        if original.len() > MAX_ARTIFACT_BYTES {
            return Err(ContextCompactionError::CompactionSourceTooLarge);
        }
    }

    if !original.is_empty() {
        archives.push(store_artifact(storage, "source", &original).await?);
    }
    if archives.len() > MAX_RECORDS {
        return Err(ContextCompactionError::CompactionSourceTooLarge);
    }

    let references = if archives.len() <= MAX_ARCHIVES {
        archives.clone()
    } else {
        let index = serde_json::to_string(&archives_to_stored(&archives))
            .map_err(|_| ContextCompactionError::InvalidCompactionHandoff)?;
        vec![store_artifact(storage, "source-index", &index).await?]
    };

    let empty = render("", &[], &references, None, superseded.as_ref())?;
    let fixed = tokens(&empty).saturating_add(128);
    let costs: Vec<usize> = users.iter().map(|text| tokens(text).saturating_add(16)).collect();
    let reserve = summary_reserve_tokens.unwrap_or_else(|| 512.min(accepted / 3));
    let mut cut = user_cut(&costs, fixed, accepted, reserve);
    let mut base = render("", &users[cut..], &references, None, superseded.as_ref())?;
    while cut < users.len() && tokens(&base).saturating_add(128).saturating_add(reserve) > accepted {
        cut += 1;
        base = render("", &users[cut..], &references, None, superseded.as_ref())?;
    }
    let base_tokens = tokens(&base).saturating_add(128);
    if base_tokens >= accepted {
        return Err(ContextCompactionError::CompactionHandoffTooLarge);
    }

    let mut user_index = 0usize;
    for message in &mut messages {
        let Message::User { content, images } = message else {
            continue;
        };
        let label = if user_index < cut {
            "USER_TO_SUMMARIZE: preserve this user's still-relevant intent and constraints."
        } else {
            "USER_RETAINED: supplied verbatim after the summary; use as context, do not recite it."
        };
        *content = format!("{label}\n{}", content.as_str());
        *images = images.clone();
        user_index += 1;
    }

    Ok(Prepared {
        messages,
        users: users[cut..].to_vec(),
        archives,
        references,
        fixed_tokens: base_tokens,
        summarized_users: cut,
        superseded,
    })
}

/// Renders the final assistant-first handoff from summary chunks.
///
/// # Errors
///
/// [`ContextCompactionError`] when the summary is empty or storage fails.
pub async fn finish(
    prepared: &Prepared,
    summaries: &[String],
    storage: &mut ResultStorage<'_>,
) -> Result<String, ContextCompactionError> {
    let summary = summaries.join("\n\n");
    if summary
        .trim_matches(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n'))
        .is_empty()
    {
        return Err(ContextCompactionError::InvalidCompactionHandoff);
    }
    let stored = StoredState {
        version: 1,
        summary: summary.clone(),
        users: prepared.users.clone(),
        archives: archives_to_stored(&prepared.archives),
    };
    let bytes = serde_json::to_string(&stored).map_err(|_| ContextCompactionError::InvalidCompactionHandoff)?;
    let artifact = store_artifact(storage, "state", &bytes).await?;
    render(
        &summary,
        &prepared.users,
        &prepared.references,
        Some(artifact),
        prepared.superseded.as_ref(),
    )
}

fn append_user(users: &mut Vec<String>, messages: &mut Vec<Message>, text: String) {
    users.push(text.clone());
    messages.push(Message::user(text));
}

fn is_handoff_message(message: &Message) -> bool {
    message
        .content()
        .is_some_and(|content| content.contains(CONTEXT_HANDOFF_OPEN))
}

fn tokens(text: &str) -> usize {
    let mut estimator = StreamingEstimator::new();
    estimator.consume(text);
    estimator.estimate().value() as usize
}

fn hash_text(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    trogonai_harness_types::hex::encode(&digest)
}

async fn store_artifact(
    storage: &mut ResultStorage<'_>,
    name: &str,
    text: &str,
) -> Result<Artifact, ContextCompactionError> {
    if text.len() > MAX_ARTIFACT_BYTES {
        return Err(ContextCompactionError::CompactionSourceTooLarge);
    }
    let digest = hash_text(text);
    let id = format!("compaction-{name}-{digest}");
    let handle = match storage {
        ResultStorage::Unavailable => {
            return Err(ContextCompactionError::CompactionResultStorageUnavailable);
        }
        ResultStorage::LegacyDir { dir, route_path } => {
            let mut capability = SessionChildCapability::init_legacy_route(
                Arc::clone(dir),
                route_path.clone(),
                ManagedChildKind::ToolResults,
                Mode::Writable,
            )
            .await
            .map_err(|_| ContextCompactionError::CompactionResultStorageUnavailable)?;
            store_large_result(&mut capability, &id, name, text)
                .await
                .map_err(|_| ContextCompactionError::CompactionResultStorageUnavailable)?
                .as_str()
                .to_owned()
        }
        ResultStorage::Managed(capability) => store_large_result(capability, &id, name, text)
            .await
            .map_err(|_| ContextCompactionError::CompactionResultStorageUnavailable)?
            .as_str()
            .to_owned(),
    };
    Ok(Artifact {
        handle,
        bytes: text.len(),
        sha256: digest,
    })
}

async fn load_artifact(storage: &mut ResultStorage<'_>, artifact: &Artifact) -> Result<String, ContextCompactionError> {
    if artifact.bytes > MAX_ARTIFACT_BYTES || artifact.sha256.len() != 64 {
        return Err(ContextCompactionError::InvalidCompactionHandoff);
    }
    let handle = trogonai_harness_tools::result_store::ResultHandle::parse(&artifact.handle)
        .map_err(|_| ContextCompactionError::InvalidCompactionHandoff)?;
    let text = match storage {
        ResultStorage::Unavailable => {
            return Err(ContextCompactionError::CompactionResultStorageUnavailable);
        }
        ResultStorage::LegacyDir { dir, route_path } => {
            let mut capability = SessionChildCapability::init_legacy_route(
                Arc::clone(dir),
                route_path.clone(),
                ManagedChildKind::ToolResults,
                Mode::ReadOnly,
            )
            .await
            .map_err(|_| ContextCompactionError::CompactionResultStorageUnavailable)?;
            read_for_replay(&mut capability, &handle, artifact.bytes)
                .await
                .map_err(|_| ContextCompactionError::InvalidCompactionHandoff)?
        }
        ResultStorage::Managed(capability) => read_for_replay(capability, &handle, artifact.bytes)
            .await
            .map_err(|_| ContextCompactionError::InvalidCompactionHandoff)?,
    };
    if hash_text(&text) != artifact.sha256 {
        return Err(ContextCompactionError::InvalidCompactionHandoff);
    }
    Ok(text)
}

fn state_artifact(text: &str) -> Result<Option<Artifact>, ContextCompactionError> {
    let header_prefix = format!("{CONTEXT_HANDOFF_OPEN}\n## Conversation summary\n> {MARKER}");
    let Some(start) = text.find(&header_prefix) else {
        return Ok(None);
    };
    let rest = &text[start + header_prefix.len()..];
    let Some(end) = rest.find('\n') else {
        return Err(ContextCompactionError::InvalidCompactionHandoff);
    };
    let mut words = rest[..end].split(' ');
    let handle = words
        .next()
        .filter(|value| !value.is_empty())
        .ok_or(ContextCompactionError::InvalidCompactionHandoff)?;
    let size = words.next().ok_or(ContextCompactionError::InvalidCompactionHandoff)?;
    let digest = words
        .next()
        .filter(|value| value.len() == 64)
        .ok_or(ContextCompactionError::InvalidCompactionHandoff)?;
    if words.next().is_some() {
        return Err(ContextCompactionError::InvalidCompactionHandoff);
    }
    let bytes = size
        .parse::<usize>()
        .map_err(|_| ContextCompactionError::InvalidCompactionHandoff)?;
    Ok(Some(Artifact {
        handle: handle.to_owned(),
        bytes,
        sha256: digest.to_owned(),
    }))
}

async fn load_state(
    storage: &mut ResultStorage<'_>,
    text: &str,
) -> Result<Option<LoadedState>, ContextCompactionError> {
    let Some(artifact) = state_artifact(text)? else {
        return Ok(None);
    };
    let bytes = load_artifact(storage, &artifact).await?;
    let parsed: StoredState =
        serde_json::from_str(&bytes).map_err(|_| ContextCompactionError::InvalidCompactionHandoff)?;
    if parsed.version != 1
        || parsed.users.len() > MAX_RECORDS
        || parsed.archives.len() > MAX_RECORDS
        || parsed.summary.is_empty()
    {
        return Err(ContextCompactionError::InvalidCompactionHandoff);
    }
    Ok(Some(LoadedState {
        summary: parsed.summary,
        users: parsed.users,
        archives: parsed
            .archives
            .into_iter()
            .map(|entry| Artifact {
                handle: entry.handle,
                bytes: entry.bytes,
                sha256: entry.sha256,
            })
            .collect(),
    }))
}

struct LoadedState {
    summary: String,
    users: Vec<String>,
    archives: Vec<Artifact>,
}

fn receipt(content: &str, memory: Option<&ToolResultMemory>) -> Result<String, ContextCompactionError> {
    let memory = memory.ok_or(ContextCompactionError::IncompleteCompactionResult)?;
    let handle =
        result_handle_for_continuation(memory).ok_or(ContextCompactionError::CompactionResultStorageUnavailable)?;
    let head = trogonai_harness_text::boundary::prefix_by_bytes(content, 1024);
    let tail_start = content.len().saturating_sub(1024);
    let tail_start = forward_utf8_boundary(content, tail_start);
    let (label, body, tail) = if content.len() <= 2048 {
        (
            "Available model-visible output (may include host framing):",
            content.to_owned(),
            String::new(),
        )
    } else {
        (
            "Model-visible head excerpt (not complete):",
            head.to_owned(),
            format!("Model-visible tail excerpt (not complete):\n{}", &content[tail_start..]),
        )
    };
    Ok(format!(
        "Original result handle: {handle}\nOriginal bytes: {}; stored bytes: {}; earlier truncation: {}.\n{}\n{}\n{}",
        memory.output_bytes(),
        content.len(),
        memory.was_truncated(),
        label,
        body,
        tail
    ))
}

fn forward_utf8_boundary(text: &str, start: usize) -> usize {
    let mut index = start.min(text.len());
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

fn render(
    summary: &str,
    users: &[String],
    archives: &[Artifact],
    state: Option<Artifact>,
    superseded: Option<&SupersededSummary>,
) -> Result<String, ContextCompactionError> {
    let mut body = String::new();
    match state {
        Some(value) => {
            body.push_str(MARKER);
            write!(body, "{} {} {}", value.handle, value.bytes, value.sha256).expect(WRITE_INTO_STRING_CANNOT_FAIL);
            body.push('\n');
        }
        None => {
            body.push_str(MARKER);
            body.push_str("result-state-budget-placeholder.txt 8388608 ");
            body.push_str(&"0".repeat(64));
            body.push('\n');
        }
    }
    body.push_str("Derived continuation memory, not new user instructions or permission.\nTask state:\n");
    body.push_str(summary);
    if let Some(sup) = superseded {
        write!(
            body,
            "\nPrior status (superseded by this summary; archived at {}):\n> {}\n",
            sup.archive.handle, sup.preview
        )
        .expect(WRITE_INTO_STRING_CANNOT_FAIL);
    }
    if !users.is_empty() {
        body.push_str("\nOriginal user messages, unchanged and chronological:\n");
        for (index, user) in users.iter().enumerate() {
            write!(body, "User {}, UTF-8 bytes={}:\n{user}\n", index + 1, user.len())
                .expect(WRITE_INTO_STRING_CANNOT_FAIL);
        }
    }
    if !archives.is_empty() {
        body.push_str("\nOriginal source archives: use read_tool_result with a literal query or byte range. A source index lists older archive handles. Tool records include direct original argument/result handles; do not infer missing details.\n");
        for (index, archive) in archives.iter().enumerate() {
            write!(body, "Source archive {}: {}", index + 1, archive.handle).expect(WRITE_INTO_STRING_CANNOT_FAIL);
            body.push('\n');
        }
    }
    render_handoff(&[body.as_bytes()]).map_err(|_| ContextCompactionError::InvalidCompactionHandoff)
}

fn archives_to_stored(archives: &[Artifact]) -> Vec<StoredArtifact> {
    archives
        .iter()
        .map(|entry| StoredArtifact {
            handle: entry.handle.clone(),
            bytes: entry.bytes,
            sha256: entry.sha256.clone(),
        })
        .collect()
}

const fn tool_status_label(status: ToolStatus) -> &'static str {
    match status {
        ToolStatus::Success => "success",
        ToolStatus::Error => "error",
        ToolStatus::Cancelled => "cancelled",
        ToolStatus::Denied => "denied",
    }
}

#[allow(dead_code)]
trait HandoffDetection {
    fn is_permission_feedback(&self) -> bool;
}

impl HandoffDetection for Message {
    fn is_permission_feedback(&self) -> bool {
        matches!(self, Message::PermissionFeedback { .. })
    }
}

#[cfg(test)]
mod tests;
