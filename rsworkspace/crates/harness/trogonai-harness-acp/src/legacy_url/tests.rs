use std::cell::RefCell;

use std::time::Duration;

use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_mcp::elicitation::Operation;

use super::*;

fn table() -> PendingLegacyUrls {
    PendingLegacyUrls::new(Arc::new(FixedClock::new()))
}

fn origin(server_name: &str) -> InputOrigin<'_> {
    InputOrigin {
        wire: trogonai_harness_mcp::elicitation::Wire::LegacyMcp202506,
        server_name,
        operation: Operation::ToolsCall("open_url"),
        runtime_generation: 1,
        connection_generation: 1,
        client_generation: 1,
        catalog_generation: 1,
        request_generation: 1,
        auth_generation: 1,
        deadline_ms: i64::MAX,
        lifecycle_cancel_flag: None,
    }
}

fn completion<'a>(server_name: &'a str, elicitation_id: &'a str) -> LegacyUrlCompletion<'a> {
    LegacyUrlCompletion {
        server_name,
        elicitation_id,
        runtime_generation: 1,
        connection_generation: 1,
        client_generation: 1,
        auth_generation: 1,
    }
}

#[test]
fn reserving_the_same_server_and_source_id_twice_is_refused() {
    let table = table();
    assert!(table.reserve(&origin("acme"), "src-1", "acp-1", "sess", "call"));
    assert!(!table.reserve(&origin("acme"), "src-1", "acp-2", "sess", "call"));
    // A different source id from the same server is a separate question.
    assert!(table.reserve(&origin("acme"), "src-2", "acp-3", "sess", "call"));
}

#[test]
fn reserving_refuses_once_the_table_is_full() {
    let table = table();
    for i in 0..MAX_PENDING_OUTBOUND {
        assert!(table.reserve(
            &origin("acme"),
            &format!("src-{i}"),
            &format!("acp-{i}"),
            "sess",
            "call"
        ));
    }
    assert!(!table.reserve(&origin("acme"), "src-overflow", "acp-overflow", "sess", "call"));
}

#[test]
fn reserving_prunes_entries_the_same_server_has_moved_past() {
    let table = table();
    assert!(table.reserve(&origin("acme"), "src-1", "acp-1", "sess", "call"));

    let mut moved_on = origin("acme");
    moved_on.connection_generation = 2;
    assert!(table.reserve(&moved_on, "src-2", "acp-2", "sess", "call"));

    // The stale entry is gone, so its acp_id no longer accepts.
    assert_eq!(LegacyUrlAcceptTransition::Missing, table.accept(&moved_on, "acp-1"));
}

#[test]
fn accepting_requires_all_six_generations_to_match() {
    let table = table();
    assert!(table.reserve(&origin("acme"), "src-1", "acp-1", "sess", "call"));

    let mut wrong_catalog = origin("acme");
    wrong_catalog.catalog_generation = 2;
    assert_eq!(
        LegacyUrlAcceptTransition::Missing,
        table.accept(&wrong_catalog, "acp-1")
    );

    assert_eq!(
        LegacyUrlAcceptTransition::AwaitingCompletion,
        table.accept(&origin("acme"), "acp-1")
    );
}

#[test]
fn accepting_an_unknown_id_is_missing() {
    let table = table();
    assert_eq!(
        LegacyUrlAcceptTransition::Missing,
        table.accept(&origin("acme"), "nowhere")
    );
}

#[test]
fn accepting_after_the_server_already_completed_it_finishes_the_interaction() {
    let table = table();
    assert!(table.reserve(&origin("acme"), "src-1", "acp-1", "sess", "call"));
    assert_eq!(
        LegacyUrlConsumeTransition::Consumed(None),
        table.consume(&completion("acme", "src-1"))
    );

    assert_eq!(
        LegacyUrlAcceptTransition::Completed("acp-1".to_string()),
        table.accept(&origin("acme"), "acp-1")
    );
    // It is gone from the table now.
    assert_eq!(
        LegacyUrlAcceptTransition::Missing,
        table.accept(&origin("acme"), "acp-1")
    );
}

#[test]
fn consuming_matches_by_source_id_not_by_acp_id() {
    let table = table();
    assert!(table.reserve(&origin("acme"), "src-1", "acp-1", "sess", "call"));

    assert_eq!(
        LegacyUrlConsumeTransition::Missing,
        table.consume(&completion("acme", "acp-1"))
    );
    assert_eq!(
        LegacyUrlConsumeTransition::Consumed(None),
        table.consume(&completion("acme", "src-1"))
    );
}

#[test]
fn consuming_checks_four_generations_not_six() {
    let table = table();
    assert!(table.reserve(&origin("acme"), "src-1", "acp-1", "sess", "call"));

    let mut wrong_client = completion("acme", "src-1");
    wrong_client.client_generation = 2;
    assert_eq!(LegacyUrlConsumeTransition::Missing, table.consume(&wrong_client));

    // Catalog and request generations are not part of what a completion
    // claims, so they cannot make it mismatch.
    assert_eq!(
        LegacyUrlConsumeTransition::Consumed(None),
        table.consume(&completion("acme", "src-1"))
    );
}

#[test]
fn consuming_after_acceptance_returns_the_acp_id_and_removes_the_entry() {
    let table = table();
    assert!(table.reserve(&origin("acme"), "src-1", "acp-1", "sess", "call"));
    assert_eq!(
        LegacyUrlAcceptTransition::AwaitingCompletion,
        table.accept(&origin("acme"), "acp-1")
    );

    assert_eq!(
        LegacyUrlConsumeTransition::Consumed(Some("acp-1".to_string())),
        table.consume(&completion("acme", "src-1"))
    );
    assert_eq!(
        LegacyUrlConsumeTransition::Missing,
        table.consume(&completion("acme", "src-1"))
    );
}

#[test]
fn removing_by_acp_id_drops_only_that_entry() {
    let table = table();
    assert!(table.reserve(&origin("acme"), "src-1", "acp-1", "sess", "call"));
    assert!(table.reserve(&origin("acme"), "src-2", "acp-2", "sess", "call"));

    table.remove("acp-1");

    assert_eq!(
        LegacyUrlAcceptTransition::Missing,
        table.accept(&origin("acme"), "acp-1")
    );
    assert_eq!(
        LegacyUrlAcceptTransition::AwaitingCompletion,
        table.accept(&origin("acme"), "acp-2")
    );
}

#[test]
fn clearing_drops_every_pending_entry() {
    let table = table();
    assert!(table.reserve(&origin("acme"), "src-1", "acp-1", "sess", "call"));
    assert!(table.reserve(&origin("acme"), "src-2", "acp-2", "sess", "call"));

    table.clear();

    assert_eq!(
        LegacyUrlAcceptTransition::Missing,
        table.accept(&origin("acme"), "acp-1")
    );
    assert!(table.reserve(&origin("acme"), "src-1", "acp-3", "sess", "call"));
}

struct RecordingSink {
    sent: RefCell<Vec<(String, serde_json::Value)>>,
}

impl NotificationSink for RecordingSink {
    fn notify(&self, method: &str, params: &serde_json::Value) {
        self.sent.borrow_mut().push((method.to_string(), params.clone()));
    }
}

#[test]
fn the_sink_publishes_a_completed_acceptance_as_an_elicitation_complete_notification() {
    let pending = Rc::new(table());
    assert!(pending.reserve(&origin("acme"), "src-1", "acp-1", "sess", "call"));
    assert_eq!(
        LegacyUrlConsumeTransition::Consumed(None),
        pending.consume(&completion("acme", "src-1"))
    );

    let sink = LegacyUrlSink::new(
        Rc::clone(&pending),
        RecordingSink {
            sent: RefCell::new(Vec::new()),
        },
    );

    assert_eq!(
        LegacyUrlAcceptTransition::Completed("acp-1".to_string()),
        sink.accept(&origin("acme"), "acp-1")
    );
    sink.publish("acp-1".to_string());

    let sent = sink.notify.sent.borrow();
    assert_eq!(1, sent.len());
    assert_eq!("elicitation/complete", sent[0].0);
    assert_eq!(serde_json::json!({ "elicitationId": "acp-1" }), sent[0].1);
}

#[test]
fn server_awake_millis_follows_the_host_clock() {
    let clock = FixedClock::new();
    assert_eq!(0, server_awake_millis(&clock));
    clock.advance(Duration::from_millis(1_500));
    assert_eq!(1_500, server_awake_millis(&clock));
}
