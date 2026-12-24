use super::*;

#[test]
fn every_public_field_is_named_in_the_schema_list() {
    assert_eq!(PUBLIC_FIELD_NAMES.len(), 13);
    assert!(PUBLIC_FIELD_NAMES.contains(&"action"));
    assert!(PUBLIC_FIELD_NAMES.contains(&"session_id"));
}

#[test]
fn each_action_is_read_back_under_its_wire_name() {
    for action in Action::ALL {
        let raw = format!(r#"{{"action":"{}"}}"#, action.label());
        let input: Input = serde_json::from_str(&raw).expect("a valid action");
        assert_eq!(input.action, action);
    }
}

fn interact(arguments: serde_json::Value) -> Input {
    serde_json::from_value(arguments).expect("a valid interaction")
}

#[test]
fn each_key_is_read_back_under_its_wire_name() {
    for key in Key::ALL {
        let input = interact(serde_json::json!({"action": "interact", "keys": [key.label()]}));
        assert_eq!(input.keys, [key]);
        assert!(input.sends_input());
    }
}

#[test]
fn chars_are_typed_before_the_keys_and_the_keys_keep_their_order() {
    let input = interact(serde_json::json!({
        "action": "interact",
        "chars": "ledger",
        "keys": ["down", "enter", "ctrl-c", "ctrl-d", "up"],
    }));
    assert_eq!(
        input.writes(),
        [
            WritePayload::Text("ledger".to_owned()),
            WritePayload::Keys(vec![NamedKey::ArrowDown, NamedKey::Enter]),
            WritePayload::Controls(vec![ControlInput::CTRL_C, ControlInput::CTRL_D]),
            WritePayload::Keys(vec![NamedKey::ArrowUp]),
        ]
    );
}

#[test]
fn empty_chars_and_keys_send_nothing() {
    let input = interact(serde_json::json!({"action": "interact", "chars": "", "keys": []}));
    assert!(!input.sends_input());
    assert!(input.writes().is_empty());
}

#[test]
fn an_escape_spelled_in_chars_is_typed_as_written() {
    for spelling in ["U+0003", "\\x03", "\\^C", "\\u001b[B"] {
        let input = interact(serde_json::json!({"action": "interact", "chars": spelling}));
        assert_eq!(input.writes(), [WritePayload::Text(spelling.to_owned())]);
    }
}
