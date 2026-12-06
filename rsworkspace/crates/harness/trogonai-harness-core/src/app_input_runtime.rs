//! Application-level terminal input composition.
//!
//! The focused runtimes live in lower crates: decoding in `trogonai-harness-tui`, approval and submission in `trogonai-harness-interaction`, interruption in `trogonai-harness-agent`, and transcript, subagent, and terminal-takeover coordination in this crate.

pub use crate::constants::{CTRL_G_UPGRADE_BYTE, FILE_PICKER_COMPLETION_CAP};
use trogonai_harness_gateway::Capabilities;
use trogonai_harness_input::ShortcutAction;
use trogonai_harness_types::{ModelId, ReasoningEffort};

/// Resume failure categories visible to the session picker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResumeFailureCause {
    /// Another process owns the session.
    SessionBusy,
    /// The authority marker cannot yet be read atomically.
    AuthorityBoundaryUnavailable,
    /// The commit marker cannot yet be read atomically.
    CommitBoundaryUnavailable,
    /// Any other resume failure.
    Other,
}

/// Maps a resume failure onto the stable picker presentation.
#[must_use]
pub const fn classify_resume_failure(cause: ResumeFailureCause) -> trogonai_harness_session::ResumeFailure {
    match cause {
        ResumeFailureCause::SessionBusy => trogonai_harness_session::ResumeFailure::OpenElsewhere,
        ResumeFailureCause::AuthorityBoundaryUnavailable | ResumeFailureCause::CommitBoundaryUnavailable => {
            trogonai_harness_session::ResumeFailure::BeingUpdated
        }
        ResumeFailureCause::Other => trogonai_harness_session::ResumeFailure::Unavailable,
    }
}

/// A complete explicit `/model` selection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExplicitModelSelection {
    /// Selected model.
    pub model: ModelId,
    /// Selected reasoning effort.
    pub effort: ReasoningEffort,
    /// Whether the lower-latency mode was selected.
    pub fast_mode: bool,
    /// Whether the command explicitly carried a speed token.
    pub has_fast_mode_token: bool,
}

/// Result of recognizing an explicit `/model` selection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExplicitModelSelectionParse {
    /// The input is not a complete explicit selection.
    None,
    /// The input has the explicit-selection shape but is malformed.
    Invalid,
    /// A syntactically complete selection.
    Selection(ExplicitModelSelection),
}

/// Parses `/model <id> <effort> [normal|fast]`.
///
/// Recognition and invalidity intentionally differ. A bare command and an
/// unknown effort remain available to the ordinary model picker, while an
/// extra token is an invalid explicit selection.
#[must_use]
pub fn parse_explicit_model_selection(input: &str) -> ExplicitModelSelectionParse {
    let trimmed = trim_input_boundaries(input);
    let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "/model") else {
        return ExplicitModelSelectionParse::None;
    };
    if rest.is_empty() || !rest.starts_with([' ', '\t']) {
        return ExplicitModelSelectionParse::None;
    }

    let tokens: Vec<_> = rest
        .split([' ', '\t', '\r', '\n'])
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.len() < 2 {
        return ExplicitModelSelectionParse::None;
    }
    if tokens.len() > 3 {
        return ExplicitModelSelectionParse::Invalid;
    }
    let Ok(model) = ModelId::new(tokens[0]) else {
        return ExplicitModelSelectionParse::Invalid;
    };
    let Ok(effort) = tokens[1].parse() else {
        return ExplicitModelSelectionParse::None;
    };
    let (fast_mode, has_fast_mode_token) = match tokens.get(2) {
        None => (false, false),
        Some(token) if token.eq_ignore_ascii_case("fast") => (true, true),
        Some(token) if token.eq_ignore_ascii_case("normal") => (false, true),
        Some(_) => return ExplicitModelSelectionParse::Invalid,
    };
    ExplicitModelSelectionParse::Selection(ExplicitModelSelection {
        model,
        effort,
        fast_mode,
        has_fast_mode_token,
    })
}

/// Validates a parsed explicit selection against resolved model capabilities.
#[must_use]
pub fn validate_explicit_model_selection(
    parsed: ExplicitModelSelectionParse,
    capabilities: &Capabilities,
) -> ExplicitModelSelectionParse {
    let ExplicitModelSelectionParse::Selection(selection) = parsed else {
        return parsed;
    };
    if !capabilities.reasoning().allows(&selection.effort)
        || capabilities.features().fast_mode != selection.has_fast_mode_token
    {
        return ExplicitModelSelectionParse::Invalid;
    }
    ExplicitModelSelectionParse::Selection(selection)
}

/// Whether a composer shortcut can change a visible queued draft.
#[must_use]
pub const fn shortcut_may_mutate_queued_draft(action: ShortcutAction) -> bool {
    !matches!(
        action,
        ShortcutAction::Move(_) | ShortcutAction::SelectAll | ShortcutAction::CopySelection | ShortcutAction::Redraw
    )
}

/// Whether a shortcut can delete an empty visible queued draft.
#[must_use]
pub const fn shortcut_deletes_queued_draft(action: ShortcutAction) -> bool {
    matches!(
        action,
        ShortcutAction::DeleteBackward
            | ShortcutAction::DeleteForward
            | ShortcutAction::DeleteWordLeft
            | ShortcutAction::DeleteWhitespaceWordLeft
            | ShortcutAction::DeleteWordRight
            | ShortcutAction::DeleteToLineStart
            | ShortcutAction::DeleteToLineEnd
    )
}

fn trim_input_boundaries(input: &str) -> &str {
    input.trim_matches([' ', '\t', '\r', '\n'])
}

fn strip_prefix_ignore_ascii_case<'input>(input: &'input str, prefix: &str) -> Option<&'input str> {
    let candidate = input.get(..prefix.len())?;
    candidate.eq_ignore_ascii_case(prefix).then(|| &input[prefix.len()..])
}

#[cfg(test)]
#[path = "app_input_runtime_tests.rs"]
mod tests;
