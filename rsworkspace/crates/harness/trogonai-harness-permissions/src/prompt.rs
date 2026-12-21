//! What a person is shown when a call has to be asked about, and what they say.
//!
//! The string a rule is matched against and the string a person reads are two
//! different values, and this module is the boundary between them. A prompt
//! shows `src/main.rs` because that is the part of `/home/me/work/src/main.rs`
//! that carries the decision; a rule stores the absolute form because a relative
//! path means a different file from a different working directory. Confusing the
//! two in either direction is how an approval comes to cover something nobody
//! looked at.

use std::path::Path;

use trogonai_harness_contracts::command_from_permission_identity;
use trogonai_harness_workspace::WorkspaceRoot;

use crate::target::{CallTarget, TargetKind};

mod constants;
pub use constants::YOLO_WARNING;

/// What a person answered when asked about a call.
///
/// `permissionDecisionFromIndex` is the evidence that the two halves are separate, because it
/// can never return either of them. Those two live on `DenialReason` here, and this enum is
/// only what a person can say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PromptAnswer {
    /// Allow this call, and ask again next time.
    Once,
    /// Allow this call, and remember the answer for the rest of the session.
    Always,
    /// Refuse this call.
    Deny,
}

impl PromptAnswer {
    /// The answer a surface's nth choice stands for.
    ///
    /// The unsafe direction of this default is the one that does nothing.
    #[must_use]
    pub const fn from_index(index: u8) -> Self {
        match index {
            0 => Self::Once,
            1 => Self::Always,
            _ => Self::Deny,
        }
    }

    /// Whether this answer refuses the call.
    #[must_use]
    pub const fn is_denied(self) -> bool {
        matches!(self, Self::Deny)
    }

    /// Whether this answer should be recorded as a session grant.
    #[must_use]
    pub const fn is_remembered(self) -> bool {
        matches!(self, Self::Always)
    }
}

/// What a person answered, and anything they typed alongside it.
///
/// Here the answer owns its text.
///
/// Empty feedback is no feedback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptResponse {
    answer: PromptAnswer,
    feedback: Option<String>,
}

impl PromptResponse {
    /// An answer, with the note that came with it if there was one.
    #[must_use]
    pub fn new(answer: PromptAnswer, feedback: Option<String>) -> Self {
        Self {
            answer,
            feedback: feedback.filter(|text| !text.is_empty()),
        }
    }

    /// What the person said.
    #[must_use]
    pub const fn answer(&self) -> PromptAnswer {
        self.answer
    }

    /// What they typed alongside it.
    #[must_use]
    pub fn feedback(&self) -> Option<&str> {
        self.feedback.as_deref()
    }

    /// Takes the note, leaving the answer behind.
    #[must_use]
    pub fn into_feedback(self) -> Option<String> {
        self.feedback
    }
}

/// A target as a person is shown it.
///
/// Distinct from [`CallTarget`], which is the string the rules are matched
/// against, and deliberately not convertible back into one. A grant stored from
/// a display string would be scoped to a relative path, and a relative path
/// names a different file from a different directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetDisplay(String);

impl TargetDisplay {
    /// How a target is shown when asking about the call that named it.
    ///
    /// A target is shown according to what the rules were matched against. A
    /// target that is neither a path nor a command is shown as it stands, which
    /// covers a tool name and a domain.
    #[must_use]
    pub fn for_policy(root: &WorkspaceRoot, target: &CallTarget, kind: TargetKind) -> Self {
        match kind {
            TargetKind::CommandCwd => Self::command(root, target.as_str()),
            kind if kind.is_path() => Self::path(root, target.as_str()),
            _ => Self(target.as_str().to_owned()),
        }
    }

    /// A path, shown relative to the workspace when it is inside it.
    ///
    /// The workspace root itself is shown as `.` rather than as the empty
    /// string, which is what a person reading a prompt about the whole workspace
    /// needs to see something rather than nothing.
    #[must_use]
    pub fn path(root: &WorkspaceRoot, target: &str) -> Self {
        let relative = root.relativize(Path::new(target));
        if relative.as_os_str().is_empty() {
            return Self(".".to_owned());
        }
        Self(relative.display().to_string())
    }

    /// A command target, shown as the directory it runs in and the command.
    ///
    /// A target with no `::` in it is not a command target and is shown as it
    /// stands, rather than guessed at.
    ///
    /// The command half is unwrapped out of the encoded form a shell command
    /// with a chosen profile is stored under, because a person approving a
    /// command has to read the command rather than the key it is remembered by.
    #[must_use]
    pub fn command(root: &WorkspaceRoot, target: &str) -> Self {
        let Some((cwd, command)) = target.split_once("::") else {
            return Self(target.to_owned());
        };
        let command = command_from_permission_identity(command);
        Self(format!("{}::{command}", Self::path(root, cwd).0))
    }

    /// The text to show.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for TargetDisplay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests;
