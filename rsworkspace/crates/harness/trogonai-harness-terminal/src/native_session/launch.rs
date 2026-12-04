//! Pure judgments made around launching and ending a native pty session.

use trogonai_harness_host::process::ExitStatus;

use crate::result::ReturnOutcome;
use crate::shell::ShellSpec;
use crate::text::ShellPath;

/// The shell a launch actually runs, once its login shell has been resolved
/// to `resolved_path`.
///
/// A login shell never starts clean: only a named executable's own
/// `clean_start` carries through.
pub(crate) fn pinned_shell(requested: &ShellSpec, resolved_path: ShellPath) -> ShellSpec {
    let clean_start = match requested {
        ShellSpec::UserLogin => false,
        ShellSpec::Executable { clean_start, .. } => *clean_start,
    };
    ShellSpec::Executable {
        path: resolved_path,
        clean_start,
    }
}

/// What a child's exit status means as a [`ReturnOutcome`], when it means
/// anything at all.
///
/// Answers `None` for a signal that casts to zero: a session cannot have
/// ended by a signal with no number.
pub(crate) const fn outcome_from_term(status: ExitStatus) -> Option<ReturnOutcome> {
    match status {
        ExitStatus::Code(code) => Some(ReturnOutcome::Exited(code as u8)),
        ExitStatus::Signal(signal) => match std::num::NonZeroU8::new(signal as u8) {
            Some(signal) => Some(ReturnOutcome::Signal(signal)),
            None => None,
        },
    }
}

/// Whether a wait outcome ends a session, rather than merely reporting on
/// one still running.
pub(crate) const fn return_outcome_is_terminal(outcome: &ReturnOutcome) -> bool {
    matches!(outcome, ReturnOutcome::Exited(_) | ReturnOutcome::Signal(_))
}

#[cfg(test)]
mod tests;
