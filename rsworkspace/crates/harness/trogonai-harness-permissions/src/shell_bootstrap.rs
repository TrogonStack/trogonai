//! The script a captured terminal session sources before anything else runs.
//!
//! Every path in the script is passed through [`shell_word`], including the
//! ones the runtime chose itself. The command file's contents are read with `$(< path)`
//! and run through `builtin eval` rather than being pasted into the script,
//! because the command is text somebody else wrote and pasting it would let it
//! end the quoting the script depends on.

use std::fmt::Write as _;

use trogonai_harness_host::AgentIdentity;

use crate::login_shell::ShellKind;
use crate::shell_invocation::{ZSH_COMMAND_PRELUDE, shell_word};

mod constants;
use constants::WRITE_CANNOT_FAIL;
pub use constants::{BOOTSTRAP_FAILURE_STATUS, COMMAND_STARTED_EVENT, CONTROL_FLAG, SHELL_READY_EVENT};

/// The script a captured shell sources, as text.
///
/// `command_path` names a file holding the command to run; without one the script only
/// announces that the shell is up, which is what an interactive session with nothing queued
/// needs. A zsh bootstrap turns off `equals` expansion right before the command.
#[must_use]
pub fn bootstrap_script(
    kind: ShellKind,
    executable: &str,
    control_path: &str,
    nonce: &str,
    command_path: Option<&str>,
) -> String {
    let mut script = String::from("set +x; ");
    script.push_str(&AgentIdentity::TROGONAI.export_statement());
    if let Some(path) = command_path {
        write!(
            script,
            "trogonai_terminal_command=$(< {}) || exit {BOOTSTRAP_FAILURE_STATUS}; ",
            shell_word(path)
        )
        .expect(WRITE_CANNOT_FAIL);
    }
    push_marker(&mut script, executable, control_path, nonce, SHELL_READY_EVENT);
    if command_path.is_some() {
        write!(script, " || exit {BOOTSTRAP_FAILURE_STATUS}; ").expect(WRITE_CANNOT_FAIL);
        push_marker(&mut script, executable, control_path, nonce, COMMAND_STARTED_EVENT);
        write!(script, " || exit {BOOTSTRAP_FAILURE_STATUS}; ").expect(WRITE_CANNOT_FAIL);
        if kind == ShellKind::Zsh {
            script.push_str(ZSH_COMMAND_PRELUDE);
        }
        writeln!(
            script,
            "builtin eval -- \"$trogonai_terminal_command\"; \
             trogonai_terminal_status=$?; exit \"$trogonai_terminal_status\""
        )
        .expect(WRITE_CANNOT_FAIL);
    } else {
        writeln!(script, " || exit {BOOTSTRAP_FAILURE_STATUS}").expect(WRITE_CANNOT_FAIL);
    }
    script
}

/// The line that makes a shell read the bootstrap.
///
/// `.` rather than `source`, because `.` is the one every supported shell has.
#[must_use]
pub fn source_command(bootstrap_path: &str) -> String {
    format!(". {}\n", shell_word(bootstrap_path))
}

/// One announcement, as the command that makes it.
///
/// The nonce is what stops anything else on the machine from announcing a moment on this
/// session's behalf.
fn push_marker(script: &mut String, executable: &str, control_path: &str, nonce: &str, event: &str) {
    script.push_str(&shell_word(executable));
    for word in [CONTROL_FLAG, control_path, nonce, event] {
        script.push(' ');
        script.push_str(&shell_word(word));
    }
}

#[cfg(test)]
mod tests;
