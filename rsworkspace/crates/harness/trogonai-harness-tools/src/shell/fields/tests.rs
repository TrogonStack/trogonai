use serde_json::json;

use super::*;

#[test]
fn shell_action_fields_are_closed_and_command_authority_covers_every_run() {
    assert_eq!(
        contract(Action::Run).allowed,
        &[
            "action",
            "command",
            "cwd",
            "profile",
            "shell",
            "tty",
            "yield_time_ms",
            "timeout_ms",
            "reload",
        ]
    );
    assert_eq!(
        contract(Action::Interact).allowed,
        &["action", "session_id", "chars", "keys", "yield_time_ms"]
    );
    assert_eq!(contract(Action::Stop).allowed, &["action", "session_id", "force"]);
}

#[test]
fn a_run_cannot_take_profile_and_shell_together() {
    assert_eq!(contract(Action::Run).conflicts, &[("profile", "shell")]);
}

#[test]
fn only_the_public_fields_are_advertised() {
    assert!(is_public_field("command"));
    assert!(!is_public_field("authority"));
}

#[test]
fn the_one_action_a_calls_fields_fit_is_inferred() {
    let cases = [
        (json!({"command": "git status"}), Some(Action::Run)),
        (
            json!({"command": "make", "cwd": "src", "yield_time_ms": 30000, "timeout_ms": 600000}),
            Some(Action::Run),
        ),
        (
            json!({"command": "python3", "tty": true, "session_id": null, "chars": "null"}),
            Some(Action::Run),
        ),
        (json!({"session_id": "shell-r", "chars": "y\n"}), Some(Action::Interact)),
        (
            json!({"session_id": "shell-r", "keys": ["enter"]}),
            Some(Action::Interact),
        ),
        (
            json!({"session_id": "shell-r", "yield_time_ms": 5000}),
            Some(Action::Interact),
        ),
        (json!({"session_id": "shell-r", "force": true}), Some(Action::Stop)),
        (json!({"session_id": "shell-r"}), None),
        (json!({"command": "ls", "session_id": "shell-r"}), None),
        (json!({"command": "ls", "force": true}), None),
        (json!({"command": "ls", "note": "why"}), None),
        (json!({"command": null}), None),
        (json!({}), None),
        (json!({"action": "run", "command": "ls"}), None),
        (json!({"action": null, "command": "ls"}), None),
    ];
    for (call, expected) in cases {
        assert_eq!(infer_action(&object(call.clone())), expected, "{call}");
    }
}

fn object(value: serde_json::Value) -> Map<String, Value> {
    value.as_object().expect("an object").clone()
}

#[test]
fn invalid_fields_are_reported_in_sorted_order() {
    let correction = correction(
        Action::Interact,
        &object(json!({
            "action": "interact",
            "session_id": "shell-t",
            "zebra": 1,
            "command": "true",
            "alpha": 3,
        })),
    )
    .expect("three fields interact does not use");
    assert_eq!(correction.invalid_fields, ["alpha", "command", "zebra"]);
}

#[test]
fn a_field_sent_as_null_is_a_field_the_call_is_not_using() {
    let mut sent = object(json!({
        "action": "interact",
        "session_id": "shell-t",
        "command": null,
    }));
    elide_known_nulls(&mut sent);
    assert!(!sent.contains_key("command"));
    assert!(correction(Action::Interact, &sent).is_none());
}

#[test]
fn a_textual_null_placeholder_is_elided_like_null() {
    let mut sent = object(json!({
        "action": "run",
        "command": "true",
        "cwd": "null",
    }));
    elide_known_nulls(&mut sent);
    assert!(!sent.contains_key("cwd"));
}
