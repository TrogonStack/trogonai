use crate::GuestCommandError;
use crate::constants::{FILE_SHELL_SECONDS, MAX_COMMAND_BYTES};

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
        let words = ["timeout", "-k", "1s", limit.as_str(), "/bin/sh", "-c", script, "sandbox-files"]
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
        let words = ["/bin/sh", "-c", CAPTURE_SCRIPT, "sandbox-capture", token, limit.as_str(), cwd]
            .into_iter()
            .chain(env.iter().map(String::as_str))
            .chain(command.iter().map(String::as_str));
        Self::from_words(words)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The inner shell runs the command in the background of a shell that traps the TERM `timeout` sends: the trap
/// writes the marker, passes TERM on and escalates to KILL after a second. It uses no single quote, so it can sit
/// inside the outer `'...'`.
const CAPTURE_SCRIPT: &str = concat!(
    "d=$(mktemp -d) || exit 125; trap 'rm -rf -- \"$d\"' EXIT; tok=$1; limit=$2; cwd=$3; shift 3; ",
    "timeout -k 1s \"$limit\" /bin/sh -c '",
    "t=$1; c=; ",
    "f() { : >\"$t\"; if [ -n \"$c\" ]; then kill -TERM \"$c\" 2>/dev/null; { sleep 1; kill -KILL \"$c\" 2>/dev/null; } & fi; }; ",
    "trap f TERM; : >\"$t.armed\"; cd -- \"$2\" || exit 1; shift 2; ",
    "env -- \"$@\" & c=$!; ",
    "if [ -e \"$t\" ]; then kill -TERM \"$c\" 2>/dev/null; fi; ",
    "wait \"$c\"; r=$?; ",
    "while kill -0 \"$c\" 2>/dev/null; do wait \"$c\"; r=$?; done; ",
    "exit $r",
    "' sandbox-exec \"$d/timedout\" \"$cwd\" \"$@\"; rc=$?; flag=0; ",
    "if [ -e \"$d/timedout\" ]; then flag=1; ",
    "elif [ ! -e \"$d/timedout.armed\" ] && [ \"$rc\" -lt 125 -o \"$rc\" -gt 127 ]; then flag=1; fi; ",
    "printf '\\n%s:%s:%s\\n' \"$tok\" \"$rc\" \"$flag\" >&2; exit 0",
);
