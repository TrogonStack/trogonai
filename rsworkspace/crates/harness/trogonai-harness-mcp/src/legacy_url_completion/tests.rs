use super::*;
use crate::elicitation::{Operation, Scope};

fn binding() -> Binding<'static> {
    Binding {
        server_name: "fixture",
        scope: Scope::Operation(Operation::ToolsCall("echo")),
        runtime_generation: 1,
        connection_generation: 2,
        client_generation: 3,
        catalog_generation: 4,
        request_generation: 5,
        auth_generation: 6,
        user_identity: None,
        deadline_ms: 100,
    }
}

fn notification(server_name: &'static str) -> LegacyUrlCompletionIdentity<'static> {
    LegacyUrlCompletionIdentity {
        server_name,
        elicitation_id: "r-elicitation",
        runtime_generation: 1,
        connection_generation: 2,
        client_generation: 3,
        catalog_generation: 4,
        auth_generation: 6,
    }
}

#[test]
fn only_a_matching_live_identity_records_a_completion() {
    let mut waiter = Waiter::new(binding(), vec!["r-elicitation"]);

    assert!(!waiter.apply(&notification("other"), 50));
    assert!(!waiter.completed()[0]);
    assert_eq!(waiter.signal().status(), Status::Pending);

    assert!(waiter.apply(&notification("fixture"), 50));
    assert!(waiter.completed()[0]);
    assert_eq!(waiter.signal().status(), Status::Completed);
    assert!(waiter.signal().is_awake());
}

#[test]
fn a_group_settles_only_once_every_member_has_finished() {
    let mut waiter = Waiter::new(binding(), vec!["r-elicitation", "elicitation-2"]);

    assert!(waiter.apply(&notification("fixture"), 50));
    assert_eq!(waiter.signal().status(), Status::Pending);
    assert!(!waiter.signal().is_awake());

    let second = LegacyUrlCompletionIdentity {
        elicitation_id: "elicitation-2",
        ..notification("fixture")
    };
    assert!(waiter.apply(&second, 50));
    assert_eq!(waiter.signal().status(), Status::Completed);
}

#[test]
fn a_settled_group_records_nothing_further() {
    let mut waiter = Waiter::new(binding(), vec!["r-elicitation"]);
    assert!(waiter.apply(&notification("fixture"), 50));
    assert!(!waiter.apply(&notification("fixture"), 50));
}

#[test]
fn a_wire_notification_reaches_only_the_group_that_asked() {
    let waiter = Waiter::new(binding(), vec!["r-elicitation"]);
    let wire = WireCompletionIdentity {
        server_name: "fixture",
        elicitation_id: "r-elicitation",
        runtime_generation: 1,
        connection_generation: 2,
        client_generation: 3,
        auth_generation: 6,
    };
    assert!(waiter.targets(&wire));

    for reconnected in [
        WireCompletionIdentity {
            connection_generation: 7,
            ..wire
        },
        WireCompletionIdentity {
            auth_generation: 9,
            ..wire
        },
        WireCompletionIdentity {
            elicitation_id: "elicitation-2",
            ..wire
        },
        WireCompletionIdentity {
            server_name: "other",
            ..wire
        },
    ] {
        assert!(!waiter.targets(&reconnected), "{reconnected:?}");
    }
}

#[test]
fn a_candidate_is_the_same_elicitation_only_on_the_same_attempt() {
    let waiter = Waiter::new(binding(), vec!["r-elicitation"]);
    let candidate = Candidate {
        server_name: "fixture".into(),
        elicitation_id: "r-elicitation".into(),
        runtime_generation: 1,
        connection_generation: 2,
        client_generation: 3,
        auth_generation: 6,
        status: CandidateStatus::default(),
    };
    let wire = WireCompletionIdentity {
        server_name: "fixture",
        elicitation_id: "r-elicitation",
        runtime_generation: 1,
        connection_generation: 2,
        client_generation: 3,
        auth_generation: 6,
    };

    assert!(candidate.matches_wire(&wire));
    assert!(candidate.matches_waiter_id(&waiter, "r-elicitation"));
    assert!(!candidate.matches_waiter_id(&waiter, "elicitation-2"));
    assert!(!candidate.matches_wire(&WireCompletionIdentity {
        connection_generation: 7,
        ..wire
    }));

    let recovered = Candidate {
        connection_generation: 7,
        ..candidate
    };
    assert!(!recovered.matches_waiter_id(&waiter, "r-elicitation"));
    assert_eq!(recovered.status, CandidateStatus::Issued);
}
