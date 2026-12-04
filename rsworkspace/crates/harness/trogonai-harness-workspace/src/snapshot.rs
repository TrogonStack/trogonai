//! What a session can reach, said once for every surface that asks.
//!
//! Every path goes to the terminal through [`trogonai_harness_text::TerminalSafe`]. A
//! directory name is chosen by whoever made the directory, and one that arrives
//! carrying an escape sequence would otherwise repaint the terminal it is
//! listed in.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_types::OutputFormat;

use crate::access::{AdditionalDirectory, MAX_ADDITIONAL_DIRECTORIES, WorkspaceAccess};
use crate::commands::Mutation;

mod constants;
pub use constants::LAUNCH_FLAG_WARNING;
use constants::WRITE_CANNOT_FAIL;

/// Everywhere a session may reach, and what the last command did about it.
#[derive(Debug, Clone, Copy)]
pub struct WorkspaceSnapshot<'a> {
    /// The root the session is anchored at.
    primary_directory: &'a Path,
    /// Whether saved directories are withheld for this launch.
    saved_suppressed: bool,
    /// Every additional directory, switched on or not.
    additional_directories: &'a [AdditionalDirectory],
    /// What the command being reported did, when one is being reported.
    mutation: Option<&'a Mutation>,
}

impl<'a> WorkspaceSnapshot<'a> {
    /// What a resolved access scope amounts to, as a listing.
    #[must_use]
    pub fn from_access(primary_directory: &'a Path, access: &'a WorkspaceAccess) -> Self {
        Self {
            primary_directory,
            saved_suppressed: access.saved_is_suppressed(),
            additional_directories: access.directories(),
            mutation: None,
        }
    }

    /// The same listing, reported as the outcome of a command.
    #[must_use]
    pub const fn with_mutation(mut self, mutation: &'a Mutation) -> Self {
        self.mutation = Some(mutation);
        self
    }

    /// What a caller asking in this format is given.
    #[must_use]
    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }

    /// The lines a shell caller reads.
    #[must_use]
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        self.write_lines(&mut out, "[workspace] ");
        out
    }

    /// The same lines for a session that is already open.
    #[must_use]
    pub fn render_interactive_body(&self) -> String {
        let mut out = String::new();
        self.write_lines(&mut out, "");
        out.pop();
        out
    }

    /// The document a `--json` caller was promised.
    #[must_use]
    pub fn render_json(&self) -> String {
        let document = WorkspaceDocument {
            kind: "workspace",
            action: self.mutation.map_or("list", |mutation| mutation.action().label()),
            changed: self.mutation.is_some_and(Mutation::changed),
            primary_directory: self.primary_directory.to_string_lossy(),
            saved_suppressed: self.saved_suppressed,
            limit: MAX_ADDITIONAL_DIRECTORIES,
            path: self
                .mutation
                .and_then(|mutation| mutation.action().path())
                .map(Path::to_string_lossy),
            saved_changed: self.mutation.map(Mutation::saved_changed),
            runtime_changed: self.mutation.map(Mutation::runtime_changed),
            launch_flag_can_restore: self.mutation.map(Mutation::launch_flag_can_restore),
            additional_directories: self
                .additional_directories
                .iter()
                .map(|entry| DirectoryDocument {
                    path: entry.path().to_string_lossy(),
                    saved: entry.is_saved(),
                    command_line: entry.is_from_command_line(),
                    available: entry.is_available(),
                    active: entry.is_active(self.saved_suppressed),
                })
                .collect(),
        };
        serde_json::to_string(&document).expect("a workspace document is always serializable")
    }

    /// Every line, each terminated, so the interactive body is this without the
    /// last terminator.
    fn write_lines(&self, out: &mut String, prefix: &str) {
        writeln!(out, "{prefix}primary={}", terminal_safe(self.primary_directory)).expect(WRITE_CANNOT_FAIL);
        writeln!(
            out,
            "{prefix}saved_suppressed={} limit={MAX_ADDITIONAL_DIRECTORIES}",
            self.saved_suppressed
        )
        .expect(WRITE_CANNOT_FAIL);

        if let Some(mutation) = self.mutation {
            write!(out, "{prefix}{}", mutation.action().label()).expect(WRITE_CANNOT_FAIL);
            if let Some(path) = mutation.action().path() {
                write!(out, " {}", terminal_safe(path)).expect(WRITE_CANNOT_FAIL);
            }
            writeln!(
                out,
                " saved_changed={} runtime_changed={} launch_flag_can_restore={}",
                mutation.saved_changed(),
                mutation.runtime_changed(),
                mutation.launch_flag_can_restore()
            )
            .expect(WRITE_CANNOT_FAIL);
            if mutation.launch_flag_can_restore() {
                writeln!(out, "{prefix}{LAUNCH_FLAG_WARNING}").expect(WRITE_CANNOT_FAIL);
            }
        }

        if self.additional_directories.is_empty() {
            writeln!(out, "{prefix}additional directories: (none)").expect(WRITE_CANNOT_FAIL);
            return;
        }
        writeln!(out, "{prefix}additional directories:").expect(WRITE_CANNOT_FAIL);
        for entry in self.additional_directories {
            writeln!(
                out,
                " - {} saved={} command_line={} available={} active={}",
                terminal_safe(entry.path()),
                entry.is_saved(),
                entry.is_from_command_line(),
                entry.is_available(),
                entry.is_active(self.saved_suppressed)
            )
            .expect(WRITE_CANNOT_FAIL);
        }
    }
}

/// A path as it is safe to print, however it was spelled on disk.
///
/// A path that is not valid UTF-8 loses the bytes that were not, which the
/// reference keeps: it treats a path as bytes throughout. The replacement
/// character is still terminal-safe, so the guarantee this function exists for
/// holds either way.
fn terminal_safe(path: &Path) -> String {
    TerminalSafe::encode(path.to_string_lossy().as_bytes(), usize::MAX).into_string()
}

/// The workspace document, whose field order is the key order it renders in.
#[derive(Debug, Serialize)]
struct WorkspaceDocument<'a> {
    /// Which command wrote this.
    kind: &'static str,
    /// What was asked for, or `list` when nothing was.
    action: &'static str,
    /// Whether anything changed.
    changed: bool,
    /// The root the session is anchored at.
    primary_directory: Cow<'a, str>,
    /// Whether saved directories are withheld for this launch.
    saved_suppressed: bool,
    /// How many additional directories a session may carry.
    limit: usize,
    /// The directory the command named, when it named one.
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<Cow<'a, str>>,
    /// Whether saved configuration now says something different.
    #[serde(skip_serializing_if = "Option::is_none")]
    saved_changed: Option<bool>,
    /// Whether this run now reaches something different.
    #[serde(skip_serializing_if = "Option::is_none")]
    runtime_changed: Option<bool>,
    /// Whether the next launch could undo this on its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    launch_flag_can_restore: Option<bool>,
    /// Every additional directory, switched on or not.
    additional_directories: Vec<DirectoryDocument<'a>>,
}

/// One additional directory as the document reports it.
#[derive(Debug, Serialize)]
struct DirectoryDocument<'a> {
    /// Where the directory is.
    path: Cow<'a, str>,
    /// Whether saved configuration asked for it.
    saved: bool,
    /// Whether the command line asked for it.
    command_line: bool,
    /// Whether it was there the last time anyone looked.
    available: bool,
    /// Whether the session reaches it right now.
    active: bool,
}

#[cfg(test)]
mod tests;
