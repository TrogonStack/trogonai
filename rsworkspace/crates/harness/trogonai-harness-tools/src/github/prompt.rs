//! The prompt that asks the model for a pull request or issue draft.

use super::snapshot::GitSnapshot;
use super::{Workflow, trim_ascii};

/// A pull request was asked for outside a git work tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a pull request can only be drafted from inside a git repository")]
pub struct NotGitRepositoryError;

/// Builds the drafting prompt for one workflow.
///
/// `context` is what the user typed alongside the command; it is trimmed and
/// dropped entirely when nothing is left, so an empty argument produces the same
/// prompt as no argument.
///
/// There is no parameter to discard.
pub fn build_prompt(
    workflow: Workflow,
    context: &str,
    snapshot: &GitSnapshot,
) -> Result<String, NotGitRepositoryError> {
    if workflow == Workflow::PullRequest && !snapshot.in_repository() {
        return Err(NotGitRepositoryError);
    }

    let context = trim_ascii(context);
    let mut prompt = String::from(workflow.opening());
    prompt.push_str(" Reply in the same natural language as the current session. ");
    if !context.is_empty() {
        prompt.push_str("Additional context: ");
        prompt.push_str(context);
        prompt.push_str(". ");
    }
    prompt
        .push_str("Use this prepared git snapshot first and avoid shell commands unless they are truly necessary:\n\n");
    prompt.push_str(snapshot.text());
    prompt.push_str("\n\n");
    prompt.push_str(workflow.closing());
    Ok(prompt)
}

impl Workflow {
    /// What the model is being asked to draft.
    fn opening(self) -> &'static str {
        match self {
            Self::PullRequest => "Draft a GitHub pull request for the current branch.",
            Self::Issue => "Draft a GitHub issue from the current context.",
        }
    }

    /// The sections the draft must have, and the standing refusal to publish it.
    fn closing(self) -> &'static str {
        match self {
            Self::PullRequest => concat!(
                "If you need more context, read relevant files. Return only a plain-text title, ",
                "a blank line, then a concise GitHub-flavored Markdown body. Follow any user or ",
                "project instructions for the body; they take precedence over the default sections ",
                "'## Summary' and '## Testing'. Use those sections when no higher-priority ",
                "instructions specify a different structure. Keep the body easy to scan, using ",
                "lists, inline code, or fenced code blocks only where useful. ",
                "Do not create the PR with gh or publish anything unless I explicitly ask you to.",
            ),
            Self::Issue => concat!(
                "If you need more context, inspect relevant files, errors, or logs. Return only ",
                "a plain-text title, a blank line, then a concise GitHub-flavored Markdown body. ",
                "Follow any user or project instructions for the body; they take precedence over ",
                "the default sections '## Summary', '## Steps to Reproduce', '## Expected', and ",
                "'## Actual'. Use those sections when no higher-priority instructions specify a ",
                "different structure. Keep the body easy to scan, using lists, inline code, or ",
                "fenced code blocks only where useful. ",
                "Do not create the issue with gh or publish anything unless I explicitly ask you to.",
            ),
        }
    }
}

#[cfg(test)]
mod tests;
