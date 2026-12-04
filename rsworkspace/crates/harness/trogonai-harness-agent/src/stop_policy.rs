//! The one restart the runtime refuses to make on the model's behalf.
//!
//! A background command that is no longer running still appears in the turn's
//! context, as a record of what it was and where its log is. A model reading
//! that record and asked whether the command is still alive tends to answer by
//! starting it again. This refuses that call and answers from the record
//! instead, unless the person asked for the restart in so many words.

use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_types::{Message, ToolCall};

pub use crate::constants::BACKGROUND_TRACE_SCOPE;
use crate::constants::{
    COMMAND_PREFIX, LOG_PREFIX, NON_LIVE_HISTORY_MARKER, RESTART_REFUSALS, RESTART_REQUESTS, RESTART_WORD,
    STATE_PREFIX, TRIMMED,
};

/// One dead command as the runtime context recorded it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NonLiveBackgroundCommand<'context> {
    command: &'context str,
    log_path: &'context str,
    state: &'context str,
}

/// What to tell the model instead of running the call, if the call is that one.
///
/// `None` means the call is nothing to do with a dead background command, or
/// that the person asked for it, and it should be dispatched as usual.
#[must_use]
pub fn blocked_non_live_background_restart(
    messages: &[Message],
    call: &ToolCall,
    prompt: &str,
    tracer: &Tracer,
) -> Option<String> {
    let command = terminal_start_command(call)?;
    if prompt_explicitly_requests_background_start(prompt) {
        return None;
    }
    let context = find_non_live_background_context(messages, &command)?;
    let (log_path, state) = (context.log_path, context.state);
    trace_log!(
        tracer,
        BACKGROUND_TRACE_SCOPE,
        "blocked restart of non-live background command state={state} log={log_path}"
    );
    Some(format!(
        "Blocked restarting non-live background command from history. Runtime context says command={}; log={}; state={}. Answer from that state unless the user explicitly asks to start it again.",
        context.command, context.log_path, context.state
    ))
}

/// The command a terminal call is asking to start, if that is what it asks.
fn terminal_start_command(call: &ToolCall) -> Option<String> {
    if call.name.as_str() != "terminal" {
        return None;
    }
    let arguments: serde_json::Value = serde_json::from_str(&call.arguments_json).ok()?;
    if arguments.get("action").and_then(serde_json::Value::as_str)? != "start" {
        return None;
    }
    Some(arguments.get("command").and_then(serde_json::Value::as_str)?.to_owned())
}

/// The record of that command in the turn's runtime context, if it is there.
fn find_non_live_background_context<'context>(
    messages: &'context [Message],
    command: &str,
) -> Option<NonLiveBackgroundCommand<'context>> {
    let wanted = command.trim_matches(TRIMMED);
    messages
        .iter()
        .filter_map(system_content)
        .filter(|content| content.contains(NON_LIVE_HISTORY_MARKER))
        .find_map(|content| recorded_commands(content).find(|recorded| recorded.command == wanted))
}

fn system_content(message: &Message) -> Option<&str> {
    match message {
        Message::System { content, .. } => Some(content.as_str()),
        _ => None,
    }
}

/// Every `- command=...; log=...; state=...` line in one context message.
fn recorded_commands(content: &str) -> impl Iterator<Item = NonLiveBackgroundCommand<'_>> {
    let mut rest = content;
    std::iter::from_fn(move || {
        let entry = rest.find(COMMAND_PREFIX).map(|at| &rest[at..])?;
        let entry = &entry[COMMAND_PREFIX.len()..];
        let (command, entry) = entry.split_once(LOG_PREFIX)?;
        let (log_path, entry) = entry.split_once(STATE_PREFIX)?;
        let (state, remainder) = entry.split_once('\n').unwrap_or((entry, ""));
        rest = remainder;
        Some(NonLiveBackgroundCommand {
            command: command.trim_matches(TRIMMED),
            log_path: log_path.trim_matches(TRIMMED),
            state: state.trim_matches(TRIMMED),
        })
    })
}

/// Whether the prompt asked for the command to be started.
///
/// A prompt that says not to outranks every phrase that says to, because the
/// two appear together constantly: "is it still running? do not restart it".
fn prompt_explicitly_requests_background_start(prompt: &str) -> bool {
    let lowered = prompt.to_ascii_lowercase();
    if RESTART_REFUSALS.iter().any(|refusal| lowered.contains(refusal)) {
        return false;
    }
    contains_word(&lowered, RESTART_WORD) || RESTART_REQUESTS.iter().any(|request| lowered.contains(request))
}

/// Whether `needle`, already lowercase, appears in `lowered` on its own.
fn contains_word(lowered: &str, needle: &str) -> bool {
    lowered.match_indices(needle).any(|(at, _)| {
        let bytes = lowered.as_bytes();
        let before_ends_a_word = at > 0 && is_word_byte(bytes[at - 1]);
        let after = at + needle.len();
        let after_starts_a_word = after < bytes.len() && is_word_byte(bytes[after]);
        !before_ends_a_word && !after_starts_a_word
    })
}

const fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

#[cfg(test)]
mod tests;
