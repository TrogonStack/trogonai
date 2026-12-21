//! Drafting and publishing GitHub pull requests and issues.
//!
//! Mirrors `src/core/github/`. Three concerns live here: reading the repository
//! state with read-only git commands, turning that state into the prompt that
//! asks the model for a draft, and handing a finished draft to the `gh` CLI.

mod prompt;
mod publish;
mod snapshot;

pub use prompt::{NotGitRepositoryError, build_prompt};
pub use publish::{Draft, MalformedDraft, MalformedDraftError, Published, publish};
pub use snapshot::{GitSnapshot, git_snapshot};

/// Which GitHub artifact a draft is for.
///
/// Drafting and publishing are two halves of one flow, so they share the one enum and the
/// pairing cannot drift.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Workflow {
    /// A pull request for the current branch.
    PullRequest,
    /// An issue drawn from the current session.
    Issue,
}

impl Workflow {
    /// The `gh` subcommand that creates this artifact.
    #[must_use]
    pub fn subcommand(self) -> &'static str {
        match self {
            Self::PullRequest => "pr",
            Self::Issue => "issue",
        }
    }
}

/// `std.mem.trim(u8, text, " \t\r\n")` is an ASCII byte set. Rust's
/// [`str::trim`] is Unicode-aware and would also remove a vertical tab, a form
/// feed, or a non-breaking space, which would silently change what counts as an
/// empty draft.
pub(crate) fn trim_ascii(text: &str) -> &str {
    text.trim_matches(is_ascii_space)
}

/// [`trim_ascii`] from the front only, for `std.mem.trimStart`.
pub(crate) fn trim_ascii_start(text: &str) -> &str {
    text.trim_start_matches(is_ascii_space)
}

fn is_ascii_space(character: char) -> bool {
    matches!(character, ' ' | '\t' | '\r' | '\n')
}

#[cfg(test)]
pub(crate) mod scripted;

#[cfg(test)]
mod tests;
