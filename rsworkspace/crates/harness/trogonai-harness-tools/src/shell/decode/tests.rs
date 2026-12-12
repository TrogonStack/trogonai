use serde_json::json;
use trogonai_harness_contracts::failure::FieldCorrection;

use super::super::input::ShellKind;
use super::*;

#[test]
fn every_action_decodes_from_the_smallest_call_that_names_it() {
    let calls = [
        (json!({ "action": "run", "command": "true" }), Action::Run),
        (
            json!({ "action": "interact", "session_id": "shell-r" }),
            Action::Interact,
        ),
        (json!({ "action": "stop", "session_id": "shell-r" }), Action::Stop),
    ];
    for (call, action) in calls {
        let input = try_decode(&call).expect("the smallest call for this action");
        assert_eq!(input.action, action);
    }
}

#[test]
fn a_call_without_an_action_decodes_as_the_one_action_it_fits() {
    let run = try_decode(&json!({ "command": "true", "cwd": "src" })).expect("a command with run fields");
    assert_eq!(run.action, Action::Run);
    let interact = try_decode(&json!({ "session_id": "shell-r", "chars": "y" })).expect("a session with chars");
    assert_eq!(interact.action, Action::Interact);
    let stop = try_decode(&json!({ "session_id": "shell-r", "force": true })).expect("a session with force");
    assert_eq!(stop.action, Action::Stop);
    assert!(try_decode(&json!({ "session_id": "shell-r" })).is_err());
    assert!(try_decode(&json!({ "command": "ls", "session_id": "shell-r" })).is_err());
}

#[test]
fn null_fields_are_omitted_and_cross_action_fields_are_refused() {
    let input = try_decode(&json!({
        "action": "run",
        "command": "true",
        "cwd": null,
        "profile": null,
        "tty": false,
        "yield_time_ms": 0,
        "timeout_ms": null,
    }))
    .expect("nulls name fields the run is not using");
    assert_eq!(input.action, Action::Run);
    assert!(input.cwd.is_none());
    assert!(
        try_decode(&json!({
            "action": "interact",
            "session_id": "shell-session",
            "command": "true",
        }))
        .is_err()
    );
}

#[test]
fn action_specific_observation_defaults_apply_when_yield_time_is_omitted() {
    let run = try_decode(&json!({ "action": "run", "command": "true" })).expect("a run without yield_time_ms");
    assert_eq!(run.yield_time_ms, 120_000);
    let interact = try_decode(&json!({
        "action": "interact",
        "session_id": "shell-session",
    }))
    .expect("an interact without yield_time_ms");
    assert_eq!(interact.yield_time_ms, 5_000);
}

#[test]
fn a_run_keeps_a_wait_past_its_cap_so_the_run_can_say_it_was_cut() {
    let run = try_decode(&json!({ "action": "run", "command": "true", "yield_time_ms": 180_000 }))
        .expect("a run asking to wait past the cap still decodes");
    assert_eq!(run.yield_time_ms, 180_000);
    let run = try_decode(&json!({ "action": "run", "command": "true", "yield_time_ms": 900_000 }))
        .expect("a run asking past the interact ceiling still decodes");
    assert_eq!(run.yield_time_ms, 300_000);
}

#[test]
fn a_composite_shell_sent_as_a_string_is_read_as_what_it_describes() {
    let input = try_decode(&json!({
        "action": "run",
        "command": "true",
        "shell": "{\"kind\":\"executable\",\"path\":\"/bin/zsh\"}",
        "tty": true,
    }))
    .expect("a shell sent as a string of JSON");
    let shell = input.shell.expect("the shell that was sent");
    assert_eq!(shell.kind, ShellKind::Executable);
    assert_eq!(shell.path, "/bin/zsh");
}

#[test]
fn a_zero_timeout_is_refused_before_correction_can_retry() {
    let failure = decode(&json!({ "action": "run", "command": "true", "timeout_ms": 0 }), true)
        .expect_err("zero is not a deadline");
    assert!(failure.contains("invalid_shell_request"));
    assert!(!failure.contains("\"retry_with\""));
    assert!(FieldCorrection::inspect(&failure).is_some());
}

#[test]
fn removed_handoff_fields_and_legacy_actions_are_not_calls() {
    assert!(
        try_decode(&json!({
            "action": "run",
            "command": "sleep 30",
            "yield_time_ms": 0,
            "handoff": "next_turn",
        }))
        .is_err()
    );
    assert!(try_decode(&json!({ "action": "wait", "session_id": "shell-session" })).is_err());
}
