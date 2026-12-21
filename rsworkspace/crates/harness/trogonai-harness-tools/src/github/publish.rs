//! Handing a finished draft to the `gh` CLI.

use trogonai_harness_host::{Command, ProcessError, ProcessOutput, ProcessSpawn};

use super::{Workflow, trim_ascii, trim_ascii_start};

/// A draft the model wrote and refused nothing about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    title: String,
    body: String,
}

/// Why the model's final response is not a draft `gh` should publish.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MalformedDraftError {
    /// The run produced no completed final response at all.
    #[error("the final response is empty")]
    Empty,
    /// The response has a title line and nothing after it.
    #[error("the final response has a title but no body")]
    MissingBody,
    /// The title line holds only Markdown markers.
    #[error("the title line is only Markdown")]
    MarkdownOnlyTitle,
}

/// The name [`MalformedDraftError`] had before every error type ended in `Error`.
pub type MalformedDraft = MalformedDraftError;

impl Draft {
    /// Reads the model's final response: a title line, then the Markdown body.
    ///
    /// The draft prompts always ask for both, so text without a body is not a
    /// draft. An empty final reply is recorded as a short placeholder such as
    /// `Done.`, which this refuses rather than publishing it as a title.
    ///
    /// The title loses the Markdown GitHub shows literally in a title: a
    /// leading heading marker and bold wrapping the whole line. Issue
    /// references and partial emphasis stay.
    ///
    /// # Errors
    ///
    /// [`MalformedDraftError`] naming what the response is missing.
    pub fn parse(text: &str) -> Result<Self, MalformedDraftError> {
        let trimmed = trim_ascii(text);
        if trimmed.is_empty() {
            return Err(MalformedDraftError::Empty);
        }
        let (first_line, rest) = trimmed.split_once('\n').ok_or(MalformedDraftError::MissingBody)?;
        let title = plain_title(first_line);
        if title.is_empty() {
            return Err(MalformedDraftError::MarkdownOnlyTitle);
        }
        Ok(Self {
            title: title.to_owned(),
            body: trim_ascii_start(rest).to_owned(),
        })
    }

    /// The one-line title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The Markdown body, never empty.
    #[must_use]
    pub fn body(&self) -> &str {
        &self.body
    }
}

/// The title line without a leading ATX heading marker or bold that wraps the
/// whole line. `__` is left alone because it also wraps names like `__init__`.
fn plain_title(line: &str) -> &str {
    let mut title = trim_ascii(line);

    let hashes = title.bytes().take_while(|&byte| byte == b'#').count();
    let after_hashes = &title[hashes..];
    if (1..=6).contains(&hashes) && (after_hashes.is_empty() || after_hashes.starts_with([' ', '\t'])) {
        title = after_hashes.trim_matches([' ', '\t']);
    }

    const BOLD: &str = "**";
    if title.len() > 2 * BOLD.len()
        && let Some(inner) = title.strip_prefix(BOLD).and_then(|rest| rest.strip_suffix(BOLD))
        && !inner.contains(BOLD)
    {
        title = inner.trim_matches([' ', '\t']);
    }
    title
}

/// What came of asking `gh` to create the artifact.
///
/// The two cases are two variants here.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum Published {
    /// `gh` created it and said this, usually the new URL.
    Created {
        /// What `gh` printed, or a plain confirmation when it printed nothing.
        detail: String,
    },
    /// Nothing was created, for this reason.
    Refused {
        /// What `gh` complained about, or why it never ran.
        reason: String,
    },
}

/// Asks `gh` to create the pull request or issue.
///
/// A missing `gh` is a refusal rather than an error: it is the one failure the
/// user can act on directly, and it says so in words the caller can show.
/// Anything else that stops the command from running is returned as it is.
pub async fn publish(process: &dyn ProcessSpawn, workflow: Workflow, draft: &Draft) -> Result<Published, ProcessError> {
    match process.run(publish_command(workflow, draft)).await {
        Ok(output) => Ok(outcome(&output)),
        Err(ProcessError::NotFound(_)) => Ok(Published::Refused {
            reason: "gh CLI not found in PATH".to_owned(),
        }),
        Err(error) => Err(error),
    }
}

/// The `gh` invocation for one draft.
fn publish_command(workflow: Workflow, draft: &Draft) -> Command {
    Command::new("gh")
        .arg(workflow.subcommand())
        .arg("create")
        .arg("--title")
        .arg(draft.title())
        .arg("--body")
        .arg(draft.body())
}

/// Reads what `gh` produced.
///
/// Asking [`trogonai_harness_host::ExitStatus`] whether it succeeded cannot be asked out of
/// turn, and a signal answers no.
fn outcome(output: &ProcessOutput) -> Published {
    if !output.status.is_success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = trim_ascii(&stderr);
        return Published::Refused {
            reason: if reason.is_empty() {
                "gh command failed".to_owned()
            } else {
                reason.to_owned()
            },
        };
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = trim_ascii(&stdout);
    Published::Created {
        detail: if detail.is_empty() {
            "created successfully".to_owned()
        } else {
            detail.to_owned()
        },
    }
}

#[cfg(test)]
mod tests;
