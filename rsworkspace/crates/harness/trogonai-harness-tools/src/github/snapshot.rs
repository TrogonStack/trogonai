//! The repository state a draft prompt is built from.

use trogonai_harness_host::ProcessSpawn;
use trogonai_harness_workspace::{GitSubcommand, SafeGit};

use super::trim_ascii;

/// What git says about the working tree right now.
///
/// One owned value serves both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitSnapshot {
    in_repository: bool,
    text: String,
}

impl GitSnapshot {
    /// A snapshot with a known answer, for callers that already have one.
    #[must_use]
    pub fn new(in_repository: bool, text: impl Into<String>) -> Self {
        Self {
            in_repository,
            text: text.into(),
        }
    }

    /// Whether the working directory is inside a git work tree.
    #[must_use]
    pub fn in_repository(&self) -> bool {
        self.in_repository
    }

    /// The rendered summary, ready to drop into a prompt.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// Reads the working tree with six read-only git commands.
///
/// Never fails: a command that cannot run, exits non-zero, or prints nothing
/// leaves its section reading `unavailable` or `none`, because a prompt with a
/// thinner snapshot is worth more than no prompt at all. A repository whose
/// configured programs cannot be switched off gets no git at all, and reads as
/// no repository.
pub async fn git_snapshot(process: &dyn ProcessSpawn) -> GitSnapshot {
    let Ok(git) = SafeGit::prepare(process, None).await else {
        return GitSnapshot {
            in_repository: false,
            text: Sections::default().render(),
        };
    };
    let in_repository = matches!(
        run_git(process, &git, &[], &["rev-parse", "--is-inside-work-tree"])
            .await
            .as_deref(),
        Some("true")
    );
    let sections = Sections {
        branch: run_git(process, &git, &[], &["branch", "--show-current"]).await,
        status: run_git(
            process,
            &git,
            GitSubcommand::Status.hardened(),
            &["--short", "--branch"],
        )
        .await,
        log: run_git(process, &git, GitSubcommand::Log.hardened(), &["--oneline", "-5"]).await,
        staged: run_git(process, &git, GitSubcommand::Diff.hardened(), &["--stat", "--cached"]).await,
        unstaged: run_git(process, &git, GitSubcommand::Diff.hardened(), &["--stat"]).await,
    };
    GitSnapshot {
        in_repository,
        text: sections.render(),
    }
}

/// Runs one git command, or reports that it said nothing usable.
///
/// [`trogonai_harness_host::ExitStatus`] has no field to read out of turn.
async fn run_git(process: &dyn ProcessSpawn, git: &SafeGit, subcommand: &[&str], arguments: &[&str]) -> Option<String> {
    let command = git.command(subcommand.iter().chain(arguments).copied());
    let output = process.run(command).await.ok()?;
    if !output.status.is_success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let trimmed = trim_ascii(&stdout);
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.to_owned())
}

/// The five sections of a snapshot, each absent when git would not say.
///
/// A struct rather than five positional `Option<[]const u8>` parameters, which
/// is what `formatSnapshot` takes: five arguments of one type in a fixed order
/// is a swap waiting to happen, and swapping two of these produces a snapshot
/// that reads plausibly and describes the wrong thing.
#[derive(Debug, Default, Clone)]
struct Sections {
    branch: Option<String>,
    status: Option<String>,
    log: Option<String>,
    staged: Option<String>,
    unstaged: Option<String>,
}

impl Sections {
    fn render(&self) -> String {
        let mut text = String::from("Git snapshot\nBranch: ");
        text.push_str(self.branch.as_deref().unwrap_or("unavailable"));
        text.push('\n');
        push_section(&mut text, "Status", self.status.as_deref(), "unavailable");
        push_section(&mut text, "Recent commits", self.log.as_deref(), "unavailable");
        push_section(&mut text, "Staged diff stat", self.staged.as_deref(), "none");
        push_section(&mut text, "Unstaged diff stat", self.unstaged.as_deref(), "none");
        text
    }
}

/// Writes one labelled section, ending it with exactly one newline.
fn push_section(out: &mut String, label: &str, value: Option<&str>, fallback: &str) {
    out.push('\n');
    out.push_str(label);
    out.push_str(":\n");
    let body = value.unwrap_or(fallback);
    out.push_str(body);
    if !body.ends_with('\n') {
        out.push('\n');
    }
}

#[cfg(test)]
mod tests;
