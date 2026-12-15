//! Corrections to carried history after a provider validation error.

use std::collections::BTreeSet;

use super::notes;
use trogonai_harness_contracts::ProviderError;
use trogonai_harness_types::{Message, Provenance, ToolStatus};

const MISSING_OUTPUT: &str = "[harness] this tool call has no result: the agent process stopped before it returned";
const MISSING_PAIR_ERRORS: &[&str] = &[
    "no tool output found for function call",
    "must be followed by tool messages responding to each",
    "`tool_use` ids were found without `tool_result` blocks",
    "number of function response parts",
    "not the same number of function calls and responses",
];

pub(super) fn correct(error: &ProviderError, sent: &[Message], response_notes: bool) -> Option<Vec<Message>> {
    let (status, detail) = match error {
        ProviderError::BadRequest(detail) => (400, detail),
        ProviderError::Upstream { status, message } if matches!(status, 400 | 422) => (*status, message),
        _ => return None,
    };
    let lower = detail.to_ascii_lowercase();
    if status == 400 && MISSING_PAIR_ERRORS.iter().any(|pattern| lower.contains(pattern)) {
        return pair_calls(sent, response_notes);
    }
    if lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| matches!(word, "image" | "vision" | "multimodal"))
    {
        return strip_images(sent, response_notes, status, detail);
    }
    None
}

fn pair_calls(sent: &[Message], response_notes: bool) -> Option<Vec<Message>> {
    let mut answered = sent
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult { tool_call_id, .. } => Some(tool_call_id),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let mut repaired = Vec::new();
    let mut pending = Vec::new();
    for message in sent {
        match message {
            Message::Assistant { tool_calls, .. } if !tool_calls.is_empty() => {
                for call in tool_calls {
                    if matches!(call.provenance, Provenance::Local) && answered.insert(&call.id) {
                        pending.push(Message::tool_result(
                            call.id.clone(),
                            call.name.clone(),
                            MISSING_OUTPUT,
                            ToolStatus::Error,
                        ));
                    }
                }
            }
            Message::ToolResult { .. } => {}
            _ => repaired.append(&mut pending),
        }
        repaired.push(message.clone());
    }
    repaired.append(&mut pending);
    let count = repaired.len() - sent.len();
    if count == 0 {
        return None;
    }
    repaired.push(if response_notes {
        notes::status(format!("[harness] {count} tool call(s) had no result because the agent process stopped before they returned; each got an error result. Re-run them if still needed."))
    } else {
        Message::user(format!("[harness] {count} tool call(s) were missing results. Error results were added without executing those calls."))
    });
    Some(repaired)
}

fn strip_images(sent: &[Message], response_notes: bool, status: u16, detail: &str) -> Option<Vec<Message>> {
    let mut repaired = sent.to_vec();
    let mut removed = false;
    for message in &mut repaired {
        if let Message::User { content, images } = message
            && !images.is_empty()
        {
            for _ in images.drain(..) {
                content.push_str(if response_notes {
                    "[harness] an attached image was removed because the API rejected it as invalid image data]"
                } else {
                    "[harness] the API rejected an attached image and it was removed."
                });
            }
            removed = true;
        }
    }
    if !removed {
        return None;
    }
    if response_notes {
        let mut note = format!(
            "[harness] the API rejected an attached image (HTTP {status}), so every image attached so far was removed from your transcript. Inspect such files with bash before viewing them."
        );
        if let Some(diagnostic) = notes::diagnostic(detail) {
            note.push_str(" Error: ");
            note.push_str(&diagnostic);
        }
        repaired.push(notes::status(note));
    } else {
        repaired.push(Message::user("[harness] Image attachments were removed after the API rejected them. Inspect the files before viewing them again."));
    }
    Some(repaired)
}
