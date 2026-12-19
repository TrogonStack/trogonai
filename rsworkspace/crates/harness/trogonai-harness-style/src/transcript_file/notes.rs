//! Runtime-authored notices kept separate from transcript and provider text.

use trogonai_harness_contracts::ProviderError;
use trogonai_harness_types::Message;
use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind};

use super::Unusable;

pub(super) fn status(text: impl Into<String>) -> Message {
    Message::ContextNote {
        note: ContextNote {
            kind: ContextNoteKind::StepStatus,
            sources: Vec::new(),
            text: text.into(),
        },
    }
}

fn item_count(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|m| match m {
            Message::System { .. } => 0,
            Message::Assistant {
                content, tool_calls, ..
            } => usize::from(content.as_deref().is_some_and(|s| !s.is_empty())) + tool_calls.len(),
            _ => 1,
        })
        .sum()
}

fn boundary(messages: &[Message]) -> usize {
    messages
        .iter()
        .rposition(|m| matches!(m, Message::Assistant { .. }))
        .unwrap_or(messages.len())
}

fn position(messages: &[Message]) -> usize {
    messages
        .iter()
        .rposition(|m| !matches!(m, Message::ContextNote { .. }))
        .map_or(0, |i| i + 1)
}

pub(super) fn loaded(before: &[Message], messages: &mut Vec<Message>) {
    let before = item_count(&before[..boundary(before)]);
    let end = position(messages);
    let start = boundary(&messages[..end]);
    let after = item_count(&messages[..start]);
    let tail = item_count(&messages[start..end]);
    let appended = if tail == 0 {
        String::new()
    } else {
        format!("; the {tail} items of the current turn were appended after them")
    };
    messages.insert(
        end,
        status(format!(
            "[harness] loaded your edited transcript.json ({before} -> {after} items{appended})."
        )),
    );
}

pub(super) fn unreadable(bytes: &[u8], error: &Unusable, messages: &mut Vec<Message>) {
    let reason = match error {
        Unusable::Malformed(_) => syntax_diagnostic(bytes).unwrap_or_else(|| "invalid JSON".to_owned()),
        Unusable::Empty => "empty transcript".to_owned(),
        Unusable::Unsupported => "unsupported item".to_owned(),
    };
    messages.insert(
        position(messages),
        status(format!(
            "[harness] transcript.json was edited but could not be loaded ({reason}); the previous transcript is used."
        )),
    );
}

fn syntax_diagnostic(bytes: &[u8]) -> Option<String> {
    let error = serde_json::from_slice::<serde_json::Value>(bytes).err()?;
    if !error.is_eof() {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let reason = match text.trim_end().chars().next_back()? {
        '{' => "Expecting property name enclosed in double quotes",
        '[' | ':' => "Expecting value",
        _ => return None,
    };
    let line = error.line();
    let column = text.rsplit('\n').next()?.chars().count() + 1;
    let offset = text.chars().count();
    Some(format!("{reason}: line {line} column {column} (char {offset})"))
}

/// Never forward arbitrary provider text with developer authority. Reconstruct
/// only known, closed validation diagnostics from their structured fields.
pub(super) fn diagnostic(detail: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(detail).ok()?;
    let error = value.get("error")?;
    if error.get("type")? != "invalid_request_error" || error.get("code")? != "invalid_request_error" {
        return None;
    }
    let message = error.get("message")?.as_str()?;
    let safe = match message {
        "Invalid image data" => "Invalid image data".to_owned(),
        _ => {
            let (index, problem) = message.strip_prefix("input[")?.split_once("].content: ")?;
            let index = index.parse::<usize>().ok()?;
            if problem != "invalid type" {
                return None;
            }
            format!("input[{index}].content: invalid type")
        }
    };
    Some(format!(
        r#"{{"error":{{"code":"invalid_request_error","message":"{safe}","type":"invalid_request_error"}}}}"#
    ))
}

pub(super) fn refusal(error: &ProviderError) -> Option<String> {
    let (code, detail) = match error {
        ProviderError::BadRequest(detail) => (400, detail),
        ProviderError::Upstream { status, message } if matches!(status, 400 | 422) => (*status, message),
        _ => return None,
    };
    let diagnostic = diagnostic(detail)?;
    Some(format!(
        "[harness] the API rejected your edited transcript (HTTP {code}); the last accepted transcript was restored. Error: {diagnostic}"
    ))
}
