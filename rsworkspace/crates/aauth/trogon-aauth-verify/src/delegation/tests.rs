use super::*;

fn act(agent: &str, next: Option<Act>) -> Act {
    Act {
        agent: agent.to_string(),
        act: next.map(Box::new),
    }
}

#[test]
fn is_valid_agent_identifier_accepts_draft_examples() {
    assert!(is_valid_agent_identifier("aauth:assistant-v2@agent.example"));
    assert!(is_valid_agent_identifier("aauth:planner.7f3c@vendor.example"));
    assert!(is_valid_agent_identifier("aauth:planner.7f3c+search1@vendor.example"));
}

#[test]
fn is_valid_agent_identifier_rejects_draft_invalid_examples() {
    assert!(!is_valid_agent_identifier("My Agent@agent.example"));
    assert!(!is_valid_agent_identifier("@agent.example"));
    assert!(!is_valid_agent_identifier("agent@http://agent.example"));
}

#[test]
fn is_valid_agent_identifier_rejects_missing_scheme() {
    assert!(!is_valid_agent_identifier("assistant@agent.example"));
}

#[test]
fn is_valid_agent_identifier_rejects_missing_at_separator() {
    assert!(!is_valid_agent_identifier("aauth:assistant.agent.example"));
}

#[test]
fn is_valid_agent_identifier_rejects_empty_local() {
    assert!(!is_valid_agent_identifier("aauth:@agent.example"));
}

#[test]
fn is_valid_agent_identifier_rejects_uppercase_in_local() {
    assert!(!is_valid_agent_identifier("aauth:Assistant@agent.example"));
}

#[test]
fn is_valid_agent_identifier_rejects_empty_domain() {
    assert!(!is_valid_agent_identifier("aauth:assistant@"));
}

#[test]
fn is_valid_agent_identifier_rejects_domain_with_scheme_separator() {
    assert!(!is_valid_agent_identifier("aauth:assistant@http://agent.example"));
}

#[test]
fn is_valid_agent_identifier_rejects_local_over_255_bytes() {
    let long_local = "a".repeat(256);
    let id = format!("aauth:{long_local}@agent.example");
    assert!(!is_valid_agent_identifier(&id));
}

#[test]
fn is_valid_agent_identifier_accepts_a_local_of_exactly_255_bytes() {
    let id = format!("aauth:{}@agent.example", "a".repeat(255));
    assert!(is_valid_agent_identifier(&id));
}

#[test]
fn verify_act_chain_accepts_single_hop() {
    let a = act("aauth:asst@agent.example", None);
    verify_act_chain(&a).expect("single hop is valid");
}

#[test]
fn verify_act_chain_accepts_nested_sub_agent_inside_chain_example() {
    // Mirrors the draft's "A sub-agent inside a chain" example.
    let a = act(
        "aauth:booking@booking.example",
        Some(act("aauth:asst@agent.example", None)),
    );
    verify_act_chain(&a).expect("nested chain is valid");
}

#[test]
fn verify_act_chain_rejects_invalid_identifier_at_root() {
    let a = act("not-a-valid-identifier", None);
    let err = verify_act_chain(&a).unwrap_err();
    assert!(matches!(err, DelegationError::InvalidAgentIdentifier { depth: 0, .. }));
}

#[test]
fn verify_act_chain_rejects_invalid_identifier_when_nested() {
    let a = act("aauth:booking@booking.example", Some(act("bad identifier", None)));
    let err = verify_act_chain(&a).unwrap_err();
    assert!(matches!(err, DelegationError::InvalidAgentIdentifier { depth: 1, .. }));
}

#[test]
fn verify_act_chain_rejects_too_deep_chain() {
    let mut current = act("aauth:leaf@agent.example", None);
    for i in 0..MAX_CHAIN_DEPTH {
        current = act(&format!("aauth:hop{i}@agent.example"), Some(current));
    }
    let err = verify_act_chain(&current).unwrap_err();
    assert!(matches!(err, DelegationError::TooDeep));
}

#[test]
fn flatten_act_chain_orders_upstream_first() {
    let a = act(
        "aauth:booking@booking.example",
        Some(act("aauth:asst@agent.example", None)),
    );
    let flat = flatten_act_chain(&a);
    assert_eq!(
        flat,
        vec![
            FlattenedActEntry {
                depth: 0,
                agent: "aauth:booking@booking.example".into()
            },
            FlattenedActEntry {
                depth: 1,
                agent: "aauth:asst@agent.example".into()
            },
        ]
    );
}

#[test]
fn flatten_act_chain_single_hop() {
    let a = act("aauth:asst@agent.example", None);
    let flat = flatten_act_chain(&a);
    assert_eq!(flat.len(), 1);
    assert_eq!(flat[0].depth, 0);
}

#[test]
fn flatten_act_chain_truncates_at_max_depth_without_erroring() {
    let mut current = act("aauth:leaf@agent.example", None);
    for i in 0..MAX_CHAIN_DEPTH {
        current = act(&format!("aauth:hop{i}@agent.example"), Some(current));
    }
    let flat = flatten_act_chain(&current);
    assert_eq!(flat.len(), MAX_CHAIN_DEPTH);
    assert_eq!(flat.last().unwrap().depth, MAX_CHAIN_DEPTH - 1);
}

#[test]
fn delegation_error_display_messages_are_distinct() {
    let cases = [
        format!(
            "{}",
            DelegationError::InvalidAgentIdentifier {
                depth: 0,
                agent: "x".into()
            }
        ),
        format!("{}", DelegationError::TooDeep),
    ];
    assert_ne!(cases[0], cases[1]);
}

fn chain_of(hops: usize) -> Option<Act> {
    (0..hops).fold(None, |inner, hop| {
        Some(act(&format!("aauth:hop{hop}@agent.example"), inner))
    })
}

#[test]
fn an_extended_chain_checks_the_intermediary_too() {
    let err = verify_extended_act_chain("Not An Agent", None).unwrap_err();
    assert!(matches!(err, DelegationError::InvalidAgentIdentifier { depth: 0, .. }));
    verify_extended_act_chain("aauth:intermediary@agent.example", None).expect("a first hop is valid");
}

#[test]
fn an_extended_chain_counts_the_intermediary_hop_against_the_depth_limit() {
    let intermediary = "aauth:intermediary@agent.example";
    let full = chain_of(MAX_CHAIN_DEPTH);
    let one_short = chain_of(MAX_CHAIN_DEPTH - 1);

    verify_act_chain(full.as_ref().unwrap()).expect("the upstream chain alone is within the limit");
    assert!(matches!(
        verify_extended_act_chain(intermediary, full.as_ref()),
        Err(DelegationError::TooDeep)
    ));
    verify_extended_act_chain(intermediary, one_short.as_ref()).expect("one hop below the limit extends");
}

#[test]
fn an_extended_chain_reports_upstream_entries_at_their_extended_depth() {
    let upstream = act("aauth:hop@agent.example", Some(act("Bad", None)));
    let err = verify_extended_act_chain("aauth:intermediary@agent.example", Some(&upstream)).unwrap_err();
    assert!(matches!(err, DelegationError::InvalidAgentIdentifier { depth: 2, .. }));
}
