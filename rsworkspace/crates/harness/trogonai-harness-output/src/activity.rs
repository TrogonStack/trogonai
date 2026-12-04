//! The one row that says what a turn is doing while it does it.
//!
//! The elapsed counter is deliberately not wall-clock time. Time a person spends
//! answering an approval prompt is theirs, not the model's, so the clock freezes
//! while the runtime waits and the wait is excluded when it resumes.

mod constants;
pub use constants::ACTIVITY_BLINK_HALF_PERIOD;
use constants::MARKER_INDENT;

use std::fmt::Write as _;
use std::time::Duration;

use trogonai_harness_types::{ToolActivityKind, TurnTokens, UnixMillis};

use crate::compaction_activity::{
    CompactionError, Feedback as CompactionFeedback, Operation as CompactionOperation, Origin,
    Outcome as CompactionOutcome, Phase as CompactionPhase, Publication as CompactionPublication,
    Snapshot as CompactionSnapshot, Stage as CompactionStage,
};
use crate::tool_activity::{ActivityProjection, Tone};

pub use trogonai_harness_types::StreamState;

/// Selects the display clock without changing the underlying turn or its accounting.
#[must_use]
pub fn compaction_clock(stream: StreamState, operation: &CompactionOperation) -> StreamState {
    if operation.origin == Origin::Manual {
        StreamState {
            timing: trogonai_harness_types::TurnTiming {
                started: Some(UnixMillis::new(operation.started_at_ms)),
                waiting_since: None,
            },
            ..StreamState::default()
        }
    } else {
        stream
    }
}

/// What the row should say while compaction is under way, or after it ends badly.
#[must_use]
pub fn compaction_projection(
    snapshot: &CompactionSnapshot,
    stream: &StreamState,
    now: UnixMillis,
) -> ActivityProjection {
    let Some(operation) = snapshot.operation.as_ref() else {
        return ActivityProjection::None;
    };
    if !operation.visible(now) {
        return ActivityProjection::None;
    }

    match operation.phase {
        CompactionPhase::Terminal(feedback) => ActivityProjection::turn_thinking(
            compaction_feedback_label(feedback),
            match feedback.outcome {
                CompactionOutcome::Failed => Tone::Danger,
                CompactionOutcome::Busy => Tone::Warning,
                CompactionOutcome::Succeeded | CompactionOutcome::NoOp | CompactionOutcome::Cancelled => Tone::Neutral,
            },
        ),
        CompactionPhase::Preparing => thinking_with_elapsed("• Preparing compaction", stream, operation, now),
        CompactionPhase::Running(stage) => {
            let label = if stage == CompactionStage::Preparation {
                "• Preparing compaction"
            } else {
                "• Compacting"
            };
            thinking_with_elapsed(label, stream, operation, now)
        }
        CompactionPhase::Stopping(_) => thinking_with_elapsed("• Stopping compaction", stream, operation, now),
    }
}

fn thinking_with_elapsed(
    prefix: &str,
    stream: &StreamState,
    operation: &CompactionOperation,
    now: UnixMillis,
) -> ActivityProjection {
    let clock_stream = compaction_clock(stream.clone(), operation);
    let mut label = String::from(prefix);
    append_turn_elapsed(&mut label, &clock_stream, now);
    ActivityProjection::turn_thinking(label, Tone::Thinking)
}

fn compaction_feedback_label(feedback: CompactionFeedback) -> String {
    if feedback.publication == CompactionPublication::Uncertain {
        return "Compaction could not confirm saved context. Reopen the session before retrying.".to_owned();
    }
    if feedback.publication == CompactionPublication::Committed {
        return "Compaction saved context, but could not finish. Reopen the session before retrying.".to_owned();
    }
    if feedback.outcome == CompactionOutcome::Failed {
        if let Some(CompactionError::CompactionAuthenticationRejected) = feedback.err {
            return "Compaction was not started. Check authentication and try /compact again.".to_owned();
        }
        if let Some(CompactionError::ContextCapacityExceeded) = feedback.err {
            return "Context is too large to compact. Choose a model with a larger context window.".to_owned();
        }
    }
    match feedback.outcome {
        CompactionOutcome::Succeeded => String::new(),
        CompactionOutcome::NoOp => "No context to compact.".to_owned(),
        CompactionOutcome::Busy => "Wait for the active work to finish before compacting context.".to_owned(),
        CompactionOutcome::Cancelled => "Compaction cancelled. Try /compact again when ready.".to_owned(),
        CompactionOutcome::Failed if feedback.stage == CompactionStage::Preparation => {
            "Compaction was not started. Try /compact again.".to_owned()
        }
        CompactionOutcome::Failed => "Compaction failed. Try /compact again.".to_owned(),
    }
}

/// One tally in the activity summary, with the words that read it out.
struct ActivityPart {
    count: u32,
    singular: &'static str,
    plural: &'static str,
    verb: &'static str,
}

/// What the row calls the work that is under way.
fn stream_status_verb(stream: &StreamState) -> &'static str {
    match stream.last_activity_kind {
        None => "thinking",
        Some(ToolActivityKind::List) => "listing",
        Some(ToolActivityKind::Read) => "reading",
        Some(ToolActivityKind::Write) => "writing",
        Some(ToolActivityKind::Edit) => "editing",
        Some(ToolActivityKind::Command) => "running",
        Some(ToolActivityKind::Subagent) => "delegating",
        Some(ToolActivityKind::Open) => "opening",
        Some(ToolActivityKind::Ask) => "asking",
        Some(ToolActivityKind::Mcp) => "calling",
    }
}

/// The row for a turn that has started no tool, or `None` if it has.
///
/// The turn's phase supplies the word, so the same row reads `Thinking`,
/// `Generating` or `Running` without the caller deciding which.
#[must_use]
pub fn turn_label(stream: &StreamState, now: UnixMillis) -> Option<String> {
    if stream.last_activity_kind.is_some() {
        return None;
    }
    let mut label = String::from(stream.phase.marked_label());
    append_turn_elapsed(&mut label, stream, now);
    append_turn_tokens(&mut label, stream);
    Some(label)
}

/// The instant the turn clock reads.
///
/// While the runtime waits on the person the clock is frozen at the moment the wait
/// began, so time spent on an approval or a question never counts as work.
fn turn_clock_now(stream: &StreamState, now: UnixMillis) -> UnixMillis {
    match stream.timing.waiting_since {
        Some(waiting_since) if waiting_since < now => waiting_since,
        _ => now,
    }
}

/// Whether the activity marker is lit, or `None` when no turn is being timed.
///
/// Visibility is locked to the elapsed counter's clock: lit for the first half
/// of every elapsed second. It stays steady while the runtime waits on the person,
/// because a frozen clock would otherwise strand the marker dark.
#[must_use]
pub fn activity_blink_visible(stream: &StreamState, now: UnixMillis) -> Option<bool> {
    let started = stream.timing.started?;
    let elapsed = now.since(started)?;
    if stream.timing.is_waiting() {
        return Some(true);
    }
    let half_periods = elapsed.as_millis() / ACTIVITY_BLINK_HALF_PERIOD.as_millis();
    Some(half_periods.is_multiple_of(2))
}

fn append_turn_elapsed(label: &mut String, stream: &StreamState, now: UnixMillis) {
    let Some(started) = stream.timing.started else {
        return;
    };
    if now.since(started).is_none() {
        return;
    }
    let elapsed = turn_clock_now(stream, now).since(started).unwrap_or(Duration::ZERO);
    label.push_str(" (");
    write_elapsed(label, elapsed.as_secs());
    label.push(')');
}

/// Writes an elapsed duration as `1h2m3s`, dropping leading units that are
/// zero so short turns stay `5s` while long ones read `18m0s` instead of a wall
/// of seconds.
fn write_elapsed(label: &mut String, seconds: u64) {
    let secs = seconds % 60;
    let total_minutes = seconds / 60;
    let mins = total_minutes % 60;
    let hours = total_minutes / 60;
    let written = if hours > 0 {
        write!(label, "{hours}h{mins}m{secs}s")
    } else if mins > 0 {
        write!(label, "{mins}m{secs}s")
    } else {
        write!(label, "{secs}s")
    };
    written.expect("writing into a String cannot fail");
}

/// Records whether the runtime is waiting on the person, and keeps the clock honest.
///
/// The clock freezes when the wait begins, and on resume the whole wait is
/// excluded by moving the turn's start forward. Call whenever the waiting state
/// may have changed.
pub fn sync_waiting_clock(stream: &mut StreamState, waiting: bool, now: UnixMillis) {
    if waiting {
        if stream.active && stream.timing.waiting_since.is_none() {
            stream.timing.waiting_since = Some(now);
        }
        return;
    }
    let Some(waiting_since) = stream.timing.waiting_since.take() else {
        return;
    };
    if let Some(waited) = now.since(waiting_since).filter(|waited| !waited.is_zero())
        && let Some(started) = stream.timing.started
    {
        stream.timing.started = Some(started.plus(waited).unwrap_or(started));
    }
}

/// The row for a turn that has finished.
///
/// The summary keeps the marker's column without the phase word or the blink,
/// because there is no longer a phase to name and nothing left to animate.
#[must_use]
pub fn completed_turn_label(stream: &StreamState) -> String {
    match token_progress(stream.token_progress) {
        None => MARKER_INDENT.to_owned(),
        Some(progress) => format!("{MARKER_INDENT}{progress}"),
    }
}

/// The row naming the work in progress, or `None` when no turn is running.
#[must_use]
pub fn progress_label(stream: &StreamState) -> Option<String> {
    if !stream.active {
        return None;
    }
    Some(full_thinking_label(stream))
}

fn full_thinking_label(stream: &StreamState) -> String {
    let mut label = String::from(stream_status_verb(stream));

    let parts = activity_parts(stream);
    if !has_activity_parts(&parts) {
        append_turn_tokens(&mut label, stream);
        return label;
    }

    label.push_str(" | ");
    let mut first = true;
    for part in &parts {
        if part.count == 0 {
            continue;
        }
        write_activity_part(&mut label, &mut first, part);
    }

    append_turn_tokens(&mut label, stream);
    label
}

fn activity_parts(stream: &StreamState) -> [ActivityPart; 8] {
    let counted = |kind: ToolActivityKind| stream.activity.of(kind);
    [
        ActivityPart {
            count: counted(ToolActivityKind::Read),
            singular: "file",
            plural: "files",
            verb: "read",
        },
        ActivityPart {
            count: counted(ToolActivityKind::List),
            singular: "directory",
            plural: "directories",
            verb: "listed",
        },
        ActivityPart {
            count: counted(ToolActivityKind::Write),
            singular: "file",
            plural: "files",
            verb: "wrote",
        },
        ActivityPart {
            count: counted(ToolActivityKind::Edit),
            singular: "file",
            plural: "files",
            verb: "edited",
        },
        ActivityPart {
            count: counted(ToolActivityKind::Command),
            singular: "command",
            plural: "commands",
            verb: "started",
        },
        ActivityPart {
            count: counted(ToolActivityKind::Subagent),
            singular: "subagent",
            plural: "subagents",
            verb: "created",
        },
        ActivityPart {
            count: counted(ToolActivityKind::Open),
            singular: "file",
            plural: "files",
            verb: "opened",
        },
        ActivityPart {
            count: counted(ToolActivityKind::Mcp),
            singular: "MCP call",
            plural: "MCP calls",
            verb: "made",
        },
    ]
}

fn has_activity_parts(parts: &[ActivityPart]) -> bool {
    parts.iter().any(|part| part.count > 0)
}

fn write_activity_part(label: &mut String, first: &mut bool, part: &ActivityPart) {
    if !*first {
        label.push_str(", ");
    }
    *first = false;
    let noun = if part.count == 1 { part.singular } else { part.plural };
    write!(label, "{} {noun} {}", part.count, part.verb).expect("writing into a String cannot fail");
}

/// A token count in as few characters as it can be said in.
#[must_use]
pub fn format_token_count_compact(tokens: u64) -> String {
    if tokens < 1000 {
        return tokens.to_string();
    }

    let whole = tokens / 1000;
    let tenths = (tokens % 1000) / 100;
    if whole < 10 && tenths > 0 {
        return format!("{whole}.{tenths}k");
    }
    format!("{whole}k")
}

/// What a turn has spent, or `None` before it has spent anything.
#[must_use]
pub fn token_progress(progress: TurnTokens) -> Option<String> {
    let input = progress.input.value();
    let output = progress.output.value();
    if input == 0 && output == 0 {
        return None;
    }
    Some(format!(
        "(↑{} ↓{})",
        format_token_count_compact(input),
        format_token_count_compact(output)
    ))
}

fn append_turn_tokens(label: &mut String, stream: &StreamState) {
    if let Some(progress) = token_progress(stream.token_progress) {
        label.push(' ');
        label.push_str(&progress);
    }
}

#[cfg(test)]
mod tests;
