use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::Mode as FileMode;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::Mode as HoldMode;
use trogonai_harness_types::config::EffortName;
use trogonai_harness_types::operation::BoundOperationId;

use super::*;

const SESSION_PATH: &str = "/home/p/.trogonai-agent/sessions/s1";
const DIGEST: &str = "0000000000000000000000000000000000000000000000000000000000000000";
const ROOT_CONTEXT: &str = "current_request: inspect the requested file\n";

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a session id")
}

fn work(raw: &str) -> OperationId {
    OperationId::new(raw).expect("an operation id")
}

fn reason(raw: &str) -> CancellationReason {
    CancellationReason::new(raw).expect("a cancellation reason")
}

fn test_record() -> Record {
    Record {
        child_id: session("child-id"),
        generation: 0,
        parent_id: Some(session("parent-id")),
        mode: Mode::Persistent,
        configuration: Configuration {
            name: SubagentName::new("research").expect("a subagent name"),
            model: None,
            effort: Some(trogonai_harness_types::config::ReasoningEffort::Named(
                EffortName::new("future-tier").expect("an effort name"),
            )),
            permission_mode: PermissionMode::Yolo,
            notifications: NotificationPolicy::validated(NotificationPolicyInput {
                milestones: vec!["halfway".to_owned()],
                report_interval_ms: Some(1000),
                report_duration_ms: Some(5000),
                stop_conditions: vec![StopCondition::Terminal, StopCondition::DurationElapsed],
                ..NotificationPolicyInput::default()
            })
            .expect("a notification policy"),
            access: ChildAccess::Full,
            isolation: ChildIsolation::Shared,
        },
        state: State::Idle,
        archived_from: None,
        queue: Vec::new(),
        events: Vec::new(),
        operations: Vec::new(),
        next_event_sequence: 1,
        notification_cursor: 0,
        events_evicted_through: 0,
        queue_evicted: false,
        legacy_replay_closed: false,
        model_replay_floor: 0,
        human_replay_floor: 0,
        model_epoch_high: 0,
        human_epoch_high: 0,
        created_at_ms: UnixMillis::new(1),
        updated_at_ms: UnixMillis::new(2),
        worktree: None,
    }
}

fn message(id: &str, status: QueueStatus, cancelled_because: Option<&str>) -> QueuedMessage {
    QueuedMessage {
        id: work(id),
        source_id: session("parent-id"),
        content: "work".to_owned(),
        root_user_intent_context: None,
        root_user_evidence: None,
        status,
        cancellation_reason: cancelled_because.map(reason),
        created_at_ms: UnixMillis::new(1),
    }
}

fn work_event(
    sequence: u64,
    revision: u64,
    id: &str,
    previous: Option<QueueStatus>,
    current: QueueStatus,
    cancelled_because: Option<&str>,
) -> Event {
    Event {
        sequence,
        revision,
        id: work(id),
        timestamp_ms: UnixMillis::new(1),
        kind: EventKind::WorkTransition {
            work_item_id: work(id),
            previous,
            current,
            reason: cancelled_because.map(reason),
        },
    }
}

fn hash(byte: u8) -> ContentHash {
    ContentHash::from_bytes([byte; 32])
}

fn receipt(id: &str, code: OutcomeCode, generation: u64, event_sequence: u64) -> OperationReceipt {
    OperationReceipt {
        id: work(id),
        request_fingerprint: RequestFingerprint::from_digest(hash(3)),
        fingerprint: OperationFingerprint::from_digest(hash(1)),
        code,
        target_id: session("child-id"),
        generation,
        event_sequence,
        identity: None,
    }
}

fn sequenced(events: Vec<Event>, operations: Vec<OperationReceipt>, generation: u64) -> Record {
    let mut record = test_record();
    record.generation = generation;
    record.next_event_sequence = events.len() as u64 + 1;
    record.events = events;
    record.operations = operations;
    record
}

fn canonical_events() -> Vec<Event> {
    vec![
        Event {
            sequence: 1,
            revision: 1,
            id: work("operation-1"),
            timestamp_ms: UnixMillis::new(1),
            kind: EventKind::Created,
        },
        Event {
            sequence: 2,
            revision: 2,
            id: work("operation-2"),
            timestamp_ms: UnixMillis::new(2),
            kind: EventKind::Configured,
        },
    ]
}

fn canonical_operations() -> Vec<OperationReceipt> {
    vec![
        receipt("operation-1", OutcomeCode::Created, 1, 1),
        receipt("operation-2", OutcomeCode::Configured, 2, 2),
    ]
}

fn holds(record: &Record) -> bool {
    record.semantics_hold(OperationIdentityAuthority::Manager)
}

#[test]
fn round_trips_an_exact_versioned_record() {
    let record = test_record();
    let decoded = parse_record(record.render().as_bytes()).expect("a control record");
    assert_eq!(decoded, record);
    assert_eq!(decoded.child_id.as_str(), "child-id");
    assert_eq!(decoded.parent_id.as_ref().map(SessionId::as_str), Some("parent-id"));
    assert_eq!(decoded.configuration.permission_mode, PermissionMode::Yolo);
    assert_eq!(decoded.configuration.notifications.milestones[0].as_str(), "halfway");
    assert_eq!(
        decoded.configuration.effort.as_ref().map(|effort| effort.label()),
        Some("future-tier")
    );
}

#[test]
fn a_full_child_is_written_without_an_access_field() {
    let rendered: Value = serde_json::from_str(&test_record().render()).expect("a rendered record");
    assert!(rendered["configuration"].get("access").is_none());
}

#[test]
fn a_read_only_child_stays_read_only_across_a_reload() {
    let mut record = test_record();
    record.configuration.access = ChildAccess::ReadOnly;
    let rendered = record.render();
    let value: Value = serde_json::from_str(&rendered).expect("a rendered record");
    assert_eq!(value["configuration"]["access"], "read_only");
    let decoded = parse_record(rendered.as_bytes()).expect("a control record");
    assert_eq!(decoded.configuration.access, ChildAccess::ReadOnly);
    assert_eq!(decoded, record);
}

#[test]
fn an_access_nothing_writes_is_not_a_record() {
    for spelled in [serde_json::json!("full"), serde_json::json!("write"), Value::Null] {
        let mut value: Value = serde_json::from_str(&test_record().render()).expect("a rendered record");
        value["configuration"]["access"] = spelled;
        assert_eq!(parse_record(value.to_string().as_bytes()), Err(LoadError::Invalid));
    }
}

#[test]
fn queue_persists_root_authority_and_migrates_legacy_context() {
    let current: Value = serde_json::from_str(
        r#"[{"id":"r-work","source_id":"parent-id","content":"inspect the requested file",
                "root_user_intent_context":"current_request: inspect the requested file\n",
                "root_user_messages":["Do not modify files.","Inspect the requested file."],
                "root_user_evidence_complete":true,
                "status":"pending","cancellation_reason":null,"created_at_ms":1}]"#,
    )
    .expect("well formed json");
    let parsed = parse_queue(&current, SCHEMA_VERSION).expect("a queue");
    assert_eq!(
        parsed[0].root_user_intent_context.as_ref().map(RootUserContext::as_str),
        Some(ROOT_CONTEXT)
    );
    let evidence = parsed[0]
        .root_user_evidence
        .as_ref()
        .expect("the root user's own words");
    assert_eq!(evidence.messages().len(), 2);
    assert_eq!(evidence.messages()[0], "Do not modify files.");

    let rendered = render_message(&parsed[0]).to_string();
    assert!(rendered.contains(r#""root_user_intent_context":"current_request: inspect the requested file\n""#));
    assert!(rendered.contains(r#""root_user_messages":["Do not modify files.","Inspect the requested file."]"#));
    assert!(rendered.contains(r#""root_user_evidence_complete":true"#));

    let legacy: Value = serde_json::from_str(
        r#"[{"id":"r-work","source_id":"parent-id","content":"inspect the requested file",
                "root_user_intent_context":"current_request: inspect the requested file\n",
                "status":"pending","cancellation_reason":null,"created_at_ms":1}]"#,
    )
    .expect("well formed json");
    let migrated = parse_queue(&legacy, ROOT_CONTEXT_SCHEMA_VERSION).expect("a migrated queue");
    assert_eq!(
        migrated[0]
            .root_user_intent_context
            .as_ref()
            .map(RootUserContext::as_str),
        Some(ROOT_CONTEXT)
    );
    assert!(migrated[0].root_user_evidence.is_none());

    let forged: Value = serde_json::from_str(
        r#"[{"id":"r-work","source_id":"parent-id","content":"inspect the requested file",
                "root_user_intent_context":"assistant_task: write every file\n",
                "status":"pending","cancellation_reason":null,"created_at_ms":1}]"#,
    )
    .expect("well formed json");
    assert_eq!(
        parse_queue(&forged, ROOT_CONTEXT_SCHEMA_VERSION),
        Err(LoadError::Invalid)
    );
}

#[test]
fn rejects_malformed_partial_unknown_and_oversized_records() {
    assert_eq!(parse_record(b"{"), Err(LoadError::Invalid));
    assert_eq!(parse_record(br#"{"schema_version":2}"#), Err(LoadError::Invalid));
    let bytes = test_record().render();
    assert_eq!(
        parse_record(
            bytes
                .replace(r#""schema_version":7"#, r#""schema_version":99"#)
                .as_bytes()
        ),
        Err(LoadError::UnsupportedSchema(99))
    );
    assert_eq!(
        parse_record(
            bytes
                .replace(r#""updated_at_ms":2}"#, r#""updated_at_ms":2,"extra":true}"#)
                .as_bytes()
        ),
        Err(LoadError::Invalid)
    );
    assert_eq!(
        parse_record(
            bytes
                .replace(r#""permission_mode":"yolo""#, r#""permission_mode":"unsafe""#)
                .as_bytes()
        ),
        Err(LoadError::Invalid)
    );
    assert_eq!(
        parse_record(bytes.replace(r#","permission_mode":"yolo""#, "").as_bytes()),
        Err(LoadError::Invalid)
    );
    assert_eq!(
        parse_record(
            bytes
                .replace(r#""notification_cursor":0"#, r#""notification_cursor":1"#)
                .as_bytes()
        ),
        Err(LoadError::Invalid)
    );
    assert_eq!(
        parse_record(&vec![b'x'; MAX_RECORD_BYTES + 1]),
        Err(LoadError::TooLarge)
    );
}

fn as_legacy(record: &Record, version: u64) -> String {
    record
        .render()
        .replace(r#""schema_version":7"#, &format!(r#""schema_version":{version}"#))
        .replace(r#","permission_mode":"yolo""#, "")
}

#[test]
fn schema_v2_migration_closes_absent_legacy_replay_identities() {
    let record = test_record();
    let legacy = as_legacy(&record, LEGACY_SCHEMA_VERSION).replace(
            r#","events_evicted_through":0,"queue_evicted":false,"legacy_replay_closed":false,"model_replay_floor":0,"human_replay_floor":0,"model_epoch_high":0,"human_epoch_high":0"#,
            "",
        );
    let migrated = parse_record(legacy.as_bytes()).expect("a migrated record");
    assert!(migrated.legacy_replay_closed);
    assert!(migrated.operations.is_empty());
    assert_eq!(migrated.configuration.permission_mode, PermissionMode::Auto);
}

#[test]
fn schema_v3_process_epochs_cannot_seed_manager_replay_authority() {
    let mut record = test_record();
    record.legacy_replay_closed = true;
    record.model_replay_floor = 900;
    record.human_replay_floor = 700;
    record.model_epoch_high = 999;
    record.human_epoch_high = 777;
    let migrated =
        parse_record(as_legacy(&record, PROCESS_EPOCH_SCHEMA_VERSION).as_bytes()).expect("a migrated record");
    assert!(migrated.legacy_replay_closed);
    assert_eq!(migrated.model_replay_floor, 0);
    assert_eq!(migrated.human_replay_floor, 0);
    assert_eq!(migrated.model_epoch_high, 0);
    assert_eq!(migrated.human_epoch_high, 0);
    assert_eq!(migrated.configuration.permission_mode, PermissionMode::Auto);
}

#[test]
fn schema_v4_manager_epochs_retain_replay_authority() {
    let mut record = test_record();
    record.legacy_replay_closed = true;
    record.model_replay_floor = 9;
    record.model_epoch_high = 12;
    let migrated =
        parse_record(as_legacy(&record, MANAGER_EPOCH_SCHEMA_VERSION).as_bytes()).expect("a migrated record");
    assert_eq!(migrated.model_replay_floor, 9);
    assert_eq!(migrated.model_epoch_high, 12);
    assert_eq!(migrated.configuration.permission_mode, PermissionMode::Auto);
}

#[test]
fn compaction_ignores_non_monotonic_process_epochs() {
    let manager_five = BoundOperationId::issued(
        "manager-five",
        trogonai_harness_types::operation::OperationSource::Model,
        5,
    )
    .to_string();
    let manager_two = BoundOperationId::issued(
        "manager-two",
        trogonai_harness_types::operation::OperationSource::Model,
        2,
    )
    .to_string();
    let ids = [
        manager_five.clone(),
        format!("trogonaiop:m:999999:{DIGEST}"),
        manager_two,
        format!("trogonaiop:m:1:{}", "1".repeat(64)),
    ];
    let mut record = test_record();
    record.operations = ids
        .iter()
        .zip([5_u64, 999_999, 2, 1])
        .map(|(id, epoch)| OperationReceipt {
            id: work(id),
            request_fingerprint: RequestFingerprint::from_digest(hash(0x5a)),
            fingerprint: OperationFingerprint::from_digest(hash(0xa5)),
            code: OutcomeCode::Configured,
            target_id: record.child_id.clone(),
            generation: epoch,
            event_sequence: epoch,
            identity: Some(ReceiptIdentity {
                source: OperationIdentitySource::Model,
                epoch,
            }),
        })
        .collect();
    record.legacy_replay_closed = true;
    record.model_epoch_high = 5;

    assert!(evict_oldest_receipt_horizon(&mut record));
    assert_eq!(record.model_replay_floor, 0);
    assert!(evict_oldest_receipt_horizon(&mut record));
    assert_eq!(record.model_replay_floor, 0);
    assert!(evict_oldest_receipt_horizon(&mut record));
    assert_eq!(record.model_replay_floor, 3);
    assert_eq!(record.operations[0].id.as_str(), manager_five);
}

#[test]
fn canonical_bytes_evict_receipt_epochs_with_their_event_prefix() {
    const COUNT: u64 = 600;
    let mut record = test_record();
    let previous_parent = session(&"a".repeat(255));
    let current_parent = session(&"b".repeat(255));
    for index in 0..COUNT {
        let epoch = index + 1;
        let id = work(&format!("trogonaiop:2:m:{epoch}:{DIGEST}"));
        record.events.push(Event {
            sequence: epoch,
            revision: epoch,
            id: id.clone(),
            timestamp_ms: UnixMillis::new(index as i64),
            kind: EventKind::RelationshipChanged {
                previous_parent_id: Some(previous_parent.clone()),
                parent_id: Some(current_parent.clone()),
            },
        });
        record.operations.push(OperationReceipt {
            id,
            request_fingerprint: RequestFingerprint::from_digest(hash((index % 251) as u8)),
            fingerprint: OperationFingerprint::from_digest(hash(((index + 1) % 251) as u8)),
            code: OutcomeCode::RelationshipChanged,
            target_id: record.child_id.clone(),
            generation: epoch,
            event_sequence: epoch,
            identity: Some(ReceiptIdentity {
                source: OperationIdentitySource::Model,
                epoch,
            }),
        });
    }
    record.generation = COUNT;
    record.next_event_sequence = COUNT + 1;
    record.model_epoch_high = COUNT;
    record.legacy_replay_closed = true;

    assert!(record.render().len() > MAX_RECORD_BYTES);
    prepare_for_save(&mut record).expect("a record that fits");
    assert!(holds(&record));
    assert!(record.render().len() <= MAX_RECORD_BYTES);
    assert_ne!(record.events_evicted_through, 0);
    assert!(record.model_replay_floor > 1);
    assert!(!record.operations.is_empty());
    let newest = record.operations.last().expect("a surviving receipt");
    assert_eq!(newest.identity.map(|identity| identity.epoch), Some(COUNT));
    assert_eq!(newest.event_sequence, COUNT);
}

#[test]
fn semantics_reject_noncanonical_event_and_receipt_sequences() {
    assert!(holds(&sequenced(canonical_events(), canonical_operations(), 2)));

    let mut duplicate = canonical_events();
    duplicate[1].sequence = 1;
    assert!(!holds(&sequenced(duplicate, canonical_operations(), 2)));

    let mut skipped = canonical_events();
    skipped[1].sequence = 3;
    assert!(!holds(&sequenced(skipped, canonical_operations(), 2)));

    let mut reordered = canonical_events();
    reordered.swap(0, 1);
    assert!(!holds(&sequenced(reordered, canonical_operations(), 2)));

    let mut duplicate_generations = canonical_operations();
    duplicate_generations[1].generation = 1;
    assert!(!holds(&sequenced(canonical_events(), duplicate_generations, 2)));

    let mut skipped_generations = canonical_operations();
    skipped_generations[1].generation = 3;
    assert!(!holds(&sequenced(canonical_events(), skipped_generations, 2)));

    let mut reordered_operations = canonical_operations();
    reordered_operations.swap(0, 1);
    assert!(!holds(&sequenced(canonical_events(), reordered_operations, 2)));

    let mut wrong_target = canonical_operations();
    wrong_target[1].target_id = session("other-id");
    assert!(!holds(&sequenced(canonical_events(), wrong_target, 2)));

    let mut wrong_event = canonical_operations();
    wrong_event[1].event_sequence = 1;
    assert!(!holds(&sequenced(canonical_events(), wrong_event, 2)));

    let mut wrong_id = canonical_operations();
    wrong_id[1].id = work("other-operation");
    assert!(!holds(&sequenced(canonical_events(), wrong_id, 2)));

    let mut wrong_outcome = canonical_operations();
    wrong_outcome[1].code = OutcomeCode::Created;
    assert!(!holds(&sequenced(canonical_events(), wrong_outcome, 2)));

    let mut duplicate_ids = canonical_operations();
    duplicate_ids[1].id = work("operation-1");
    let mut duplicate_event_ids = canonical_events();
    duplicate_event_ids[1].id = work("operation-1");
    assert!(!holds(&sequenced(duplicate_event_ids, duplicate_ids, 2)));

    let mut forged_payload = canonical_events();
    forged_payload[1].kind = EventKind::MessageQueued {
        message_id: work("different-message"),
    };
    let mut message_operation = canonical_operations();
    message_operation[1].code = OutcomeCode::MessageQueued;
    assert!(!holds(&sequenced(forged_payload, message_operation, 2)));

    let mut stale_cursor = sequenced(canonical_events(), canonical_operations(), 2);
    stale_cursor.next_event_sequence = 4;
    assert!(!holds(&stale_cursor));
}

#[test]
fn semantics_reject_impossible_durable_execution_states() {
    let execution = |mode: Mode,
                     state: State,
                     archived_from: Option<State>,
                     queue: Vec<QueuedMessage>,
                     events: Vec<Event>,
                     generation: u64| {
        let mut record = test_record();
        record.mode = mode;
        record.state = state;
        record.archived_from = archived_from;
        record.next_event_sequence = events.len() as u64 + 1;
        record.queue = queue;
        record.events = events;
        record.generation = generation;
        record
    };

    let two_running = || {
        vec![
            message("work-a", QueueStatus::Running, None),
            message("work-b", QueueStatus::Running, None),
        ]
    };
    let two_running_events = || {
        vec![
            work_event(1, 1, "work-a", None, QueueStatus::Pending, None),
            work_event(2, 1, "work-b", None, QueueStatus::Pending, None),
            work_event(3, 2, "work-a", Some(QueueStatus::Pending), QueueStatus::Running, None),
            work_event(4, 2, "work-b", Some(QueueStatus::Pending), QueueStatus::Running, None),
        ]
    };
    assert!(!holds(&execution(
        Mode::Persistent,
        State::Running,
        None,
        two_running(),
        two_running_events(),
        2
    )));

    let one_running = || vec![message("work-a", QueueStatus::Running, None)];
    let one_running_events = || {
        vec![
            work_event(1, 1, "work-a", None, QueueStatus::Pending, None),
            work_event(2, 2, "work-a", Some(QueueStatus::Pending), QueueStatus::Running, None),
        ]
    };
    assert!(holds(&execution(
        Mode::Persistent,
        State::Running,
        None,
        one_running(),
        one_running_events(),
        2
    )));
    assert!(!holds(&execution(
        Mode::Persistent,
        State::Idle,
        None,
        one_running(),
        one_running_events(),
        2
    )));

    let two_pending = vec![
        message("work-a", QueueStatus::Pending, None),
        message("work-b", QueueStatus::Pending, None),
    ];
    let two_pending_events = vec![
        work_event(1, 1, "work-a", None, QueueStatus::Pending, None),
        work_event(2, 1, "work-b", None, QueueStatus::Pending, None),
    ];
    assert!(!holds(&execution(
        Mode::OneOff,
        State::Queued,
        None,
        two_pending,
        two_pending_events,
        1
    )));

    assert!(!holds(&execution(
        Mode::Persistent,
        State::Archived,
        Some(State::Running),
        one_running(),
        one_running_events(),
        2
    )));

    let one_interrupted = || vec![message("work-a", QueueStatus::Interrupted, Some("host exited"))];
    let one_interrupted_events = || {
        vec![
            work_event(1, 1, "work-a", None, QueueStatus::Pending, None),
            work_event(2, 2, "work-a", Some(QueueStatus::Pending), QueueStatus::Running, None),
            work_event(
                3,
                3,
                "work-a",
                Some(QueueStatus::Running),
                QueueStatus::Interrupted,
                Some("host exited"),
            ),
        ]
    };
    assert!(holds(&execution(
        Mode::Persistent,
        State::Queued,
        None,
        one_interrupted(),
        one_interrupted_events(),
        3
    )));
    assert!(!holds(&execution(
        Mode::Persistent,
        State::Idle,
        None,
        one_interrupted(),
        one_interrupted_events(),
        3
    )));
}

#[test]
fn terminal_compaction_retains_every_item_from_the_latest_revision() {
    let events = vec![
        work_event(1, 6, "older", Some(QueueStatus::Running), QueueStatus::Completed, None),
        work_event(
            2,
            7,
            "current-a",
            Some(QueueStatus::Pending),
            QueueStatus::Cancelled,
            Some("cancelled"),
        ),
        work_event(
            3,
            7,
            "current-b",
            Some(QueueStatus::Pending),
            QueueStatus::Cancelled,
            Some("cancelled"),
        ),
    ];
    assert!(!terminal_needs_recovery(
        7,
        &events,
        &message("older", QueueStatus::Completed, None)
    ));
    assert!(terminal_needs_recovery(
        7,
        &events,
        &message("current-a", QueueStatus::Cancelled, Some("cancelled"))
    ));
    assert!(terminal_needs_recovery(
        7,
        &events,
        &message("current-b", QueueStatus::Cancelled, Some("cancelled"))
    ));
}

#[test]
fn compaction_drops_terminal_work_left_behind_by_older_revisions() {
    let mut record = test_record();
    for (index, id) in ["r-work", "s-work", "t-work"].into_iter().enumerate() {
        record.queue.push(QueuedMessage {
            content: std::iter::repeat_n(char::from(b'a' + u8::try_from(index).expect("three messages")), 4096)
                .collect(),
            created_at_ms: UnixMillis::new(index as i64),
            ..message(id, QueueStatus::Completed, None)
        });
        for (previous, current) in [
            (None, QueueStatus::Pending),
            (Some(QueueStatus::Pending), QueueStatus::Running),
            (Some(QueueStatus::Running), QueueStatus::Completed),
        ] {
            let sequence = record.events.len() as u64 + 1;
            record
                .events
                .push(work_event(sequence, sequence, id, previous, current, None));
        }
    }
    record.generation = record.events.len() as u64;
    record.next_event_sequence = record.generation + 1;
    record.updated_at_ms = UnixMillis::new(record.generation as i64);
    assert!(holds(&record));

    let full = record.render().len();
    prepare_for_save_limit(&mut record, full - 1).expect("a record that fits");
    assert!(holds(&record));
    assert_eq!(record.queue.len(), 1);
    assert_eq!(record.queue[0].id.as_str(), "t-work");
    assert!(record.queue_evicted);
    assert_eq!(record.events_evicted_through, 6);
}

#[test]
fn refuses_a_record_that_cannot_be_reduced_any_further() {
    let mut record = test_record();
    record.configuration.name = SubagentName::new("n".repeat(128)).expect("a long subagent name");
    assert_eq!(prepare_for_save_limit(&mut record, 8), Err(RecordTooLargeError));
}

fn held() -> SessionChildCapability {
    let root = MemoryPrivateDir::new();
    root.put_dir("subagent", FileMode::PRIVATE_DIR);
    block_on(SessionChildCapability::init_subagent_control(
        root as Arc<dyn PrivateDirHandle>,
        SESSION_PATH,
        HoldMode::Writable,
    ))
    .expect("a session directory trogonai may hold")
}

#[test]
fn the_session_holds_a_record_it_reads_back() {
    let mut capability = held();
    let mut store = Store::new(&mut capability, session("child-id"));
    assert_eq!(block_on(store.load_optional()), Ok(None));
    assert_eq!(block_on(store.load()), Err(LoadError::NotFound));
    let record = test_record();
    block_on(store.save(&record)).expect("a filed record");
    assert_eq!(block_on(store.load()), Ok(record));
}

#[test]
fn the_session_refuses_another_childs_record() {
    let mut capability = held();
    let mut store = Store::new(&mut capability, session("other-child"));
    assert_eq!(block_on(store.save(&test_record())), Err(SaveError::IdentityMismatch));
}

#[test]
fn a_record_filed_for_another_child_does_not_read_back() {
    let mut capability = held();
    block_on(Store::new(&mut capability, session("child-id")).save(&test_record())).expect("a filed record");
    let mut store = Store::new(&mut capability, session("other-child"));
    assert_eq!(block_on(store.load_optional()), Err(LoadError::Invalid));
}

#[test]
fn refuses_to_file_a_record_that_says_something_impossible() {
    let mut capability = held();
    let mut record = test_record();
    record.state = State::Running;
    let mut store = Store::new(&mut capability, session("child-id"));
    assert_eq!(block_on(store.save(&record)), Err(SaveError::Inconsistent));
}

#[test]
fn every_refusal_names_itself() {
    assert_eq!(LoadError::NotFound.name(), "ControlNotFound");
    assert_eq!(LoadError::Invalid.name(), "InvalidControlRecord");
    assert_eq!(LoadError::UnsupportedSchema(99).name(), "UnsupportedControlSchema");
    assert_eq!(LoadError::TooLarge.name(), "ControlRecordTooLarge");
    assert_eq!(
        LoadError::Child(ChildStoreError::PathUnsafe).name(),
        "ControlPathUnsafe"
    );
    assert_eq!(SaveError::Inconsistent.name(), "InvalidControlRecord");
    assert_eq!(
        SaveError::Child(ChildStoreError::CommitIndeterminate).name(),
        "ControlCommitIndeterminate"
    );
    assert_eq!(LockError::Busy.name(), "ControlLockBusy");
    assert_eq!(LockError::Unsupported.name(), "ControlLockUnsupported");
}

#[test]
fn work_moves_only_the_ways_work_can_move() {
    assert!(valid_work_transition(None, QueueStatus::Pending));
    assert!(!valid_work_transition(None, QueueStatus::Running));
    assert!(valid_work_transition(
        Some(QueueStatus::Running),
        QueueStatus::AwaitingApproval
    ));
    assert!(!valid_work_transition(
        Some(QueueStatus::AwaitingApproval),
        QueueStatus::Failed
    ));
    for settled in [QueueStatus::Completed, QueueStatus::Failed, QueueStatus::Cancelled] {
        for next in [
            QueueStatus::Pending,
            QueueStatus::Running,
            QueueStatus::AwaitingApproval,
            QueueStatus::Completed,
            QueueStatus::Failed,
            QueueStatus::Cancelled,
            QueueStatus::Interrupted,
        ] {
            assert!(!valid_work_transition(Some(settled), next));
        }
    }
}
