use super::*;
use trogonai_harness_contracts::ShellProfile;

#[test]
fn a_run_command_must_be_nonempty_and_bounded() {
    let mut input = Input {
        action: Action::Run,
        command: Some(String::new()),
        cwd: None,
        profile: None,
        shell: None,
        tty: false,
        yield_time_ms: 30_000,
        timeout_ms: None,
        reload: false,
        session_id: None,
        chars: None,
        keys: Vec::new(),
        force: false,
    };
    assert_eq!(
        argument_problem(&input),
        Some("request.command must contain 1-65536 bytes.")
    );
    input.command = Some("true".to_owned());
    assert!(argument_problem(&input).is_none());
}

#[test]
fn a_zero_timeout_is_refused_before_execution() {
    let input = Input {
        action: Action::Run,
        command: Some("true".to_owned()),
        cwd: None,
        profile: None,
        shell: None,
        tty: false,
        yield_time_ms: 30_000,
        timeout_ms: Some(0),
        reload: false,
        session_id: None,
        chars: None,
        keys: Vec::new(),
        force: false,
    };
    assert_eq!(
        argument_problem(&input),
        Some("request.timeout_ms must be at least 1; choose the intended deadline.")
    );
}

#[test]
fn interact_wait_bounds_empty_observations_without_delaying_writes() {
    let cases = [
        (false, 0, 5_000),
        (false, 1_000, 5_000),
        (false, 5_000, 5_000),
        (false, 45_000, 45_000),
        (false, 300_000, 300_000),
        (true, 0, 0),
        (true, 1_000, 1_000),
        (true, 300_000, 300_000),
    ];
    for (has_input, requested, expected) in cases {
        assert_eq!(
            effective_interact_yield_time(has_input, requested),
            expected,
            "has_input={has_input} requested={requested}"
        );
    }
}

#[test]
fn profile_and_shell_cannot_both_be_named_on_a_run() {
    let input = Input {
        action: Action::Run,
        command: Some("true".to_owned()),
        cwd: None,
        profile: Some(ShellProfile::User),
        shell: Some(super::super::input::ShellInput {
            kind: super::super::input::ShellKind::Executable,
            path: "/bin/bash".to_owned(),
            clean_start: false,
        }),
        tty: false,
        yield_time_ms: 30_000,
        timeout_ms: None,
        reload: false,
        session_id: None,
        chars: None,
        keys: Vec::new(),
        force: false,
    };
    assert_eq!(
        argument_problem(&input),
        Some("Choose either request.profile or request.shell.")
    );
}
