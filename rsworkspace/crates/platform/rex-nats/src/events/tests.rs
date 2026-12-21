use std::time::{Duration, UNIX_EPOCH};

use buffa::MessageField;
use serde_json::json;
use trogon_std::time::FixedEpochClock;
use trogonai_proto::rex::v1::{BlockSummary, LayerView, Principal, SessionView, WindowView, event_envelope};

use super::*;
use crate::subjects::{BlockKey, SessionKey, WindowKey};

const SESSION_ID: &str = "session:8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const SESSION_KEY: &str = "8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const WINDOW_ID: &str = "window:3173db30-c5f2-4c89-b344-d9a4fd7db621";
const BLOCK_ID: &str = "block:018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3";

fn context() -> EventContext {
    EventContext {
        host: HostAlias::new("host-a").expect("host"),
        rex_host_id: "rex-host-a".to_owned(),
        rex_instance_id: "instance-1".to_owned(),
        state_epoch: StateEpoch::new("epoch-1").expect("epoch"),
        connection_generation: 7,
        producer: Principal {
            kind: Some("service".to_owned()),
            id: Some("rex-nats".to_owned()),
        },
    }
}

fn normalizer() -> EventNormalizer<FixedEpochClock> {
    EventNormalizer::new(context(), FixedEpochClock::from_secs(1_700_000_000))
}

fn raw(seq: u64, payload: serde_json::Value) -> RexEvent {
    RexEvent { seq, payload }
}

fn view(revision: u64, label: &str) -> SessionView {
    SessionView {
        session_id: Some(SESSION_ID.to_owned()),
        display_name: Some("work".to_owned()),
        revision: Some(revision),
        active_window_id: Some(WINDOW_ID.to_owned()),
        windows: vec![WindowView {
            window_id: Some(WINDOW_ID.to_owned()),
            display_name: Some("tab".to_owned()),
            focused_block_id: Some(BLOCK_ID.to_owned()),
            layers: vec![LayerView {
                layer_id: Some("layer-1".to_owned()),
                kind: Some("tiling".to_owned()),
                bounds: vec![0.0, 0.0, 1.0, 1.0],
                layout: MessageField::none(),
                blocks: vec![BlockSummary {
                    block_id: Some(BLOCK_ID.to_owned()),
                    session_id: Some(SESSION_ID.to_owned()),
                    window_id: Some(WINDOW_ID.to_owned()),
                    display_name: Some(label.to_owned()),
                    ..BlockSummary::default()
                }],
                state: None,
            }],
            ..WindowView::default()
        }],
    }
}

fn block_event(name: &str, payload: serde_json::Value) -> serde_json::Value {
    json!({
        "type": "session_event",
        "payload": {
            "session_id": SESSION_ID,
            "event": {
                "type": "block_event",
                "payload": {
                    "block_id": BLOCK_ID,
                    "creator_name": TERMINAL_CREATOR,
                    "name": name,
                    "payload": payload
                }
            }
        }
    })
}

#[derive(Clone, Default)]
struct FakeEnrichment {
    view: Option<SessionView>,
    block: Option<BlockSummary>,
}

#[async_trait::async_trait]
impl EventEnrichment for FakeEnrichment {
    async fn session_view(&self, _session_id: &str) -> Result<Option<SessionView>, EnrichmentError> {
        Ok(self.view.clone())
    }

    async fn block_summary(&self, _session_id: &str, _block_id: &str) -> Result<Option<BlockSummary>, EnrichmentError> {
        Ok(self.block.clone())
    }
}

#[tokio::test]
async fn unknown_rex_events_and_unknown_fields_are_ignored() {
    let normalizer = normalizer();
    let unknown = raw(
        1,
        json!({"type": "clipboard_written", "payload": {"text": "secret"}, "future": true}),
    );
    assert!(
        normalizer
            .normalize(&unknown, &HeldState::default(), &NoEnrichment)
            .await
            .expect("unknown event")
            .is_empty()
    );

    let known = raw(
        2,
        json!({
            "type": "session_created",
            "payload": {
                "session": {"session_id": SESSION_ID, "label": "work", "future_field": 1},
                "future_field": {"nested": true}
            }
        }),
    );
    let events = normalizer
        .normalize(&known, &HeldState::default(), &NoEnrichment)
        .await
        .expect("known event");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].subject.event(), EventKind::SessionCreated);
}

#[tokio::test]
async fn session_created_normalizes_to_the_fixed_envelope() {
    let raw = raw(
        11,
        json!({"type": "session_created", "payload": {"session": {"session_id": SESSION_ID, "label": "work"}}}),
    );
    let events = normalizer()
        .normalize(&raw, &HeldState::default(), &NoEnrichment)
        .await
        .expect("normalize");

    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(
        event.subject.to_string(),
        format!("rex.v1.host.host-a.events.session.{SESSION_KEY}.created")
    );
    assert_eq!(event.envelope.event_type.as_deref(), Some("created"));
    assert_eq!(event.envelope.state_epoch.as_deref(), Some("epoch-1"));
    assert_eq!(event.envelope.rex_event_seq, Some(11));
    assert!(event.event_id().starts_with("evt-"));
    match &event.envelope.data {
        Some(event_envelope::Data::SessionCreated(created)) => {
            assert_eq!(created.session_id.as_deref(), Some(SESSION_ID));
            assert_eq!(created.display_name.as_deref(), Some("work"));
        }
        other => panic!("unexpected data: {other:?}"),
    }
}

#[tokio::test]
async fn stale_view_changed_events_are_dropped() {
    let held = HeldState {
        session_revision: Some(7),
        ..HeldState::default()
    };
    let raw = raw(
        12,
        json!({
            "type": "session_event",
            "payload": {
                "session_id": SESSION_ID,
                "event": {"type": "session_view_changed", "payload": {"revision": 7}}
            }
        }),
    );
    let enrichment = FakeEnrichment {
        view: Some(view(8, "new")),
        block: None,
    };
    assert!(
        normalizer()
            .normalize(&raw, &held, &enrichment)
            .await
            .expect("normalize")
            .is_empty()
    );
}

#[tokio::test]
async fn view_changed_without_enrichment_requests_resync() {
    let held = HeldState {
        session_revision: Some(1),
        ..HeldState::default()
    };
    let raw = raw(
        13,
        json!({
            "type": "session_event",
            "payload": {
                "session_id": SESSION_ID,
                "event": {"type": "session_view_changed", "payload": {"revision": 2}}
            }
        }),
    );
    let events = normalizer()
        .normalize(&raw, &held, &NoEnrichment)
        .await
        .expect("normalize");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].subject.event(), EventKind::SessionResyncRequired);
    match &events[0].envelope.data {
        Some(event_envelope::Data::SessionResyncRequired(required)) => {
            assert_eq!(required.session_id.as_deref(), Some(SESSION_ID));
            assert_eq!(required.session_revision, Some(2));
        }
        other => panic!("unexpected data: {other:?}"),
    }
}

#[tokio::test]
async fn view_changed_emits_block_renames_for_label_changes() {
    let held = HeldState {
        session_revision: Some(8),
        session_view: Some(view(8, "old")),
        block: None,
    };
    let raw = raw(
        14,
        json!({
            "type": "session_event",
            "payload": {
                "session_id": SESSION_ID,
                "event": {"type": "session_view_changed", "payload": {"revision": 9}}
            }
        }),
    );
    let enrichment = FakeEnrichment {
        view: Some(view(9, "new")),
        block: None,
    };
    let events = normalizer()
        .normalize(&raw, &held, &enrichment)
        .await
        .expect("normalize");

    assert_eq!(events.len(), 2);
    assert_eq!(events[0].subject.event(), EventKind::SessionViewChanged);
    assert_eq!(events[1].subject.event(), EventKind::BlockRenamed);
    match &events[1].envelope.data {
        Some(event_envelope::Data::BlockRenamed(renamed)) => {
            assert_eq!(renamed.block_id.as_deref(), Some(BLOCK_ID));
            assert_eq!(renamed.display_name.as_deref(), Some("new"));
            assert_eq!(renamed.session_revision, Some(9));
        }
        other => panic!("unexpected data: {other:?}"),
    }
}

#[tokio::test]
async fn program_status_root_and_child_records_are_replaced_by_id() {
    let normalizer = normalizer();
    let held = HeldState {
        session_revision: Some(3),
        ..HeldState::default()
    };
    let root = raw(
        20,
        block_event(
            "program_status_changed",
            json!({"id": "", "record": {"state": "working", "title": "root"}, "reason": "report"}),
        ),
    );
    let child = raw(
        21,
        block_event(
            "program_status_changed",
            json!({"id": "child-1", "record": {"state": "blocked", "title": "child"}, "reason": "report"}),
        ),
    );

    let root_events = normalizer.normalize(&root, &held, &NoEnrichment).await.expect("root");
    let child_events = normalizer.normalize(&child, &held, &NoEnrichment).await.expect("child");
    assert_eq!(root_events[0].subject.event(), EventKind::ProgramStatusChanged);
    assert_eq!(child_events[0].subject.event(), EventKind::ProgramStatusChanged);

    match &root_events[0].envelope.data {
        Some(event_envelope::Data::ProgramStatusChanged(changed)) => {
            let record = changed.record.as_option().expect("record");
            assert_eq!(changed.record_id.as_deref(), Some(""));
            assert_eq!(record.record_id.as_deref(), Some(""));
            assert_eq!(record.root, Some(true));
            assert_eq!(record.state.as_deref(), Some("working"));
        }
        other => panic!("unexpected data: {other:?}"),
    }
    match &child_events[0].envelope.data {
        Some(event_envelope::Data::ProgramStatusChanged(changed)) => {
            let record = changed.record.as_option().expect("record");
            assert_eq!(changed.record_id.as_deref(), Some("child-1"));
            assert_eq!(record.root, Some(false));
            assert_eq!(record.title.as_deref(), Some("child"));
        }
        other => panic!("unexpected data: {other:?}"),
    }
}

#[tokio::test]
async fn program_status_removed_maps_all_ids() {
    let raw = raw(
        22,
        block_event(
            "program_status_removed",
            json!({"ids": ["", "child-1"], "reason": "clear"}),
        ),
    );
    let events = normalizer()
        .normalize(&raw, &HeldState::default(), &NoEnrichment)
        .await
        .expect("normalize");
    assert_eq!(events.len(), 1);
    match &events[0].envelope.data {
        Some(event_envelope::Data::ProgramStatusRemoved(removed)) => {
            assert_eq!(removed.record_keys.len(), 2);
            assert_eq!(removed.record_keys[0].record_id.as_deref(), Some(""));
            assert_eq!(removed.record_keys[0].root, Some(true));
            assert_eq!(removed.record_keys[1].record_id.as_deref(), Some("child-1"));
            assert_eq!(removed.record_keys[1].root, Some(false));
            assert_eq!(removed.reason.as_deref(), Some("clear"));
        }
        other => panic!("unexpected data: {other:?}"),
    }
}

#[tokio::test]
async fn child_exit_and_cwd_are_normalized() {
    let exited = raw(
        23,
        block_event("child_exited", json!({"exit_code": 137, "error": "killed"})),
    );
    let events = normalizer()
        .normalize(&exited, &HeldState::default(), &NoEnrichment)
        .await
        .expect("exit");
    match &events[0].envelope.data {
        Some(event_envelope::Data::ChildExited(exited)) => {
            assert_eq!(exited.exit_code, Some(137));
            assert_eq!(exited.error.as_deref(), Some("killed"));
        }
        other => panic!("unexpected data: {other:?}"),
    }

    let pwd = raw(
        24,
        block_event(
            "pwd_changed",
            json!({"pwd": "file:///tmp/project", "owner": {"pid": 42, "name": "zsh"}}),
        ),
    );
    let events = normalizer()
        .normalize(&pwd, &HeldState::default(), &NoEnrichment)
        .await
        .expect("pwd");
    match &events[0].envelope.data {
        Some(event_envelope::Data::BlockCwdChanged(changed)) => {
            assert_eq!(changed.pwd.as_deref(), Some("file:///tmp/project"));
            let reporter = changed.reporter.as_option().expect("reporter");
            assert_eq!(reporter.pid, Some(42));
            assert_eq!(reporter.name.as_deref(), Some("zsh"));
        }
        other => panic!("unexpected data: {other:?}"),
    }
}

#[tokio::test]
async fn screen_input_clipboard_and_notification_payloads_never_become_events() {
    let normalizer = normalizer();
    for (index, (name, payload)) in [
        ("clipboard_written", json!({"text": "secret"})),
        ("selection_copied", json!({"text": "secret"})),
        ("desktop_notification", json!({"title": "secret", "body": "secret"})),
        ("title_changed", json!({"title": "secret"})),
        ("process_changed", json!({"generation": 1, "foreground": null})),
        ("program_resume_changed", json!({"records": []})),
        ("url_clicked", json!({"url": "https://example.test"})),
    ]
    .into_iter()
    .enumerate()
    {
        let raw = raw(30 + index as u64, block_event(name, payload));
        assert!(
            normalizer
                .normalize(&raw, &HeldState::default(), &NoEnrichment)
                .await
                .expect("normalize")
                .is_empty(),
            "{name} must not be durable"
        );
    }
}

#[test]
fn screen_invalidation_extracts_ids_without_terminal_content() {
    let raw = raw(
        44,
        block_event(
            "screen_invalidated",
            json!({"session_id": SESSION_ID, "block_id": BLOCK_ID, "content": "secret"}),
        ),
    );

    let invalidated = normalizer().screen_invalidated(&raw).expect("screen invalidation");

    assert_eq!(invalidated.session_id.as_deref(), Some(SESSION_ID));
    assert_eq!(invalidated.block_id.as_deref(), Some(BLOCK_ID));
    assert!(invalidated.observed_at.as_option().is_some());
}

#[test]
fn screen_invalidation_ignores_other_block_events() {
    let raw = raw(45, block_event("pwd_changed", json!({"pwd": "/tmp/project"})));
    assert!(normalizer().screen_invalidated(&raw).is_none());
}

#[tokio::test]
async fn event_ids_are_deterministic_for_the_same_rex_event() {
    let raw = raw(
        40,
        json!({"type": "session_created", "payload": {"session": {"session_id": SESSION_ID, "label": "work"}}}),
    );
    let normalizer = normalizer();
    let first = normalizer
        .normalize(&raw, &HeldState::default(), &NoEnrichment)
        .await
        .expect("first");
    let second = normalizer
        .normalize(&raw, &HeldState::default(), &NoEnrichment)
        .await
        .expect("second");
    assert_eq!(first[0].event_id(), second[0].event_id());
}

#[test]
fn subject_keys_use_the_uuid_portion_of_rex_ids() {
    assert_eq!(key_part(SESSION_ID), SESSION_KEY);
    assert_eq!(
        SessionKey::new(key_part(SESSION_ID)).expect("session").as_str(),
        SESSION_KEY
    );
    assert_eq!(
        WindowKey::new(key_part(WINDOW_ID)).expect("window").as_str(),
        "3173db30-c5f2-4c89-b344-d9a4fd7db621"
    );
    assert_eq!(
        BlockKey::new(key_part(BLOCK_ID)).expect("block").as_str(),
        "018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3"
    );
}

#[tokio::test]
async fn active_window_changed_publishes_on_the_window_subject() {
    let raw = raw(
        12,
        json!({
            "type": "session_event",
            "payload": {
                "session_id": SESSION_ID,
                "event": {"type": "active_window_changed", "payload": {"window_id": WINDOW_ID}}
            }
        }),
    );
    let events = normalizer()
        .normalize(&raw, &HeldState::default(), &NoEnrichment)
        .await
        .expect("normalize");

    assert_eq!(events.len(), 1);
    let window_key = key_part(WINDOW_ID);
    assert_eq!(
        events[0].subject.to_string(),
        format!("rex.v1.host.host-a.events.session.{SESSION_KEY}.window.{window_key}.active_changed")
    );
    match &events[0].envelope.data {
        Some(event_envelope::Data::WindowActiveChanged(changed)) => {
            assert_eq!(changed.session_id.as_deref(), Some(SESSION_ID));
            assert_eq!(changed.active_window_id.as_deref(), Some(WINDOW_ID));
        }
        other => panic!("unexpected data: {other:?}"),
    }
}

#[tokio::test]
async fn active_window_cleared_publishes_nothing() {
    let raw = raw(
        13,
        json!({
            "type": "session_event",
            "payload": {
                "session_id": SESSION_ID,
                "event": {"type": "active_window_changed", "payload": {}}
            }
        }),
    );
    let events = normalizer()
        .normalize(&raw, &HeldState::default(), &NoEnrichment)
        .await
        .expect("normalize");

    assert!(events.is_empty());
}

#[test]
fn round2_pre_epoch_timestamp_has_nonnegative_nanos() {
    let fraction = timestamp_from_system_time(UNIX_EPOCH - Duration::from_nanos(1));
    assert_eq!((fraction.seconds, fraction.nanos), (-1, 999_999_999));
    let whole = timestamp_from_system_time(UNIX_EPOCH - Duration::from_secs(1));
    assert_eq!((whole.seconds, whole.nanos), (-1, 0));
}

#[tokio::test]
async fn round2_view_revision_tracks_the_enriched_view() {
    let notice = raw(
        14,
        json!({
            "type":"session_event", "payload":{"session_id":SESSION_ID,
            "event":{"type":"session_view_changed","payload":{"revision":9}}}
        }),
    );
    let enrichment = FakeEnrichment {
        view: Some(view(10, "new")),
        block: None,
    };
    let events = normalizer()
        .normalize(&notice, &HeldState::default(), &enrichment)
        .await
        .expect("normalize");
    assert_eq!(events[0].envelope.session_revision, Some(10));
}

#[tokio::test]
async fn round3_older_enrichment_keeps_the_requested_session_revision_pending() {
    let notice = raw(
        14,
        json!({
            "type":"session_event", "payload":{"session_id":SESSION_ID,
            "event":{"type":"session_view_changed","payload":{"revision":9}}}
        }),
    );
    let enrichment = FakeEnrichment {
        view: Some(view(8, "old")),
        block: None,
    };
    let events = normalizer()
        .normalize(&notice, &HeldState::default(), &enrichment)
        .await
        .expect("normalize");
    assert!(matches!(&events[0].envelope.data,
        Some(event_envelope::Data::SessionResyncRequired(required)) if required.session_revision == Some(9)
    ));
}

#[tokio::test]
async fn unknown_nested_events_ignore_opaque_payloads_but_known_payloads_are_checked() {
    let normalizer = normalizer();
    for value in [
        json!({"type": "session_event", "payload": {
            "session_id": SESSION_ID, "event": {"type": "future", "payload": [1, false]}
        }}),
        block_event("future", json!([{"future": 1}])),
    ] {
        let event = raw(1, value);
        assert!(normalizer.screen_invalidated(&event).is_none());
        assert!(
            normalizer
                .normalize(&event, &HeldState::default(), &NoEnrichment)
                .await
                .expect("unknown event")
                .is_empty()
        );
    }
    let malformed = raw(2, block_event("pwd_changed", json!({"pwd": false})));
    assert!(matches!(
        normalizer
            .normalize(&malformed, &HeldState::default(), &NoEnrichment)
            .await,
        Err(NormalizeError::Malformed(_))
    ));
}
