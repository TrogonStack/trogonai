//! What a person's login shell looks like once its startup files have run, and
//! how a command is started in a fresh shell that looks the same.
//!
//! Nothing here starts anything or reads a file. It builds the scripts, reads
//! back what a capture printed, and says what a replayed command is started
//! with.
//!
//! The captured environment and the replay script are the person's own
//! secrets as often as not (tokens exported from a startup file), so neither
//! has a `Display`, and their `Debug` says how much there is rather than what.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use trogonai_harness_contracts::{CommandEnvironment, ShellProfile};

use crate::command_effect::TargetOs;
use crate::login_shell::ShellKind;
use crate::shell_invocation::{Invocation, InvocationError, ZSH_COMMAND_PRELUDE, captured_invocation, shell_word};

mod constants;
pub use constants::NONCE_BYTES;
use constants::{
    BASH_CAPTURE_SCRIPT, MARKER_PREFIX, SHELL_OWNED_VARIABLES, START_MARKER_PREFIX, START_MARKER_SUFFIX,
    WORD_DELIMITERS, ZSH_CAPTURE_SCRIPT,
};

/// Random text that marks one capture's payload, or one command's start.
///
/// Startup files and commands print whatever they like. Only something that
/// knows this text can print a boundary the runtime believes, and it is never written
/// anywhere a command could read it back.
#[derive(Clone, PartialEq, Eq)]
pub struct SnapshotNonce(String);

impl SnapshotNonce {
    /// The nonce `bytes` spell, as lowercase hex.
    #[must_use]
    pub fn from_bytes(bytes: [u8; NONCE_BYTES]) -> Self {
        let mut hex = String::with_capacity(NONCE_BYTES * 2);
        for byte in bytes {
            hex.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
            hex.push(char::from_digit(u32::from(byte & 0x0f), 16).unwrap_or('0'));
        }
        Self(hex)
    }

    /// The nonce as lowercase hex.
    #[must_use]
    pub fn as_hex(&self) -> &str {
        &self.0
    }

    fn marker(&self, section: &str) -> String {
        format!("{MARKER_PREFIX}{}:{section}", self.0)
    }
}

impl fmt::Debug for SnapshotNonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SnapshotNonce(..)")
    }
}

/// A shell the runtime knows how to capture and replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SnapshotShell {
    /// `bash`.
    Bash,
    /// `zsh`.
    Zsh,
}

impl SnapshotShell {
    /// Which shell this path names, when it is one that can be captured.
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> {
        ShellKind::of(path).map(|kind| match kind {
            ShellKind::Bash => Self::Bash,
            ShellKind::Zsh => Self::Zsh,
        })
    }

    /// The name a trace line uses for it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
        }
    }

    /// The startup files that every user of this shell reads, wherever their
    /// home is.
    #[must_use]
    pub const fn system_startup_files(self) -> &'static [&'static str] {
        match self {
            Self::Zsh => &[
                "/etc/zshenv",
                "/etc/zprofile",
                "/etc/zshrc",
                "/etc/zlogin",
                "/etc/zsh/zshenv",
                "/etc/zsh/zprofile",
                "/etc/zsh/zshrc",
                "/etc/zsh/zlogin",
            ],
            Self::Bash => &["/etc/profile", "/etc/bash.bashrc", "/etc/bashrc"],
        }
    }

    /// The startup files this shell reads out of a person's startup directory.
    #[must_use]
    pub const fn user_startup_files(self) -> &'static [&'static str] {
        match self {
            Self::Zsh => &[".zshenv", ".zprofile", ".zshrc", ".zlogin"],
            Self::Bash => &[".bash_profile", ".bash_login", ".profile", ".bashrc"],
        }
    }

    /// Whether this shell reads startup files out of `ZDOTDIR`.
    #[must_use]
    pub const fn reads_zdotdir(self) -> bool {
        matches!(self, Self::Zsh)
    }

    const fn capture_template(self) -> &'static str {
        match self {
            Self::Zsh => ZSH_CAPTURE_SCRIPT,
            Self::Bash => BASH_CAPTURE_SCRIPT,
        }
    }
}

/// The script a login shell runs once to print its state.
///
/// Every section marker carries `nonce`, so output the startup files print cannot be mistaken
/// for the payload.
#[must_use]
pub fn capture_script(shell: SnapshotShell, nonce: &SnapshotNonce) -> String {
    shell.capture_template().replace("@NONCE@", nonce.as_hex())
}

/// How the capture is started: exactly the way a user-profile command starts
/// today, with the capture script as the command, so the state it records is
/// the state such a command would have seen.
///
/// # Errors
///
/// Returns [`InvocationError`] when the shell cannot be started that way.
pub fn capture_invocation(
    shell_path: &Path,
    nonce: &SnapshotNonce,
    target_os: TargetOs,
) -> Result<Invocation, InvocationError> {
    let shell = SnapshotShell::of(shell_path).ok_or(InvocationError::UnsupportedShell)?;
    captured_invocation(
        &CommandEnvironment::shell(ShellProfile::User, shell_path),
        &capture_script(shell, nonce),
        target_os,
    )
}

/// Why a capture's output could not be read back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// A section marker carrying this capture's nonce is missing.
    #[error("the captured state is missing a section")]
    MissingSection,
    /// An environment entry is not `name=value`.
    #[error("the captured state has an entry that is not name=value")]
    InvalidEntry,
    /// The state is not text a command can be handed.
    #[error("the captured state is not valid UTF-8")]
    NotText,
}

impl DecodeError {
    /// The name a trace line uses for it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::MissingSection => "missing_section",
            Self::InvalidEntry => "invalid_entry",
            Self::NotText => "not_text",
        }
    }
}

/// The exported environment of a captured shell.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct CapturedEnvironment(BTreeMap<String, String>);

impl CapturedEnvironment {
    /// Every variable, to be handed to a replayed shell as its whole
    /// environment.
    #[must_use]
    pub fn variables(&self) -> &BTreeMap<String, String> {
        &self.0
    }

    /// How many variables there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for CapturedEnvironment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CapturedEnvironment({} variables)", self.0.len())
    }
}

/// The script that redefines a captured shell's functions, aliases and
/// options in a fresh one.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct ReplayScript(String);

impl ReplayScript {
    /// How long it is.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether it is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for ReplayScript {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ReplayScript({} bytes)", self.0.len())
    }
}

/// The aliases and functions the startup files defined.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StartupNames(BTreeSet<String>);

impl StartupNames {
    /// Whether any word of `command` is one of these names.
    ///
    /// It over-matches on purpose: a word that only looks like a name still sends the command
    /// to review, which is the safe direction to be wrong in.
    #[must_use]
    pub fn defines_any_word(&self, command: &str) -> bool {
        command
            .split(WORD_DELIMITERS)
            .any(|word| !word.is_empty() && self.0.contains(word))
    }

    /// How many names there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Everything a capture recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedShellState {
    environment: CapturedEnvironment,
    names: StartupNames,
    replay: ReplayScript,
    moved_zdotdir: Option<PathBuf>,
}

impl CapturedShellState {
    /// Reads back what a capture with `nonce` printed.
    ///
    /// Anything printed before this capture's first marker is the startup files talking, and is
    /// ignored.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] when a section is missing, an environment entry
    /// is malformed, or the state is not text.
    pub fn decode(payload: &[u8], nonce: &SnapshotNonce) -> Result<Self, DecodeError> {
        let env_marker = format!("{}\0", nonce.marker("ENV"));
        let names_marker = nonce.marker("NAMES");
        let replay_marker = nonce.marker("REPLAY");
        let end_marker = format!("\0{}\0", nonce.marker("END"));

        let env_start = find(payload, env_marker.as_bytes(), 0).ok_or(DecodeError::MissingSection)? + env_marker.len();
        let mut environment = BTreeMap::new();
        let mut names = BTreeSet::new();
        let mut moved_zdotdir = None;
        let mut in_names = false;
        let mut cursor = env_start;
        let replay_start = loop {
            let terminator = payload[cursor..]
                .iter()
                .position(|byte| *byte == 0)
                .map(|offset| cursor + offset)
                .ok_or(DecodeError::MissingSection)?;
            let entry = &payload[cursor..terminator];
            cursor = terminator + 1;
            if in_names {
                if entry == replay_marker.as_bytes() {
                    break cursor;
                }
                if !entry.is_empty() {
                    names.insert(text(entry)?.to_owned());
                }
                continue;
            }
            if entry == names_marker.as_bytes() {
                in_names = true;
                continue;
            }
            let separator = entry
                .iter()
                .position(|byte| *byte == b'=')
                .ok_or(DecodeError::InvalidEntry)?;
            if separator == 0 {
                return Err(DecodeError::InvalidEntry);
            }
            let key = text(&entry[..separator])?;
            let value = text(&entry[separator + 1..])?;
            if SHELL_OWNED_VARIABLES.contains(&key) {
                continue;
            }
            if key == "ZDOTDIR" && !value.is_empty() {
                moved_zdotdir = Some(PathBuf::from(value));
            }
            environment.insert(key.to_owned(), value.to_owned());
        };
        let replay_end = find(payload, end_marker.as_bytes(), replay_start).ok_or(DecodeError::MissingSection)?;
        let replay = text(&payload[replay_start..replay_end])?.to_owned();
        Ok(Self {
            environment: CapturedEnvironment(environment),
            names: StartupNames(names),
            replay: ReplayScript(replay),
            moved_zdotdir,
        })
    }

    /// The exported environment.
    #[must_use]
    pub const fn environment(&self) -> &CapturedEnvironment {
        &self.environment
    }

    /// The alias and function names.
    #[must_use]
    pub const fn names(&self) -> &StartupNames {
        &self.names
    }

    /// The replay script.
    #[must_use]
    pub const fn replay(&self) -> &ReplayScript {
        &self.replay
    }

    /// Where the startup files moved `ZDOTDIR` to, when they did.
    #[must_use]
    pub fn moved_zdotdir(&self) -> Option<&Path> {
        self.moved_zdotdir.as_deref()
    }

    /// Whether a captured value appears in `haystack`, for checking that
    /// nothing captured leaked somewhere it should not have.
    #[must_use]
    pub fn reveals_any_value(&self, haystack: &str) -> bool {
        self.environment
            .0
            .values()
            .any(|value| value.len() >= 8 && haystack.contains(value.as_str()))
    }
}

fn text(bytes: &[u8]) -> Result<&str, DecodeError> {
    std::str::from_utf8(bytes).map_err(|_| DecodeError::NotText)
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}

/// The text a replayed shell prints, on each of its two output streams, at the
/// moment it hands control to the command.
///
/// Nothing the command prints can be taken for it, because the command never
/// sees it: it lives only in the script the shell reads off its own standard
/// input, which the command's standard input is redirected away from.
#[derive(Clone, PartialEq, Eq)]
pub struct CommandStartMarker(String);

impl CommandStartMarker {
    /// The marker `nonce` makes.
    #[must_use]
    pub fn new(nonce: &SnapshotNonce) -> Self {
        Self(format!("{START_MARKER_PREFIX}{}{START_MARKER_SUFFIX}", nonce.as_hex()))
    }

    /// The marker's bytes, as a stream carries them.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

impl fmt::Debug for CommandStartMarker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CommandStartMarker(..)")
    }
}

/// Why a command cannot be started from a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReplayError {
    /// The shell is not one the runtime captures.
    #[error("the shell is not one trogonai can replay a snapshot in")]
    UnsupportedShell,
    /// The command holds a NUL, which no shell script can carry.
    #[error("the command cannot be carried in a script")]
    UnrepresentableCommand,
}

/// One command, started in a clean shell that replays a snapshot first.
///
/// Here the shell reports the opposite, that the command is about to start, with a marker only
/// the script on its standard input knows.
#[derive(Clone)]
pub struct ReplayLaunch {
    argv: Vec<String>,
    script: String,
    start: CommandStartMarker,
}

impl ReplayLaunch {
    /// `command`, started in `shell_path` after `state` is replayed.
    ///
    /// # Errors
    ///
    /// Returns [`ReplayError`] when the shell is not one the runtime replays in, or the
    /// command cannot be carried in a script.
    pub fn new(
        shell_path: &Path,
        state: &CapturedShellState,
        command: &str,
        start: CommandStartMarker,
    ) -> Result<Self, ReplayError> {
        let shell = SnapshotShell::of(shell_path).ok_or(ReplayError::UnsupportedShell)?;
        if command.contains('\0') {
            return Err(ReplayError::UnrepresentableCommand);
        }
        let mut argv = vec![shell_path.to_string_lossy().into_owned()];
        match shell {
            SnapshotShell::Zsh => argv.push("-f".to_owned()),
            SnapshotShell::Bash => argv.extend(
                ["--noprofile", "--norc", "-O", "expand_aliases"]
                    .iter()
                    .map(|word| (*word).to_owned()),
            ),
        }
        argv.push("-c".to_owned());
        argv.push(
            concat!(
                "\\builtin source /dev/fd/0; __trogonai_snapshot_status=$?; ",
                "case $__trogonai_snapshot_status in 129|130|137|143) ",
                "\\builtin kill -$((__trogonai_snapshot_status - 128)) $$;; esac; ",
                "\\builtin exit $__trogonai_snapshot_status"
            )
            .to_owned(),
        );

        let replay = &state.replay.0;
        let mut script = String::with_capacity(replay.len() + command.len() + 256);
        script.push_str(replay);
        if !replay.is_empty() && !replay.ends_with('\n') {
            script.push('\n');
        }
        if shell == SnapshotShell::Zsh {
            script.push_str(ZSH_COMMAND_PRELUDE);
        }
        let marker = shell_word(&start.0);
        script.push_str(&format!(
            "\\builtin printf '%s' {marker} >&2 && \\builtin printf '%s' {marker} && \\builtin eval -- "
        ));
        script.push_str(&shell_word(command));
        script.push_str(" </dev/null\n");
        Ok(Self { argv, script, start })
    }

    /// The words the shell is started with. Neither the snapshot nor the
    /// command is among them.
    #[must_use]
    pub fn argv(&self) -> &[String] {
        &self.argv
    }

    /// What the shell reads on its standard input.
    #[must_use]
    pub fn script(&self) -> &str {
        &self.script
    }

    /// The marker the shell prints as the command starts.
    #[must_use]
    pub const fn start(&self) -> &CommandStartMarker {
        &self.start
    }
}

impl fmt::Debug for ReplayLaunch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplayLaunch")
            .field("argv", &self.argv)
            .field("script_bytes", &self.script.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
