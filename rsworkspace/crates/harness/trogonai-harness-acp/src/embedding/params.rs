//! Typed request params the embedding sends through the ACP dispatcher.

use serde::Serialize;
use serde_json::Value;

/// Serializes params. Every type here is plain strings, numbers and booleans, so it cannot fail.
fn to_value<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or_default()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Initialize {
    protocol_version: u8,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionId<'a> {
    session_id: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PromptParams<'a, P: Serialize> {
    session_id: &'a str,
    prompt: P,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PromptWithMeta<'a, P: Serialize, M: Serialize> {
    session_id: &'a str,
    prompt: P,
    #[serde(rename = "_meta")]
    meta: Meta<M>,
}

#[derive(Serialize)]
struct Meta<M: Serialize> {
    trogonai: M,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ResumeFlags {
    journal_resume: bool,
    continue_recovery: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FreshOutputFlags {
    journal_resume: bool,
    continue_recovery: bool,
    fresh_output: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InputIdFlag<'a> {
    journal_input_id: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RerunFlags<'a> {
    journal_resume: bool,
    continue_recovery: bool,
    journal_rerun: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SelectedOutcome<'a> {
    outcome: Selected<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Selected<'a> {
    outcome: &'static str,
    option_id: &'a str,
}

/// Params of the `initialize` request.
pub(super) fn initialize() -> Value {
    to_value(&Initialize { protocol_version: 1 })
}

/// Params of the `session/load` request.
pub(super) fn load(session_id: &str) -> Value {
    to_value(&SessionId { session_id })
}

/// Params of the `session/new` request: an empty object.
pub(super) fn open() -> Value {
    Value::Object(serde_json::Map::new())
}

/// Params of a plain prompt.
pub(super) fn prompt(session_id: &str, blocks: Vec<Value>) -> Value {
    to_value(&PromptParams {
        session_id,
        prompt: blocks,
    })
}

/// Params of an explicit resume.
pub(super) fn resume(session_id: &str) -> Value {
    to_value(&PromptWithMeta {
        session_id,
        prompt: [(); 0],
        meta: Meta {
            trogonai: ResumeFlags {
                journal_resume: true,
                continue_recovery: true,
            },
        },
    })
}

/// Params of a resume in a host that holds none of the turn's earlier output.
pub(super) fn resume_fresh(session_id: &str) -> Value {
    to_value(&PromptWithMeta {
        session_id,
        prompt: [(); 0],
        meta: Meta {
            trogonai: FreshOutputFlags {
                journal_resume: true,
                continue_recovery: true,
                fresh_output: true,
            },
        },
    })
}

/// Params that run a retained pending prompt.
pub(super) fn run_pending(session_id: &str, blocks: &Value, input_id: &str) -> Value {
    to_value(&PromptWithMeta {
        session_id,
        prompt: blocks,
        meta: Meta {
            trogonai: InputIdFlag {
                journal_input_id: input_id,
            },
        },
    })
}

/// Params that rerun one ambiguous tool call.
pub(super) fn rerun_tool(session_id: &str, call_id: &str) -> Value {
    to_value(&PromptWithMeta {
        session_id,
        prompt: [(); 0],
        meta: Meta {
            trogonai: RerunFlags {
                journal_resume: true,
                continue_recovery: true,
                journal_rerun: call_id,
            },
        },
    })
}

/// The answer that selects a permission option.
pub(super) fn selected(option_id: &str) -> Value {
    to_value(&SelectedOutcome {
        outcome: Selected {
            outcome: "selected",
            option_id,
        },
    })
}

#[cfg(test)]
mod tests;
