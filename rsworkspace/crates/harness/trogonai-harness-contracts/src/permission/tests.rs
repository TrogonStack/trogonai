#[test]
fn a_mode_a_person_wrote_down_is_the_mode_it_reads_as() {
    for mode in PermissionMode::ALL {
        assert_eq!(PermissionMode::parse(mode.label()), Some(mode));
    }
    assert_eq!(PermissionMode::parse("AUTO"), Some(PermissionMode::Auto));
    assert_eq!(PermissionMode::parse("Yolo"), Some(PermissionMode::Yolo));
}

#[test]
fn the_name_status_output_gives_unrestricted_mode_also_reads_back() {
    for raw in ["full access", "full-access", "Full Access", "FULL-ACCESS"] {
        assert_eq!(PermissionMode::parse(raw), Some(PermissionMode::Yolo), "{raw:?}");
    }
    assert_eq!(
        PermissionMode::parse(PermissionMode::Yolo.display_label()),
        Some(PermissionMode::Yolo)
    );
}

#[test]
fn a_word_that_is_not_a_mode_names_no_mode() {
    for raw in ["", "always", "auto ", "aut", "autoo"] {
        assert_eq!(PermissionMode::parse(raw), None, "{raw:?}");
    }
}

#[test]
fn an_action_a_rule_was_written_with_is_the_action_it_reads_as() {
    for action in PermissionAction::ALL {
        assert_eq!(PermissionAction::parse(action.label()), Some(action));
    }
    assert_eq!(PermissionAction::parse("Deny"), Some(PermissionAction::Deny));
    assert_eq!(PermissionAction::parse("reject"), None);
}
use super::*;

#[test]
fn reason_reads_across_every_arm() {
    assert_eq!(PermissionDecision::allow("fine").reason(), "fine");
    assert_eq!(PermissionDecision::policy_denied("nope").reason(), "nope");
    let ask = PermissionDecision::Ask {
        reason: "confirm".into(),
        suggested_grants: Vec::new(),
    };
    assert_eq!(ask.reason(), "confirm");
}

#[test]
fn a_mode_is_shown_by_the_name_it_is_configured_by() {
    for mode in [PermissionMode::Ask, PermissionMode::Auto, PermissionMode::Yolo] {
        let written = serde_json::to_string(&mode).expect("a mode serializes");
        assert_eq!(written, format!("\"{}\"", mode.label()));
    }
}

#[test]
fn unrestricted_mode_has_a_human_readable_display_label() {
    assert_eq!(PermissionMode::Ask.display_label(), "ask");
    assert_eq!(PermissionMode::Auto.display_label(), "auto");
    assert_eq!(PermissionMode::Yolo.display_label(), "full access");
    assert_eq!(PermissionMode::Yolo.label(), "yolo");
}

#[test]
fn only_allow_proceeds() {
    assert!(PermissionDecision::allow("fine").is_allowed());
    assert!(!PermissionDecision::policy_denied("nope").is_allowed());
}

#[test]
fn literal_grants_round_trip_without_reinterpreting_legacy_patterns() {
    let legacy = serde_json::json!({"permission": "read", "pattern": "/w/scope*.txt"});
    let pattern: SessionGrant = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(pattern, SessionGrant::new("read", "/w/scope*.txt"));
    assert_eq!(serde_json::to_value(&pattern).unwrap(), legacy);
    let literal = SessionGrant::exact("read", "/w/scope*.txt");
    assert_ne!(literal, pattern);
    let encoded = serde_json::to_value(&literal).unwrap();
    assert_eq!(encoded["target_matching"], "literal");
    assert_eq!(serde_json::from_value::<SessionGrant>(encoded).unwrap(), literal);
    assert_eq!(
        SessionGrant::exact("read", "/w/plain.txt"),
        SessionGrant::new("read", "/w/plain.txt")
    );
    for mode in [
        serde_json::json!("future"),
        serde_json::Value::Null,
        serde_json::json!(1),
    ] {
        let mut unknown = legacy.clone();
        unknown["target_matching"] = mode;
        assert!(serde_json::from_value::<SessionGrant>(unknown).is_err());
    }
}
