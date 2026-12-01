use super::*;

#[test]
fn every_public_field_is_named_in_the_schema_list() {
    assert_eq!(PUBLIC_FIELD_NAMES.len(), 12);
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
