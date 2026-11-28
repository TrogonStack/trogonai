use super::*;
use crate::ToolOutcomeKind;

fn call(turn: u64, id: &str) -> ToolLifecycleId {
    ToolLifecycleId::new(TurnId::new(turn), ToolCallId::new(id).expect("a call id"))
}

#[test]
fn legacy_activity_counts_keep_their_slots_without_an_mcp_tally() {
    let counts: ActivityCounts = serde_json::from_str("[1,2,3,4,5,6,7,8]").expect("legacy counters");
    assert_eq!(counts.of(ToolActivityKind::Command), 6);
    assert_eq!(counts.of(ToolActivityKind::Ask), 8);
    assert_eq!(counts.of(ToolActivityKind::Mcp), 0);
    let mut current = counts;
    current.record(ToolActivityKind::Mcp);
    let encoded = serde_json::to_string(&current).expect("current counters");
    assert_eq!(
        serde_json::from_str::<ActivityCounts>(&encoded).expect("roundtrip"),
        current
    );
    assert!(serde_json::from_str::<ActivityCounts>("[1,2]").is_err());
}

#[test]
fn every_event_names_the_turn_it_belongs_to() {
    let id = call(7, "r-call");
    let events = [
        ToolLifecycleEvent::Provisional(ProvisionalTool {
            id: id.clone(),
            presentation_group: None,
            tool_name: None,
            activity_kind: ToolActivityKind::Read,
        }),
        ToolLifecycleEvent::Progress {
            id: id.clone(),
            text: "half way".to_owned(),
        },
        ToolLifecycleEvent::Terminal(FinishedTool {
            id: id.clone(),
            outcome: ToolOutcome::new(ToolOutcomeKind::Completed, "read 40 lines"),
            result: None,
            result_memory: None,
            command_artifact_handle: None,
        }),
        ToolLifecycleEvent::TurnFinished(TurnFinished {
            turn: TurnId::new(7),
            outcome: TurnPresentationOutcome::Completed,
        }),
    ];

    for event in &events {
        assert_eq!(event.turn(), TurnId::new(7));
    }
    assert_eq!(events[0].tool(), Some(&id));
    assert_eq!(events[3].tool(), None);
}

#[test]
fn an_authoritative_start_says_which_provisional_entry_it_settles() {
    let started = StartedTool {
        id: call(1, "call_authoritative"),
        presentation_group: Some(ToolPresentationGroupId::new(TurnId::new(1), StepId::new(4))),
        reconciles: Some(ToolCallId::new("call_provisional").expect("a call id")),
        tool_name: ToolName::new("read_file").expect("a tool name"),
        activity_kind: ToolActivityKind::Read,
        arguments_json: Some("{\"path\":\"README.md\"}".to_owned()),
        place_after_current_transcript: false,
        resolved_display_target: None,
    };

    assert_eq!(
        started.reconciles.as_ref().map(ToolCallId::as_str),
        Some("call_provisional"),
    );
    assert_ne!(started.id.call.as_str(), "call_provisional");
}

#[test]
fn a_turn_counts_each_kind_of_work_separately() {
    let mut counts = ActivityCounts::default();
    counts.record(ToolActivityKind::Read);
    counts.record(ToolActivityKind::Read);
    counts.record(ToolActivityKind::Command);

    assert_eq!(counts.of(ToolActivityKind::Read), 2);
    assert_eq!(counts.of(ToolActivityKind::Command), 1);
    assert_eq!(counts.of(ToolActivityKind::Edit), 0);
    assert_eq!(counts.total(), 3);
}

#[test]
fn every_activity_kind_has_a_tally_of_its_own() {
    let mut counts = ActivityCounts::default();
    for kind in ToolActivityKind::ALL {
        counts.record(kind);
    }
    for kind in ToolActivityKind::ALL {
        assert_eq!(counts.of(kind), 1);
    }
    assert_eq!(counts.total(), ToolActivityKind::ALL.len() as u32);
}

#[test]
fn a_turn_that_has_not_started_has_no_clock_to_show() {
    let state = StreamState::default();
    assert!(!state.active);
    assert_eq!(state.timing.started, None);
    assert!(!state.timing.is_waiting());

    let waiting = TurnTiming {
        started: Some(UnixMillis::new(1_000)),
        waiting_since: Some(UnixMillis::new(2_500)),
    };
    assert!(waiting.is_waiting());
}

#[test]
fn a_lifecycle_event_survives_a_round_trip_through_json() {
    let event = ToolLifecycleEvent::Terminal(FinishedTool {
        id: call(3, "call_9"),
        outcome: ToolOutcome::new(ToolOutcomeKind::Denied, "not allowed to write there"),
        result: None,
        result_memory: None,
        command_artifact_handle: Some("artifact-1".to_owned()),
    });

    let encoded = serde_json::to_string(&event).expect("an event encodes");
    assert!(encoded.contains("\"terminal\""));
    assert_eq!(
        serde_json::from_str::<ToolLifecycleEvent>(&encoded).expect("an event decodes"),
        event,
    );
}
