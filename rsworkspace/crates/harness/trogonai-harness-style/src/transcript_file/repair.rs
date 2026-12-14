//! Corrections to carried history after a provider validation error.

use std::collections::BTreeSet;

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

pub(super) fn correct(error: &ProviderError, sent: &[Message]) -> Option<Vec<Message>> {
    let (status, detail) = match error {
        ProviderError::BadRequest(detail) => (400, detail),
        ProviderError::Upstream { status, message } if matches!(status, 400 | 422) => (*status, message),
        _ => return None,
    };
    let lower = detail.to_ascii_lowercase();
    if status == 400 && MISSING_PAIR_ERRORS.iter().any(|pattern| lower.contains(pattern)) {
        return pair_calls(sent);
    }
    if lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| matches!(word, "image" | "vision" | "multimodal"))
    {
        return strip_images(sent);
    }
    None
}

fn pair_calls(sent: &[Message]) -> Option<Vec<Message>> {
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
    repaired.push(Message::user(format!(
        "[harness] {count} tool call(s) were missing results. Error results were added without executing those calls."
    )));
    Some(repaired)
}

fn strip_images(sent: &[Message]) -> Option<Vec<Message>> {
    let mut repaired = sent.to_vec();
    let mut removed = false;
    for message in &mut repaired {
        if let Message::User { content, images } = message
            && !images.is_empty()
        {
            for _ in images.drain(..) {
                content.push_str("[harness] the API rejected an attached image and it was removed.");
            }
            removed = true;
        }
    }
    if !removed {
        return None;
    }
    repaired.push(Message::user("[harness] Image attachments were removed after the API rejected them. Inspect the files before viewing them again."));
    Some(repaired)
}
