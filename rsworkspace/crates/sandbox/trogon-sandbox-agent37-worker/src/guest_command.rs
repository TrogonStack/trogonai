use crate::GuestCommandError;
use crate::constants::{CAPTURE_SCRIPT, FILE_SHELL_SECONDS, MAX_COMMAND_BYTES};

/// One shell string for the exec endpoint, which runs it through `sh -c`. Every word is single-quoted, so no
/// argument can change how the others are parsed.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct GuestCommand(String);

impl GuestCommand {
    pub fn from_words<'a>(words: impl IntoIterator<Item = &'a str>) -> Result<Self, GuestCommandError> {
        let mut line = String::new();
        for word in words {
            if word.contains('\0') {
                return Err(GuestCommandError::Nul);
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push('\'');
            line.push_str(&word.replace('\'', "'\\''"));
            line.push('\'');
            if line.len() > MAX_COMMAND_BYTES {
                return Err(GuestCommandError::TooLarge);
            }
        }
        Ok(Self(line))
    }

    /// A short guest script bounded by `timeout`, run with `args` as its positional parameters.
    pub fn shell(script: &str, args: &[&str]) -> Result<Self, GuestCommandError> {
        let limit = format!("{FILE_SHELL_SECONDS}s");
        let words = [
            "timeout",
            "-k",
            "1s",
            limit.as_str(),
            "/bin/sh",
            "-c",
            script,
            "sandbox-files",
        ]
        .into_iter()
        .chain(args.iter().copied());
        Self::from_words(words)
    }

    /// Runs `command` in `cwd` with `env` for at most `limit_seconds`, passing its output through and ending
    /// stderr with a trailer line `\n<token>:<status>:<timed out 0 or 1>\n` that [`crate::CaptureTrailer`]
    /// reads. `token` must not occur in the command's own output.
    pub fn capture(
        token: &str,
        limit_seconds: u32,
        cwd: &str,
        env: &[String],
        command: &[String],
    ) -> Result<Self, GuestCommandError> {
        let limit = format!("{limit_seconds}s");
        let words = [
            "/bin/sh",
            "-c",
            CAPTURE_SCRIPT,
            "sandbox-capture",
            token,
            limit.as_str(),
            cwd,
        ]
        .into_iter()
        .chain(env.iter().map(String::as_str))
        .chain(command.iter().map(String::as_str));
        Self::from_words(words)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}
