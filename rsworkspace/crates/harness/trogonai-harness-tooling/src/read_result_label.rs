//! Naming a `read_tool_result` call after what it reads.
//!
//! A saved result is named by a handle the person never sees, so the row for
//! reading it back says what the handle stands for: the command whose output
//! it holds, the text searched for, or the images being reloaded. The runtime
//! finds the call that saved the handle and passes its label in as `source`;
//! without one the row keeps a generic noun.

use serde_json::Value;
use trogonai_harness_contracts::read_tool_result::{classify_handle_normalization, is_image_result_handle};
use trogonai_harness_contracts::{CallPresentation, LabelArgKind};
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_types::ToolActivityKind;

mod constants;
use constants::{MAX_QUERY_LABEL_BYTES, REPLAY_PREFIXES};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading<'a> {
    Range,
    Query(&'a str),
    Images,
}

#[derive(Debug, Clone, Copy)]
struct Request<'a> {
    handle: &'a str,
    reading: Reading<'a>,
}

impl<'a> Request<'a> {
    fn of(arguments: &'a Value) -> Option<Self> {
        let handle = arguments.get("handle")?.as_str()?.trim_matches([' ', '\t', '\r', '\n']);
        if handle.is_empty() {
            return None;
        }
        let reading = if is_image_result_handle(handle) {
            Reading::Images
        } else {
            match arguments.get("query").and_then(Value::as_str) {
                Some(query) if !query.is_empty() => Reading::Query(query),
                _ => Reading::Range,
            }
        };
        Some(Self { handle, reading })
    }

    fn reads_command_output(&self) -> bool {
        REPLAY_PREFIXES.iter().any(|prefix| self.handle.starts_with(prefix))
    }

    fn output_noun(&self, command: &'static str, other: &'static str) -> &'static str {
        if self.reads_command_output() { command } else { other }
    }
}

/// How a call reads, or [`None`] when its arguments name no handle.
#[must_use]
pub fn presentation(arguments: &Value) -> Option<CallPresentation> {
    let request = Request::of(arguments)?;
    let (running, completed, default) = match request.reading {
        Reading::Range => (
            "Reading",
            "Read",
            request.output_noun("more command output", "more output"),
        ),
        Reading::Query(_) => (
            "Searching",
            "Searched",
            request.output_noun("command output", "saved output"),
        ),
        Reading::Images => ("Reloading", "Reloaded", "saved images"),
    };
    Some(
        CallPresentation::new(ToolActivityKind::Read)
            .labelled(running, completed)
            .naming(LabelArgKind::None, default),
    )
}

/// The saved output a call reads, with the suffix the store expects restored.
#[must_use]
pub fn requested_handle(arguments: &Value) -> Option<String> {
    let request = Request::of(arguments)?;
    Some(classify_handle_normalization(request.handle).apply())
}

/// The row text for what a call reads, or [`None`] when the default from
/// [`presentation`] already says it.
///
/// `source` must be terminal-safe.
#[must_use]
pub fn display_target(arguments: &Value, source: Option<&str>) -> Option<String> {
    let request = Request::of(arguments)?;
    match request.reading {
        Reading::Range => source.map(|name| format!("more output from {name}")),
        Reading::Query(query) => {
            let query = TerminalSafe::encode(query.as_bytes(), MAX_QUERY_LABEL_BYTES);
            let query = query.as_str();
            Some(match source {
                Some(name) => format!("{name} output for \"{query}\""),
                None => format!(
                    "{} for \"{query}\"",
                    request.output_noun("command output", "saved output")
                ),
            })
        }
        Reading::Images => None,
    }
}

#[cfg(test)]
mod tests;
