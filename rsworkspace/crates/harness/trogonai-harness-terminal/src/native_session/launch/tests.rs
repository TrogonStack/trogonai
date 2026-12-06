use std::num::NonZeroU8;

use super::*;

fn shell_path(text: &str) -> ShellPath {
    ShellPath::new(text).expect("a shell path")
}

#[test]
fn a_login_shell_is_pinned_to_a_clean_start() {
    let pinned = pinned_shell(&ShellSpec::UserLogin, shell_path("/bin/bash"));
    assert_eq!(
        ShellSpec::Executable {
            path: shell_path("/bin/bash"),
            clean_start: false,
        },
        pinned
    );
}

#[test]
fn an_executable_shell_keeps_its_own_clean_start() {
    let requested = ShellSpec::Executable {
        path: shell_path("/usr/bin/zsh"),
        clean_start: true,
    };
    let pinned = pinned_shell(&requested, shell_path("/usr/bin/zsh"));
    assert_eq!(
        ShellSpec::Executable {
            path: shell_path("/usr/bin/zsh"),
            clean_start: true,
        },
        pinned
    );
}

#[test]
fn an_exit_code_becomes_an_exited_outcome() {
    assert_eq!(Some(ReturnOutcome::Exited(23)), outcome_from_term(ExitStatus::Code(23)));
}

#[test]
fn a_nonzero_signal_becomes_a_signal_outcome() {
    assert_eq!(
        Some(ReturnOutcome::Signal(NonZeroU8::new(15).expect("nonzero"))),
        outcome_from_term(ExitStatus::Signal(15))
    );
}

#[test]
fn a_zero_signal_has_no_outcome() {
    assert_eq!(None, outcome_from_term(ExitStatus::Signal(0)));
}

#[test]
fn exited_and_signalled_outcomes_are_terminal() {
    assert!(return_outcome_is_terminal(&ReturnOutcome::Exited(0)));
    assert!(return_outcome_is_terminal(&ReturnOutcome::Signal(
        NonZeroU8::new(9).expect("nonzero")
    )));
}

#[test]
fn every_other_outcome_is_not_terminal() {
    assert!(!return_outcome_is_terminal(&ReturnOutcome::Started));
    assert!(!return_outcome_is_terminal(&ReturnOutcome::ConditionMet));
    assert!(!return_outcome_is_terminal(&ReturnOutcome::SafetyCeiling));
    assert!(!return_outcome_is_terminal(&ReturnOutcome::Cancelled));
}
