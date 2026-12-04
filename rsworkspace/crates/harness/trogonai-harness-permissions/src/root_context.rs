//! The trusted part of a conversation, bounded and written down.
//!
//! So this is a serialization with one job, and the job is exclusion. Every line
//! is a label and a value, every value is masked for secrets and escaped for a
//! terminal, and the whole thing fits in [`MAX_ROOT_USER_BYTES`] so that it can
//! be persisted beside a queued prompt and carried across a subagent boundary.
//! What did not fit is not dropped silently: an omission is a counted line, so a
//! reader can tell "the person asked nothing else" from "the person asked more
//! than fits here".

use std::borrow::Cow;
use std::fmt;

use trogonai_harness_text::{HeadRounding, HeadTailBudget, TerminalSafe, is_terminal_safe, mask_secrets};
use trogonai_harness_types::{ExecutionMemory, HistoryTurn};

mod constants;
pub use constants::MAX_ROOT_USER_BYTES;
use constants::{
    CONTENT_OMISSION_MARKER, COUNT_MARKER_RESERVE, CURRENT_LABEL, FIRST_ROOT_USER_LABEL,
    MAX_PERSISTED_PERMISSION_FEEDBACK_BYTES, MAX_SAME_TURN_PERMISSION_FEEDBACK_BYTES, OMITTED_FEEDBACK_LABEL,
    OMITTED_ROOT_USER_LABEL, RECENT_ROOT_USER_LABEL, TRUSTED_FEEDBACK_LABEL,
};

/// Why a trusted context could not be produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RootContextError {
    /// The text is not the canonical bounded format, so nothing may be read out
    /// of it. A forged label, an unterminated line, an unescaped byte and a
    /// count of zero all land here, because each is a way of writing something
    /// the format cannot mean.
    #[error("not a canonical bounded root user context")]
    NotCanonical,
    /// What must be said leaves no room to say it: the feedback to carry, plus
    /// the shortest possible request lines, is more than the ceiling allows.
    #[error("the trusted feedback leaves no room for the requests it accompanies")]
    NoRoom,
    /// There is no current request to write down.
    #[error("a root user context needs a current request")]
    NoCurrentRequest,
}

/// What a person asked for, as much of it as fits, and nothing else.
///
/// Canonical by construction: every way of getting one either validates the
/// format or produces it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootUserContext(String);

impl RootUserContext {
    /// Reads a context back, refusing anything that is not the format.
    ///
    /// The refusal is the point. This runs on text that crossed a boundary,
    /// including one where a subagent could have written it, and a label the
    /// format does not define is how a caller would smuggle in a request the
    /// person never made.
    pub fn parse(text: &str) -> Result<Self, RootContextError> {
        if is_canonical(text) {
            Ok(Self(text.to_owned()))
        } else {
            Err(RootContextError::NotCanonical)
        }
    }

    /// The request lines alone, without permission feedback.
    ///
    /// Returns nothing when the text is not canonical, because a forged or
    /// truncated context cannot be split safely.
    #[must_use]
    pub fn request_context(text: &str) -> Option<&str> {
        if is_canonical(text) {
            Some(&text[..canonical_feedback_start(text)])
        } else {
            None
        }
    }

    /// Builds the context from a verified root-user lane and the current input.
    ///
    /// Used when a session resumes with requests that were already checked,
    /// rather than replaying the whole history.
    pub fn from_verified_requests(
        current_request: &str,
        prior_root_requests: &[&str],
        evidence_complete: bool,
    ) -> Result<Self, RootContextError> {
        let mut turns: Vec<&str> = prior_root_requests.to_vec();
        if turns.is_empty() || turns.last() != Some(&current_request) {
            turns.push(current_request);
        }
        build_with_feedback(&turns, &[], usize::from(!evidence_complete), evidence_complete).map(Self)
    }

    /// Builds the context for a request about to run, from the session history.
    ///
    /// A compacted summary is never evidence of anything a person asked, so the
    /// turns behind it are counted as omitted rather than read, and the first
    /// surviving turn stops being provably the first one.
    pub fn from_history(current_request: &str, history: &[HistoryTurn]) -> Result<Self, RootContextError> {
        let mut turns: Vec<&str> = Vec::new();
        let mut feedback: Vec<&str> = Vec::new();
        let mut has_compacted_summary = false;
        let mut compacted_prefix_turns = 0;

        for turn in history {
            match turn {
                HistoryTurn::CompactedSummary(entry) => {
                    has_compacted_summary = true;
                    compacted_prefix_turns = compacted_prefix_turns.max(entry.removed_turn_count);
                    feedback.extend(
                        entry
                            .legacy
                            .permission_feedback
                            .iter()
                            .map(String::as_str)
                            .filter(|item| !item.is_empty()),
                    );
                }
                _ => {
                    if let Some(user) = turn.user() {
                        turns.push(&user.text);
                    }
                    if let Some(execution) = turn.execution() {
                        append_execution_feedback(&mut feedback, execution);
                    }
                }
            }
        }
        turns.push(current_request);

        let omitted = if has_compacted_summary {
            compacted_prefix_turns.max(1)
        } else {
            0
        };
        build_with_feedback(&turns, &feedback, omitted, !has_compacted_summary).map(Self)
    }

    /// Rewrites a queued request's context now that one more turn has finished.
    ///
    /// The serialized context is the only record of whether its first line is
    /// provably the first request of the session, so it is read back rather than
    /// recomputed: a turn that finished cannot make an unknown prefix known.
    pub fn refreshed(&self, current_request: &str, finished: &HistoryTurn) -> Result<Self, RootContextError> {
        let (HistoryTurn::Assistant(_) | HistoryTurn::Interrupted(_)) = finished else {
            return Ok(self.clone());
        };
        let finished_user = finished.user().map(|user| user.text.as_str()).unwrap_or_default();

        let prior_omitted = self.omitted_root_turns();
        let first = self.line_value(FIRST_ROOT_USER_LABEL);
        let has_unknown_prefix = first.is_none() && prior_omitted > 0;

        let mut turns: Vec<&str> = Vec::new();
        let recent = self.line_value(RECENT_ROOT_USER_LABEL);
        if let Some(first_request) = first {
            turns.push(first_request);
            if let Some(recent) = recent.filter(|recent| *recent != first_request && *recent != finished_user) {
                turns.push(recent);
            }
            if first_request != finished_user {
                turns.push(finished_user);
            }
        } else {
            if let Some(recent) = recent.filter(|recent| has_unknown_prefix && *recent != finished_user) {
                turns.push(recent);
            }
            turns.push(finished_user);
        }
        turns.push(current_request);

        let mut feedback: Vec<&str> = self.trusted_feedback().collect();
        if let Some(execution) = finished.execution() {
            append_execution_feedback(&mut feedback, execution);
        }
        build_with_feedback(&turns, &feedback, prior_omitted, !has_unknown_prefix).map(Self)
    }

    /// The same context with what a person said while answering a prompt.
    ///
    /// Only their words: a review a model wrote about the same call is evidence
    /// of nothing, and this is the projection a tool execution is judged
    /// against.
    pub fn with_permission_feedback(&self, feedback: &[String]) -> Result<Self, RootContextError> {
        let appended = build_trusted_feedback(
            &feedback.iter().map(String::as_str).collect::<Vec<_>>(),
            MAX_SAME_TURN_PERMISSION_FEEDBACK_BYTES,
        );
        if appended.is_empty() {
            return Ok(self.clone());
        }

        let feedback_start = canonical_feedback_start(&self.0);
        let merged = merge_feedback(&self.0[feedback_start..], &appended);
        let requests = &self.0[..feedback_start];
        if requests.len() + merged.len() <= MAX_ROOT_USER_BYTES {
            return Ok(Self(format!("{requests}{merged}")));
        }

        let budget = MAX_ROOT_USER_BYTES
            .checked_sub(merged.len())
            .ok_or(RootContextError::NoRoom)?;
        Ok(Self(self.rebuilt_requests(budget)? + &merged))
    }

    /// What is being asked right now.
    #[must_use]
    pub fn current_request(&self) -> &str {
        self.line_value(CURRENT_LABEL)
            .expect("a canonical context opens with the current request")
    }

    /// The whole serialized context.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// How many of the person's own turns this context could not carry.
    ///
    /// Counts a retained recent line as omitted once a newer one exists, because
    /// the rebuilt form keeps only the newest, and adds the counts already
    /// written down.
    fn omitted_root_turns(&self) -> usize {
        let mut retained_recent = false;
        let mut omitted = 0;
        for line in self.0.lines() {
            if line.starts_with(RECENT_ROOT_USER_LABEL) {
                if retained_recent {
                    omitted += 1;
                } else {
                    retained_recent = true;
                }
            } else if let Some(count) = line.strip_prefix(OMITTED_ROOT_USER_LABEL) {
                omitted += count.parse::<usize>().unwrap_or(0);
            }
        }
        omitted
    }

    fn line_value(&self, label: &str) -> Option<&str> {
        self.0.lines().find_map(|line| line.strip_prefix(label))
    }

    fn trusted_feedback(&self) -> impl Iterator<Item = &str> {
        self.0
            .lines()
            .filter_map(|line| line.strip_prefix(TRUSTED_FEEDBACK_LABEL))
            .filter(|value| !value.is_empty())
    }

    /// Rewrites the request lines to fit a smaller budget.
    fn rebuilt_requests(&self, max_bytes: usize) -> Result<String, RootContextError> {
        let current = self.current_request();
        let first = self.line_value(FIRST_ROOT_USER_LABEL);

        let mut turns: Vec<&str> = Vec::new();
        if let Some(value) = first {
            turns.push(value);
        }
        turns.extend(
            self.0
                .lines()
                .filter_map(|line| line.strip_prefix(RECENT_ROOT_USER_LABEL))
                .rev(),
        );
        turns.push(current);

        let prior_omitted = self
            .line_value(OMITTED_ROOT_USER_LABEL)
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        build_bounded(&turns, max_bytes, prior_omitted, first.is_some())
    }
}

impl fmt::Display for RootUserContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Whether text is the canonical bounded format, exactly.
///
/// Order is part of the format: the current request opens it, a provably first
/// request comes before the recent ones, and once feedback starts no request
/// line may follow. Each of those rules is what stops a second value under the
/// same label from being read as the first.
fn is_canonical(context: &str) -> bool {
    if context.is_empty() || context.len() > MAX_ROOT_USER_BYTES || !context.ends_with('\n') {
        return false;
    }

    let mut lines = context[..context.len() - 1].split('\n');
    let Some(current) = lines.next() else {
        return false;
    };
    if !canonical_text_line(current, CURRENT_LABEL) {
        return false;
    }

    let mut saw_first = false;
    let mut saw_recent = false;
    let mut saw_omitted_root = false;
    let mut feedback_started = false;
    let mut saw_omitted_feedback = false;
    for line in lines {
        if line.starts_with(FIRST_ROOT_USER_LABEL) {
            if feedback_started
                || saw_first
                || saw_recent
                || saw_omitted_root
                || !canonical_text_line(line, FIRST_ROOT_USER_LABEL)
            {
                return false;
            }
            saw_first = true;
        } else if line.starts_with(RECENT_ROOT_USER_LABEL) {
            if feedback_started || saw_omitted_root || !canonical_text_line(line, RECENT_ROOT_USER_LABEL) {
                return false;
            }
            saw_recent = true;
        } else if line.starts_with(OMITTED_ROOT_USER_LABEL) {
            if feedback_started || saw_omitted_root || !canonical_count_line(line, OMITTED_ROOT_USER_LABEL) {
                return false;
            }
            saw_omitted_root = true;
        } else if line.starts_with(TRUSTED_FEEDBACK_LABEL) {
            if saw_omitted_feedback || !canonical_text_line(line, TRUSTED_FEEDBACK_LABEL) {
                return false;
            }
            feedback_started = true;
        } else if line.starts_with(OMITTED_FEEDBACK_LABEL) {
            if saw_omitted_feedback || !canonical_count_line(line, OMITTED_FEEDBACK_LABEL) {
                return false;
            }
            feedback_started = true;
            saw_omitted_feedback = true;
        } else {
            return false;
        }
    }
    true
}

fn canonical_text_line(line: &str, label: &str) -> bool {
    line.strip_prefix(label)
        .is_some_and(|value| !value.is_empty() && is_terminal_safe(value.as_bytes()))
}

/// A count line says how much was left out, so zero is not a thing it can say.
fn canonical_count_line(line: &str, label: &str) -> bool {
    line.strip_prefix(label).is_some_and(|value| {
        !value.starts_with('0')
            && value.bytes().all(|byte| byte.is_ascii_digit())
            && value.parse::<usize>().is_ok_and(|count| count > 0)
    })
}

fn append_execution_feedback<'m>(feedback: &mut Vec<&'m str>, execution: &'m ExecutionMemory) {
    for step in &execution.tool_steps {
        for result in &step.tool_results {
            feedback.extend(
                result
                    .permission_feedback
                    .iter()
                    .map(String::as_str)
                    .filter(|item| !item.is_empty()),
            );
        }
    }
}

/// Masks secrets, then escapes what is left for a terminal.
///
/// Both, in that order, because a secret that has been escaped is still a
/// secret, and this text is written to a session file and read back by a model.
fn encoded(raw: &str) -> String {
    let masked = mask_secrets(raw);
    TerminalSafe::encode(masked.as_str().as_bytes(), usize::MAX).into_string()
}

/// Where the feedback lines begin, or the end when there are none.
fn canonical_feedback_start(context: &str) -> usize {
    let mut start = context.len();
    for label in [TRUSTED_FEEDBACK_LABEL, OMITTED_FEEDBACK_LABEL] {
        if let Some(index) = context.find(&format!("\n{label}")) {
            start = start.min(index + 1);
        }
    }
    start
}

struct RequiredAnchorBudgets {
    current: usize,
    first: usize,
    recent: usize,
}

/// Splits anchor capacity evenly, then redistributes what a short anchor left.
fn required_anchor_budgets(
    current_len: usize,
    first_len: Option<usize>,
    recent_len: Option<usize>,
    capacity: usize,
) -> RequiredAnchorBudgets {
    let lengths = [Some(current_len), first_len, recent_len];
    let mut budgets = [0usize; 3];
    let present_count = lengths.iter().filter(|length| length.is_some()).count();
    if present_count == 0 {
        return RequiredAnchorBudgets {
            current: 0,
            first: 0,
            recent: 0,
        };
    }

    let initial_share = capacity / present_count;
    let mut used = 0;
    for (index, maybe_length) in lengths.iter().enumerate() {
        if let Some(length) = maybe_length {
            budgets[index] = (*length).min(initial_share);
            used += budgets[index];
        }
    }

    let mut remaining = capacity.saturating_sub(used);
    while remaining > 0 {
        let unfinished_count = lengths
            .iter()
            .zip(budgets)
            .filter(|(maybe_length, budget)| maybe_length.is_some_and(|length| *budget < length))
            .count();
        if unfinished_count == 0 {
            break;
        }
        let share = (remaining / unfinished_count).max(1);
        for (maybe_length, budget) in lengths.iter().zip(&mut budgets) {
            if let Some(length) = maybe_length {
                let added = (length - *budget).min(share).min(remaining);
                *budget += added;
                remaining -= added;
                if remaining == 0 {
                    break;
                }
            }
        }
    }

    RequiredAnchorBudgets {
        current: budgets[0],
        first: budgets[1],
        recent: budgets[2],
    }
}

fn head_tail(text: &str, max_content_bytes: usize) -> Cow<'_, str> {
    HeadTailBudget {
        max_content_bytes,
        marker: CONTENT_OMISSION_MARKER,
        head_rounding: HeadRounding::Up,
    }
    .apply(text)
}

/// The requests followed by the feedback, both inside the one ceiling.
fn build_with_feedback(
    turns: &[&str],
    feedback: &[&str],
    prior_omitted_root_turns: usize,
    first_root_user_is_proven: bool,
) -> Result<String, RootContextError> {
    let feedback = build_trusted_feedback(feedback, MAX_PERSISTED_PERMISSION_FEEDBACK_BYTES);
    let requests = build_bounded(
        turns,
        MAX_ROOT_USER_BYTES - feedback.len(),
        prior_omitted_root_turns,
        first_root_user_is_proven,
    )?;
    let context = requests + &feedback;
    debug_assert!(context.len() <= MAX_ROOT_USER_BYTES);
    Ok(context)
}

/// The request lines: what is being asked, the first thing ever asked, and as
/// many of the most recent asks as there is room for.
///
/// The oldest request is kept beside the newest deliberately. A classifier
/// judging "was this authorized" needs the standing instruction the session
/// opened with as much as the sentence just typed, and the middle of a
/// conversation is the part it can most afford to lose.
fn build_bounded(
    turns: &[&str],
    max_bytes: usize,
    prior_omitted_root_turns: usize,
    first_root_user_is_proven: bool,
) -> Result<String, RootContextError> {
    let latest = encoded(turns.last().copied().unwrap_or_default());
    if latest.is_empty() {
        return Err(RootContextError::NoCurrentRequest);
    }
    let first = (first_root_user_is_proven && turns.len() > 1)
        .then(|| encoded(turns[0]))
        .filter(|text| !text.is_empty());

    let first_turn_count = usize::from(first.is_some());
    let recent_total = turns.len().saturating_sub(1 + first_turn_count);
    let has_recent = recent_total > 0;
    let newest_recent = if has_recent {
        Some(encoded(turns[turns.len() - 2]))
    } else {
        None
    }
    .filter(|text| !text.is_empty());

    let omitted_after_required =
        recent_total.saturating_sub(usize::from(newest_recent.is_some())) + prior_omitted_root_turns;
    let anchor_overhead = CURRENT_LABEL.len()
        + 1
        + first.as_ref().map_or(0, |_| FIRST_ROOT_USER_LABEL.len() + 1)
        + newest_recent.as_ref().map_or(0, |_| RECENT_ROOT_USER_LABEL.len() + 1);
    let recent_marker_reserve = if omitted_after_required > 0 {
        COUNT_MARKER_RESERVE
    } else {
        0
    };
    let anchor_content_budget = max_bytes
        .checked_sub(anchor_overhead + recent_marker_reserve)
        .ok_or(RootContextError::NoRoom)?;
    let budgets = required_anchor_budgets(
        latest.len(),
        first.as_ref().map(String::len),
        newest_recent.as_ref().map(String::len),
        anchor_content_budget,
    );

    let mut out = String::new();
    out.push_str(CURRENT_LABEL);
    out.push_str(&head_tail(&latest, budgets.current));
    out.push('\n');
    if let Some(first_text) = first.as_ref() {
        out.push_str(FIRST_ROOT_USER_LABEL);
        out.push_str(&head_tail(first_text, budgets.first));
        out.push('\n');
    }
    if let Some(recent_text) = newest_recent.as_ref() {
        out.push_str(RECENT_ROOT_USER_LABEL);
        out.push_str(&head_tail(recent_text, budgets.recent));
        out.push('\n');
    }

    let mut selected_recent = usize::from(newest_recent.is_some());
    let mut history_index = if turns.len() > 1 { turns.len() - 2 } else { 0 };
    while history_index > first_turn_count {
        history_index -= 1;
        let older_turns_remaining = history_index - first_turn_count;
        let omission_reserve = if older_turns_remaining > 0 || prior_omitted_root_turns > 0 {
            COUNT_MARKER_RESERVE
        } else {
            0
        };
        let used = out.len();
        let entry_overhead = RECENT_ROOT_USER_LABEL.len() + 1;
        if used + entry_overhead + CONTENT_OMISSION_MARKER.len() + omission_reserve > max_bytes {
            break;
        }
        let text = encoded(turns[history_index]);
        if text.is_empty() {
            continue;
        }
        let content_budget = max_bytes - used - entry_overhead - omission_reserve;
        out.push_str(RECENT_ROOT_USER_LABEL);
        out.push_str(&head_tail(&text, content_budget));
        out.push('\n');
        selected_recent += 1;
    }

    let omitted_recent = recent_total - selected_recent + prior_omitted_root_turns;
    if omitted_recent > 0 {
        out.push_str(OMITTED_ROOT_USER_LABEL);
        out.push_str(&omitted_recent.to_string());
        out.push('\n');
    }
    debug_assert!(out.len() <= max_bytes);
    Ok(out)
}

/// The feedback lines, newest first, with a count for what did not fit.
fn build_trusted_feedback(feedback: &[&str], max_bytes: usize) -> String {
    let mut out = String::new();
    let mut selected = 0;
    for (index, item) in feedback.iter().enumerate().rev() {
        let omission_reserve = if index > 0 { COUNT_MARKER_RESERVE } else { 0 };
        let text = encoded(item);
        if text.is_empty() {
            continue;
        }
        let used = out.len();
        let overhead = TRUSTED_FEEDBACK_LABEL.len() + 1;
        if used + overhead + CONTENT_OMISSION_MARKER.len() + omission_reserve > max_bytes {
            break;
        }
        out.push_str(TRUSTED_FEEDBACK_LABEL);
        out.push_str(&head_tail(&text, max_bytes - used - overhead - omission_reserve));
        out.push('\n');
        selected += 1;
    }
    let omitted = feedback.len() - selected;
    if omitted > 0 {
        out.push_str(OMITTED_FEEDBACK_LABEL);
        out.push_str(&omitted.to_string());
        out.push('\n');
    }
    debug_assert!(out.len() <= max_bytes);
    out
}

/// Joins two feedback blocks, keeping every line and summing the counts.
fn merge_feedback(existing: &str, appended: &str) -> String {
    let mut out = String::new();
    let mut omitted: usize = 0;
    for block in [existing, appended] {
        for line in block.lines() {
            if line.is_empty() {
                continue;
            }
            if line.starts_with(TRUSTED_FEEDBACK_LABEL) {
                out.push_str(line);
                out.push('\n');
            } else if let Some(count) = line.strip_prefix(OMITTED_FEEDBACK_LABEL) {
                omitted = omitted.saturating_add(count.parse::<usize>().unwrap_or(0));
            }
        }
    }
    if omitted > 0 {
        out.push_str(OMITTED_FEEDBACK_LABEL);
        out.push_str(&omitted.to_string());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests;
