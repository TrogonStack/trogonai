//! The one result object a headless run ends with.
//!
//! It carries the keys `docs/reference/headless-output.md` promises for
//! `trogonai-agent ask`, built here from the events the guest streamed, so a
//! script reads either surface the same way.

use serde_json::{Map, Value};
use trogonai_harness_output::session_event::{EventEnvelope, SessionEvent, TextOrigin};
use trogonai_harness_types::TurnTokens;
use trogonai_harness_types::lifecycle::TurnPresentationOutcome;
use trogonai_harness_types::result::ToolOutcomeKind;

use crate::json_object::{object, object_map};

/// How a headless run ended, as the process exit status a script branches on.
///
/// The `embed` world does not yet tell auth, provider or step-limit failures
/// apart from any other, so those report [`Self::Failed`]; `ask`'s 3, 4 and 6
/// arrive with the outcome that carries them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadlessExit {
    /// The turn completed.
    Success,
    /// The turn failed, the guest reported an error, or the run could not start.
    Failed,
    /// A flag or the prompt was unusable; no turn ran.
    Usage,
    /// The turn paused with work a later run can resume.
    Paused,
    /// `--max-duration` elapsed and the run was cancelled.
    TimedOut,
    /// SIGINT cancelled the run.
    Interrupted,
    /// SIGTERM cancelled the run.
    Terminated,
}

impl HeadlessExit {
    /// The process exit status, the same numbers `ask` uses.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Success => 0,
            Self::Failed => 1,
            Self::Usage => 2,
            Self::Paused => 5,
            Self::TimedOut => 124,
            Self::Interrupted => 130,
            Self::Terminated => 143,
        }
    }

    /// The `error` value a result reports for this ending, if any.
    #[must_use]
    pub const fn error_name(self) -> Option<&'static str> {
        match self {
            Self::Success | Self::Paused => None,
            Self::Failed => Some("Failed"),
            Self::Usage => Some("InvalidArguments"),
            Self::TimedOut => Some("TimedOut"),
            Self::Interrupted | Self::Terminated => Some("Interrupted"),
        }
    }
}

/// One tool call as the result reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ToolCall {
    call_id: String,
    name: String,
    outcome: Option<ToolOutcomeKind>,
}

/// What a run's events add up to.
#[derive(Debug, Default)]
pub struct RunSummary {
    output: String,
    /// Where the text after the last tool call starts in `output`.
    final_start: usize,
    session_id: String,
    steps: Vec<u64>,
    tool_calls: Vec<ToolCall>,
    usage: TurnTokens,
    outcome: Option<TurnPresentationOutcome>,
    error: Option<String>,
}

impl RunSummary {
    /// Folds one envelope into the summary.
    pub fn record(&mut self, envelope: &EventEnvelope) {
        match &envelope.event {
            SessionEvent::TextChunk {
                origin: TextOrigin::Assistant,
                text,
            } => self.output.push_str(text),
            SessionEvent::ToolStarted { call_id, tool_name, .. } => {
                self.final_start = self.output.len();
                if !self.tool_calls.iter().any(|call| call.call_id == call_id.as_str()) {
                    self.tool_calls.push(ToolCall {
                        call_id: call_id.as_str().to_owned(),
                        name: tool_name.as_str().to_owned(),
                        outcome: None,
                    });
                }
            }
            SessionEvent::ToolFinished { call_id, outcome, .. } => {
                self.final_start = self.output.len();
                if let Some(call) = self.tool_calls.iter_mut().find(|call| call.call_id == call_id.as_str()) {
                    call.outcome = Some(*outcome);
                }
            }
            SessionEvent::TurnPhase { step_id, .. } => {
                if !self.steps.contains(&step_id.get()) {
                    self.steps.push(step_id.get());
                }
            }
            // Each usage event is the turn's running total, not an increment.
            SessionEvent::TokenUsage { tokens } => self.usage = *tokens,
            SessionEvent::TurnFinished { outcome } => self.outcome = Some(*outcome),
            SessionEvent::Error { message } => self.error = Some(message.clone()),
            SessionEvent::TextChunk { .. }
            | SessionEvent::ReasoningChunk { .. }
            | SessionEvent::ToolOutput { .. }
            | SessionEvent::PermissionRequested { .. }
            | SessionEvent::Compaction { .. } => {}
        }
    }

    /// Records the session the guest opened.
    pub fn set_session_id(&mut self, id: &str) {
        id.clone_into(&mut self.session_id);
    }

    /// The assistant's text so far.
    #[must_use]
    pub fn output(&self) -> &str {
        &self.output
    }

    /// The failure the run reported, if any.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Records a failure the events themselves did not carry.
    pub fn fail(&mut self, message: impl Into<String>) {
        self.error.get_or_insert_with(|| message.into());
    }

    /// Whether the turn has reported how it ended.
    #[must_use]
    pub const fn finished(&self) -> bool {
        self.outcome.is_some()
    }

    /// How the run ended when nothing outside the turn stopped it.
    #[must_use]
    pub fn exit(&self) -> HeadlessExit {
        match self.outcome {
            Some(TurnPresentationOutcome::Completed) if self.error.is_none() => HeadlessExit::Success,
            Some(TurnPresentationOutcome::Paused) => HeadlessExit::Paused,
            _ => HeadlessExit::Failed,
        }
    }

    /// The result object, under `exit`, with `model` as the run asked for it.
    #[must_use]
    pub fn to_json(&self, exit: HeadlessExit, model: &str) -> Map<String, Value> {
        let mut root = object_map([
            ("output", Value::from(self.output.as_str())),
            ("final_output", Value::from(&self.output[self.final_start..])),
            ("exit_code", Value::from(exit.code())),
            ("model", Value::from(model)),
            ("resolved_provider", Value::from("host")),
            ("session_id", Value::from(self.session_id.as_str())),
            ("steps", Value::from(self.steps.len())),
            (
                "tool_calls",
                Value::Array(self.tool_calls.iter().map(tool_call_json).collect::<Vec<_>>()),
            ),
            (
                "usage",
                object([
                    ("input_tokens", Value::from(self.usage.input.value())),
                    ("output_tokens", Value::from(self.usage.output.value())),
                ]),
            ),
        ]);
        if let Some(name) = exit.error_name() {
            root.insert("error".to_owned(), Value::from(name));
        }
        if let Some(message) = &self.error {
            root.insert("error_message".to_owned(), Value::from(message.as_str()));
        }
        root
    }
}

/// `ask`'s `status` for a call: `success` for one that completed, `error`
/// for one that was denied, cancelled or failed, and `unknown` for one that
/// may have run without reporting how it ended.
#[expect(
    clippy::expect_used,
    reason = "a JSON value built from strings and maps always serializes"
)]
fn tool_call_json(call: &ToolCall) -> Value {
    let status = match call.outcome {
        Some(ToolOutcomeKind::Completed) => "success",
        Some(ToolOutcomeKind::Deferred) => "deferred",
        Some(ToolOutcomeKind::Unknown) => "unknown",
        Some(ToolOutcomeKind::Denied | ToolOutcomeKind::Cancelled | ToolOutcomeKind::Failed) | None => "error",
    };
    object([
        ("name", Value::from(call.name.as_str())),
        ("status", Value::from(status)),
        ("call_id", Value::from(call.call_id.as_str())),
        (
            "outcome",
            serde_json::to_value(call.outcome).expect("a tool outcome serializes"),
        ),
    ])
}

/// One stdout line holding `root`, tagged `"type":"result"` first when it
/// ends a `stream-json` run, the same as `ask`.
#[must_use]
#[expect(
    clippy::expect_used,
    reason = "a JSON value built from strings and maps always serializes"
)]
pub fn result_line(root: Map<String, Value>, stream: bool) -> String {
    let root = if stream {
        let mut tagged = Map::new();
        tagged.insert("type".to_owned(), Value::from("result"));
        tagged.extend(root);
        tagged
    } else {
        root
    };
    let mut line = serde_json::to_string(&Value::Object(root)).expect("json values serialize infallibly");
    line.push('\n');
    line
}

#[cfg(test)]
mod tests;
