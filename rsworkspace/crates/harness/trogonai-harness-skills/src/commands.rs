//! The seam between the `/skills` command and whatever owns the skill files.

use std::path::Path;

use async_trait::async_trait;

use crate::skill::Skill;

/// Why a `/skills` command could not be answered at all.
///
/// Distinct from a [`Notice`] that refuses: a notice is an answer the person
/// reads, this is the command not having run.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ProviderError {
    /// What went wrong.
    pub message: String,
}

impl ProviderError {
    /// Records a failure with the message a person should read.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// A `/skills install` target, as the person wrote it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InstallCommand<'input> {
    /// Where to install from: a directory, or somewhere to clone.
    pub source: &'input str,
    /// One skill out of that source, when the person named one.
    pub filter: Option<&'input str>,
}

impl<'input> InstallCommand<'input> {
    /// Reads the argument of `/skills add` or `/skills install`.
    ///
    /// A `--skill` written on the line names one skill out of the source; the
    /// two spellings are accepted because both are in circulation.
    #[must_use]
    pub fn parse(arguments: &'input str) -> Self {
        for separator in ["--skill ", "--skill="] {
            if let Some(index) = arguments.find(separator) {
                return Self {
                    source: trim_argument(&arguments[..index]),
                    filter: Some(trim_argument(&arguments[index + separator.len()..])),
                };
            }
        }
        Self {
            source: arguments,
            filter: None,
        }
    }
}

/// What a `/skills` line asked for.
///
/// Every payload borrows from the line it was read out of, so a command is
/// only as long-lived as the input it describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Command<'input> {
    /// Show the skill menu.
    List,
    /// Open the menu on the named skill.
    Show(&'input str),
    /// Install from a source.
    Install(InstallCommand<'input>),
    /// Write a template for a new skill of this name.
    Create(&'input str),
    /// Delete the named skill, if this side installed it.
    Remove(&'input str),
    /// Say where managed skills live.
    Path,
    /// Say what `/skills` accepts.
    Usage,
}

impl<'input> Command<'input> {
    /// Reads one `/skills` line. `rest` is what followed the command word.
    ///
    /// Anything unrecognised is [`Command::Usage`] rather than an error: the
    /// person typed a command, so the answer is what the command accepts.
    #[must_use]
    pub fn parse(rest: &'input str) -> Self {
        let trimmed = trim_argument(rest);
        if trimmed.is_empty() || trimmed == "list" {
            return Self::List;
        }
        if let Some(name) = trimmed.strip_prefix("show ") {
            return Self::Show(trim_argument(name));
        }
        for word in ["add ", "install "] {
            if let Some(arguments) = trimmed.strip_prefix(word) {
                return Self::Install(InstallCommand::parse(trim_argument(arguments)));
            }
        }
        if let Some(name) = trimmed.strip_prefix("create ") {
            return Self::Create(trim_argument(name));
        }
        if let Some(name) = trimmed.strip_prefix("remove ") {
            return Self::Remove(trim_argument(name));
        }
        if trimmed == "path" {
            return Self::Path;
        }
        Self::Usage
    }
}

/// Spaces and tabs around an argument are punctuation, not part of it.
fn trim_argument(text: &str) -> &str {
    text.trim_matches([' ', '\t'])
}

/// Everything one `/skills` invocation is allowed to reach.
#[derive(Clone, Copy, Debug)]
pub struct CommandRequest<'session> {
    /// The managed install root, the one directory this side writes to.
    pub skills_dir: &'session Path,
    /// Every skill the session can currently see.
    pub skills: &'session [Skill],
}

impl<'session> CommandRequest<'session> {
    /// Points a request at the managed root and the skills discovered so far.
    #[must_use]
    pub const fn new(skills_dir: &'session Path, skills: &'session [Skill]) -> Self {
        Self { skills_dir, skills }
    }

    /// The skill this command means by that name.
    ///
    /// A name can be held by more than one skill, and only the managed install
    /// root is one `/skills remove` can act on, so a managed skill wins over a
    /// compatibility root that happened to come first in discovery order.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<&'session Skill> {
        let mut fallback = None;
        for skill in self.skills {
            if skill.name().as_str() != name {
                continue;
            }
            if skill.is_managed_install() {
                return Some(skill);
            }
            fallback.get_or_insert(skill);
        }
        fallback
    }
}

/// A line to show, and whether the skill list has to be read again after it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Notice {
    /// What the person reads.
    pub text: String,
    /// The command changed what is on disk, so discovery is now stale.
    pub reload: bool,
}

impl Notice {
    /// A line that reports something without having changed anything.
    #[must_use]
    pub fn reporting(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            reload: false,
        }
    }

    /// A line that reports a change the skill list has yet to catch up with.
    #[must_use]
    pub fn changing(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            reload: true,
        }
    }
}

/// The skills an install put on disk.
///
/// The names are the ones each installed `SKILL.md` claims, which is not
/// necessarily a name the managed root would accept for a directory, so they
/// stay plain strings rather than becoming [`crate::SkillName`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct InstallResult {
    /// One name per skill written, in the order they were written.
    pub installed: Vec<String>,
}

impl InstallResult {
    /// Nothing was installed.
    #[must_use]
    pub const fn empty() -> Self {
        Self { installed: Vec::new() }
    }

    /// No `SKILL.md` under the source matched what was asked for.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.installed.is_empty()
    }
}

/// What answering one `/skills` invocation produced.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CommandResult {
    /// Show the menu as it stands.
    OpenMenu,
    /// Show the menu with this skill selected.
    FocusMenu(String),
    /// Show this line.
    Notice(Notice),
    /// Report what an install wrote, then read the skill list again.
    Installed(InstallResult),
}

/// Whatever answers `/skills`.
///
/// Carrying a command out reaches the disk, and every filesystem seam in the
/// workspace is asynchronous, so this half of the pair is too. Reading the line
/// is not: it looks only at the text it was handed.
#[async_trait]
pub trait Provider {
    /// Reads one `/skills` line. `rest` is what followed the command word.
    fn parse<'input>(&self, rest: &'input str) -> Command<'input>;

    /// Carries out one command.
    async fn execute(&self, command: Command<'_>, request: CommandRequest<'_>) -> Result<CommandResult, ProviderError>;
}

#[cfg(test)]
mod tests;
