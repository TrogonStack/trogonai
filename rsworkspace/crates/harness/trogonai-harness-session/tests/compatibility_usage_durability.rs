//! Compatibility totals survive the public native conversation storage boundary.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::private_state::DurableError;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Clock, HostFailureError, LeafName, PrivateStore, Tracer};
use trogonai_harness_session::conversation_event::{decode_conversation_envelope, encode_conversation_frame};
use trogonai_harness_session::conversation_frame::decode_conversation_frame;
use trogonai_harness_session::conversation_storage::{ConversationStorageError, load_conversation_state_if_present};
use trogonai_harness_session::conversation_writer::ConversationWriterError;
use trogonai_harness_session::durable_state::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::event_log::{
    Envelope, Event, EventIdentifier, HistoryTurnCommitted, ReplacementReason, SessionStarted, encode_frame,
    reduce_jsonl,
};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::loaded_writable::{
    LoadedWritableError, LoadedWritableSession, SessionUpdate, create_conversation_session,
    open_conversation_writable_session,
};
use trogonai_harness_session::log::{FailedTailDisposition, MarkerError, Options, WritableSessionDir};
use trogonai_harness_session::log_markers::EVENTS_FILE;
use trogonai_harness_session::log_markers::MANIFEST_FILE;
use trogonai_harness_session::native_writable::NativeWritableSession;
use trogonai_harness_session::reply_usage::ReplyUsage;
use trogonai_harness_session::session_metadata::{
    CONVERSATION_MIGRATION_TEMP_FILE, PERMISSION_STATE_FILE, RECOVERY_CHECKPOINT_FILE,
};
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::writable::commit::CommitError;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::{ModelId, ProviderUsage, SessionId, UnixMillis};

fn initial(name: &SessionId) -> DurableSessionState {
    DurableSessionState::new(
        name.clone(),
        WorkspaceRoot::new("/workspace").unwrap(),
        UnixMillis::new(0),
        DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap()),
    )
}

fn locked(store: &PrivateStore, name: &SessionId) -> WritableSessionDir {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let lock = block_on(store.lock(
        &LeafName::new("writer.lock").unwrap(),
        std::time::Duration::ZERO,
        &clock,
        &timer,
        &CancelToken::new(),
    ))
    .unwrap();
    WritableSessionDir::new(store.clone(), name.clone(), Some(lock))
}

fn reopen(store: &PrivateStore, name: &SessionId) -> LoadedWritableSession {
    block_on(open_conversation_writable_session(
        locked(store, name),
        10,
        &FixedEntropy::zeroed(),
        &Tracer::disabled(),
    ))
    .unwrap()
}

fn start(store: &PrivateStore, name: &SessionId) -> LoadedWritableSession {
    block_on(create_conversation_session(
        locked(store, name),
        initial(name),
        &FixedEntropy::zeroed(),
    ))
    .unwrap()
}

fn legacy_start65(dir: &MemoryPrivateDir, store: &PrivateStore, name: &SessionId) -> LoadedWritableSession {
    let state = initial(name);
    let metadata = trogonai_harness_session::conversation_storage::metadata_from_state(&state, None);
    assert_eq!(metadata.schema_version, 4);
    dir.put_file(
        MANIFEST_FILE,
        trogonai_harness_session::session_metadata::encode_session_metadata(&metadata)
            .unwrap()
            .into_bytes(),
        trogonai_harness_host::Mode::PRIVATE_FILE,
    );
    dir.put_file(EVENTS_FILE, Vec::new(), trogonai_harness_host::Mode::PRIVATE_FILE);
    dir.put_file(
        PERMISSION_STATE_FILE,
        trogonai_harness_session::durable_state_codec::encode_permission_state(&state.permission_state)
            .unwrap()
            .into_bytes(),
        trogonai_harness_host::Mode::PRIVATE_FILE,
    );
    assert!(dir.read("component-publication-instance.json").is_none());
    let session = reopen(store, name);
    assert_eq!(session.state(), &state);
    assert_eq!(dir.read(EVENTS_FILE).unwrap(), Vec::<u8>::new());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&dir.read(MANIFEST_FILE).unwrap()).unwrap()["schema_version"],
        4,
    );
    session
}

fn turn(input: u64, output: u64) -> HistoryTurnCommitted {
    HistoryTurnCommitted {
        turn: HistoryTurn::from(AssistantHistoryTurn::new(UserTurn::new("question"), "answer")),
        conversation_language: Default::default(),
        total_input_tokens: input,
        total_output_tokens: output,
        work_id: None,
    }
}

fn commit(session: &mut LoadedWritableSession, input: u64, output: u64) {
    block_on(session.append_event(
        SessionUpdate::HistoryTurnCommitted(turn(input, output)),
        1,
        &Tracer::disabled(),
    ))
    .unwrap();
}

fn receipt(value: u8, usage: ProviderUsage) -> ReplyUsage {
    ReplyUsage {
        id: EventIdentifier::from_bytes([value; 16]),
        usage,
    }
}

fn record(session: &mut LoadedWritableSession, reply: ReplyUsage) {
    block_on(session.append_event(SessionUpdate::ReplyUsageRecorded(reply), 2, &Tracer::disabled())).unwrap();
}

fn totals(state: &DurableSessionState) -> (u64, u64) {
    (state.total_input_tokens, state.total_output_tokens)
}

fn load(store: &PrivateStore, name: &SessionId) -> DurableSessionState {
    block_on(load_conversation_state_if_present(store, name))
        .unwrap()
        .unwrap()
}

#[test]
fn cumulative_commits_reopen_and_rewrite_without_provider_receipts() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("compat-cumulative").unwrap();
    let mut session = start(&store, &name);
    commit(&mut session, 17, 5);
    assert_eq!(totals(session.state()), (17, 5));
    drop(session);
    assert_eq!(totals(&load(&store, &name)), (17, 5));
    let mut session = reopen(&store, &name);
    commit(&mut session, 31, 9);
    assert_eq!(totals(session.state()), (31, 9));
    drop(session);
    for _ in 0..2 {
        let mut session = reopen(&store, &name);
        assert_eq!(session.state().history.turns().len(), 2);
        assert_eq!(totals(session.state()), (31, 9));
        assert!(session.state().reply_usage.is_empty());
        assert_eq!(session.state().reply_usage.total(), ProviderUsage::default());
        let candidate = session.state().clone();
        block_on(session.commit_durable_state_replacement(candidate, 11)).unwrap();
        drop(session);
        let restored = load(&store, &name);
        assert_eq!(totals(&restored), (31, 9));
        assert_eq!(restored.history.turns().len(), 2);
        assert!(restored.reply_usage.is_empty());
    }
}

fn legacy_frame(seq: u64, event: Event) -> String {
    encode_frame(&Envelope {
        log_generation: EventIdentifier::from_bytes([1; 16]),
        seq: std::num::NonZeroU64::new(seq).unwrap(),
        event_id: EventIdentifier::from_bytes([seq as u8 + 2; 16]),
        timestamp: UnixMillis::new(seq as i64),
        event,
    })
    .unwrap()
}

#[test]
fn mixed_aggregate_receipts_duplicates_and_later_commits_match_the_legacy_reducer() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("compat-mixed").unwrap();
    let first = receipt(
        44,
        ProviderUsage {
            input_tokens: Some(9),
            output_tokens: Some(2),
            cache_read_tokens: Some(0),
            ..Default::default()
        },
    );
    let later = receipt(
        45,
        ProviderUsage {
            input_tokens: Some(3),
            output_tokens: Some(0),
            ..Default::default()
        },
    );
    let state = initial(&name);
    let mut legacy = legacy_frame(
        1,
        Event::SessionStarted(SessionStarted {
            id: name.clone(),
            created_at: state.created_at,
            origin_workspace_root: state.origin_workspace_root.clone(),
            workspace_root: state.workspace_root.clone(),
            conversation_language: state.conversation_language.clone(),
            preferences: state.preferences.clone(),
            subagent_child: false,
        }),
    );
    for (index, event) in [
        Event::HistoryTurnCommitted(turn(17, 5)),
        Event::HistoryTurnCommitted(turn(31, 9)),
        Event::ReplyUsageRecorded(first.clone()),
        Event::ReplyUsageRecorded(first.clone()),
        Event::HistoryTurnCommitted(turn(999, 999)),
    ]
    .into_iter()
    .enumerate()
    {
        legacy.push_str(&legacy_frame(index as u64 + 2, event));
    }
    let expected = reduce_jsonl(&legacy, None).unwrap().state;
    assert_eq!(totals(&expected), (40, 11));
    let mut session = start(&store, &name);
    commit(&mut session, 17, 5);
    commit(&mut session, 31, 9);
    record(&mut session, first.clone());
    let before_duplicate = dir.read(EVENTS_FILE).unwrap();
    record(&mut session, first.clone());
    assert_eq!(dir.read(EVENTS_FILE).unwrap(), before_duplicate);
    commit(&mut session, 999, 999);
    drop(session);
    for _ in 0..2 {
        let mut session = reopen(&store, &name);
        assert_eq!(totals(session.state()), totals(&expected));
        assert_eq!(session.state().reply_usage, expected.reply_usage);
        let candidate = session.state().clone();
        block_on(session.commit_durable_state_replacement(candidate, 11)).unwrap();
        record(&mut session, first.clone());
        assert_eq!(totals(session.state()), (40, 11));
        drop(session);
        assert_eq!(totals(&load(&store, &name)), (40, 11));
    }
    let mut session = reopen(&store, &name);
    record(&mut session, later.clone());
    record(&mut session, later);
    assert_eq!(totals(session.state()), (43, 11));
    drop(session);
    let restored = load(&store, &name);
    assert_eq!(totals(&restored), (43, 11));
    assert_eq!(restored.reply_usage.receipts().len(), 2);
    assert_eq!(restored.reply_usage.total().input_tokens, Some(12));
    assert_eq!(restored.history.turns().len(), 3);
}

#[test]
fn compatibility_totals_never_invent_provider_counts_or_erase_unknown_versus_zero() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("compat-unknown-zero").unwrap();
    let mut session = start(&store, &name);
    commit(&mut session, 17, 5);
    let unknown = receipt(50, ProviderUsage::default());
    record(&mut session, unknown.clone());
    assert_eq!(session.state().reply_usage.total(), ProviderUsage::default());
    let zero = receipt(
        51,
        ProviderUsage {
            input_tokens: Some(0),
            cache_read_tokens: Some(0),
            reasoning_tokens: Some(0),
            ..Default::default()
        },
    );
    record(&mut session, zero.clone());
    drop(session);
    let mut session = reopen(&store, &name);
    let candidate = session.state().clone();
    block_on(session.commit_durable_state_replacement(candidate, 11)).unwrap();
    drop(session);
    let restored = load(&store, &name);
    assert_eq!(totals(&restored), (17, 5));
    assert_eq!(restored.reply_usage.receipts(), &[unknown, zero.clone()]);
    assert_eq!(restored.reply_usage.total(), zero.usage);
    assert_eq!(restored.reply_usage.total().output_tokens, None);
    assert_eq!(restored.reply_usage.total().cache_write_tokens, None);
    let mut session = reopen(&store, &name);
    let before = dir.read(EVENTS_FILE).unwrap();
    let changed_unknown = receipt(
        50,
        ProviderUsage {
            input_tokens: Some(0),
            ..Default::default()
        },
    );
    assert!(
        block_on(session.append_event(
            SessionUpdate::ReplyUsageRecorded(changed_unknown),
            12,
            &Tracer::disabled()
        ))
        .is_err()
    );
    assert_eq!(totals(session.state()), (17, 5));
    assert_eq!(dir.read(EVENTS_FILE).unwrap(), before);
}

#[test]
fn failed_totals_commit_is_unacknowledged_and_reopens_at_the_previous_counters() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("compat-failed-turn").unwrap();
    let mut session = start(&store, &name);
    commit(&mut session, 17, 5);
    drop(session);
    let mut session = reopen(&store, &name);
    let before = dir.read(EVENTS_FILE).unwrap();
    dir.faults().fail_file_sync();
    assert!(
        block_on(session.append_event(
            SessionUpdate::HistoryTurnCommitted(turn(31, 9)),
            12,
            &Tracer::disabled()
        ))
        .is_err()
    );
    assert_eq!(totals(session.state()), (17, 5));
    assert_eq!(session.state().history.turns().len(), 1);
    assert!(
        block_on(session.append_event(
            SessionUpdate::HistoryTurnCommitted(turn(31, 9)),
            13,
            &Tracer::disabled()
        ))
        .is_err()
    );
    dir.faults().heal();
    drop(session);
    assert_eq!(dir.read(EVENTS_FILE).unwrap(), before);
    let mut session = reopen(&store, &name);
    assert_eq!(totals(session.state()), (17, 5));
    assert_eq!(session.state().history.turns().len(), 1);
    commit(&mut session, 31, 9);
    drop(session);
    let restored = load(&store, &name);
    assert_eq!(totals(&restored), (31, 9));
    assert_eq!(restored.history.turns().len(), 2);
}

#[test]
fn failed_archive_publish_keeps_the_previous_totals_and_receipts() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("compat-failed-archive").unwrap();
    let first = receipt(
        60,
        ProviderUsage {
            input_tokens: Some(9),
            ..Default::default()
        },
    );
    let mut session = start(&store, &name);
    commit(&mut session, 17, 5);
    record(&mut session, first.clone());
    drop(session);
    let mut session = reopen(&store, &name);
    let before = dir.read(EVENTS_FILE).unwrap();
    let mut candidate = session.state().clone();
    candidate.total_input_tokens = 31;
    candidate.total_output_tokens = 10;
    dir.faults().fail_rename();
    assert!(block_on(session.commit_durable_state_replacement(candidate.clone(), 12)).is_err());
    assert_eq!(totals(session.state()), (26, 5));
    assert_eq!(dir.read(EVENTS_FILE).unwrap(), before);
    dir.faults().heal();
    drop(session);
    assert_eq!(totals(&load(&store, &name)), (26, 5));
    let mut session = reopen(&store, &name);
    assert_eq!(session.state().reply_usage.receipts(), &[first]);
    block_on(session.commit_durable_state_replacement(candidate, 13)).unwrap();
    drop(session);
    assert_eq!(totals(&load(&store, &name)), (31, 10));
}

#[test]
fn archive_replacement_cannot_remove_or_change_published_receipts_with_a_baseline() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("compat-retention").unwrap();
    let first = receipt(
        61,
        ProviderUsage {
            input_tokens: Some(9),
            ..Default::default()
        },
    );
    let mut session = start(&store, &name);
    commit(&mut session, 17, 5);
    record(&mut session, first.clone());
    drop(session);
    let mut session = reopen(&store, &name);
    let before = dir.read(EVENTS_FILE).unwrap();
    let mut missing = session.state().clone();
    missing.reply_usage = Default::default();
    assert!(block_on(session.commit_durable_state_replacement(missing, 12)).is_err());
    let mut conflicting = session.state().clone();
    conflicting.reply_usage = Default::default();
    conflicting
        .reply_usage
        .record(ReplyUsage {
            usage: ProviderUsage {
                input_tokens: Some(8),
                ..first.usage
            },
            ..first.clone()
        })
        .unwrap();
    assert!(block_on(session.commit_durable_state_replacement(conflicting, 13)).is_err());
    assert_eq!(totals(session.state()), (26, 5));
    assert_eq!(session.state().reply_usage.receipts(), &[first]);
    assert_eq!(dir.read(EVENTS_FILE).unwrap(), before);
}

#[test]
fn mixed_saturation_survives_rewrite_without_reconstructing_a_baseline() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("compat-saturated").unwrap();
    let first = receipt(
        62,
        ProviderUsage {
            input_tokens: Some(2),
            output_tokens: Some(1),
            ..Default::default()
        },
    );
    let mut session = start(&store, &name);
    commit(&mut session, u64::MAX - 1, 5);
    record(&mut session, first.clone());
    drop(session);
    let mut session = reopen(&store, &name);
    assert_eq!(totals(session.state()), (u64::MAX, 6));
    let candidate = session.state().clone();
    block_on(session.commit_durable_state_replacement(candidate, 12)).unwrap();
    record(&mut session, first);
    record(
        &mut session,
        receipt(
            63,
            ProviderUsage {
                input_tokens: Some(1),
                output_tokens: Some(1),
                ..Default::default()
            },
        ),
    );
    drop(session);
    let restored = load(&store, &name);
    assert_eq!(totals(&restored), (u64::MAX, 7));
    assert_eq!(restored.reply_usage.total().input_tokens, Some(3));
    assert_eq!(restored.reply_usage.receipts().len(), 2);
}

#[test]
fn receipt_only_old_frames_keep_their_existing_nullable_accounting() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("compat-old-receipts").unwrap();
    let first = receipt(
        64,
        ProviderUsage {
            input_tokens: Some(9),
            output_tokens: Some(0),
            ..Default::default()
        },
    );
    let mut session = legacy_start65(&dir, &store, &name);
    record(&mut session, first.clone());
    drop(session);
    let text = String::from_utf8(dir.read(EVENTS_FILE).unwrap()).unwrap();
    for line in text.lines() {
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(value["schema_version"], 2);
        assert!(value.get("compatibility_usage_totals").is_none());
    }
    let restored = load(&store, &name);
    assert_eq!(totals(&restored), (9, 0));
    assert_eq!(restored.reply_usage.total(), first.usage);
}

#[test]
fn accounting_frames_roundtrip_strict_totals_and_old_schemas_remain_readable() {
    let original = serde_json::json!({
        "schema_version":3,"seq":1,"timestamp_ms":1,
        "compatibility_usage_totals":{"input_tokens":17,"output_tokens":5},
        "event":{"component_publication":{}}
    });
    let line = format!("{original}\n");
    let envelope = decode_conversation_envelope(&line).unwrap();
    let encoded = encode_conversation_frame(&envelope).unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&encoded).unwrap(), original);
    assert!(decode_conversation_frame(&encoded).is_ok());
    for invalid in [
        serde_json::json!(null),
        serde_json::json!({"input_tokens":17}),
        serde_json::json!({"input_tokens":17,"output_tokens":-1}),
        serde_json::json!({"input_tokens":17,"output_tokens":5,"provider":"invented"}),
    ] {
        let mut value = original.clone();
        value["compatibility_usage_totals"] = invalid;
        let line = format!("{value}\n");
        assert!(decode_conversation_envelope(&line).is_err());
        assert!(decode_conversation_frame(&line).is_err());
    }
    for version in [1, 2] {
        let mut value = original.clone();
        value["schema_version"] = version.into();
        let line = format!("{value}\n");
        assert!(decode_conversation_envelope(&line).is_err());
        assert!(decode_conversation_frame(&line).is_err());
    }
    for fixture in [
        include_str!("fixtures/conversation_v4/events.jsonl"),
        include_str!("fixtures/conversation_v4_images/events.jsonl"),
    ] {
        for line in fixture.split_inclusive('\n') {
            assert!(decode_conversation_envelope(line).is_ok());
            assert!(decode_conversation_frame(line).is_ok());
        }
    }
}

#[test]
fn a_torn_totals_terminal_frame_cannot_publish_history_without_its_counters() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("compat-torn-terminal").unwrap();
    let mut session = start(&store, &name);
    commit(&mut session, 17, 5);
    commit(&mut session, 31, 9);
    drop(session);
    let complete = dir.read(EVENTS_FILE).unwrap();
    let final_start = complete[..complete.len() - 1]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .unwrap()
        + 1;
    let terminal: serde_json::Value = serde_json::from_slice(&complete[final_start..]).unwrap();
    assert!(terminal["event"].get("turn_completed").is_some());
    assert_eq!(terminal["compatibility_usage_totals"]["input_tokens"], 31);
    assert_eq!(terminal["compatibility_usage_totals"]["output_tokens"], 9);
    for cut in [final_start + 1, complete.len() - 1] {
        dir.put_file(
            EVENTS_FILE,
            complete[..cut].to_vec(),
            trogonai_harness_host::Mode::PRIVATE_FILE,
        );
        let restored = reopen(&store, &name);
        assert_eq!(totals(restored.state()), (17, 5));
        assert_eq!(restored.state().history.turns().len(), 1);
        assert!(restored.state().reply_usage.is_empty());
        drop(restored);
        assert_eq!(totals(&load(&store, &name)), (17, 5));
    }
}

#[test]
fn compatibility_reader_requirement_precedes_frames_and_failed_upgrade_publishes_nothing() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("compat-reader-requirement").unwrap();
    let mut session = legacy_start65(&dir, &store, &name);
    let before = dir.read(EVENTS_FILE).unwrap();
    dir.faults().fail_rename();
    assert!(
        block_on(session.append_event(SessionUpdate::HistoryTurnCommitted(turn(17, 5)), 1, &Tracer::disabled()))
            .is_err()
    );
    assert_eq!(totals(session.state()), (0, 0));
    assert!(session.state().history.turns().is_empty());
    assert!(session.state().reply_usage.is_empty());
    assert_eq!(dir.read(EVENTS_FILE).unwrap(), before);
    let metadata: serde_json::Value = serde_json::from_slice(&dir.read(MANIFEST_FILE).unwrap()).unwrap();
    assert_eq!(metadata["schema_version"], 4);
    dir.faults().heal();
    commit(&mut session, 17, 5);
    let metadata: serde_json::Value = serde_json::from_slice(&dir.read(MANIFEST_FILE).unwrap()).unwrap();
    assert_eq!(metadata["schema_version"], 6);
    drop(session);
    let mut session = reopen(&store, &name);
    let candidate = session.state().clone();
    block_on(session.commit_durable_state_replacement(candidate, 12)).unwrap();
    drop(session);
    let metadata: serde_json::Value = serde_json::from_slice(&dir.read(MANIFEST_FILE).unwrap()).unwrap();
    assert_eq!(metadata["schema_version"], 7);
    assert_eq!(totals(&load(&store, &name)), (17, 5));
}

#[test]
fn a_receipt_free_commit_can_replace_counters_with_zero_without_resurrecting_an_old_snapshot() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("compat-reset-zero").unwrap();
    let mut session = start(&store, &name);
    commit(&mut session, 17, 5);
    commit(&mut session, 0, 0);
    assert_eq!(totals(session.state()), (0, 0));
    drop(session);
    let mut session = reopen(&store, &name);
    assert_eq!(totals(session.state()), (0, 0));
    assert_eq!(session.state().history.turns().len(), 2);
    let candidate = session.state().clone();
    block_on(session.commit_durable_state_replacement(candidate, 12)).unwrap();
    drop(session);
    assert_eq!(totals(&load(&store, &name)), (0, 0));
}

#[test]
fn failed_reply_append_keeps_the_compatibility_baseline_and_retry_adds_it_once() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("compat-failed-reply").unwrap();
    let first = receipt(
        70,
        ProviderUsage {
            input_tokens: Some(3),
            ..Default::default()
        },
    );
    let second = receipt(
        71,
        ProviderUsage {
            input_tokens: Some(4),
            cache_write_tokens: Some(0),
            ..Default::default()
        },
    );
    let mut session = start(&store, &name);
    commit(&mut session, 17, 5);
    record(&mut session, first);
    dir.faults().fail_file_sync();
    assert!(
        block_on(session.append_event(
            SessionUpdate::ReplyUsageRecorded(second.clone()),
            2,
            &Tracer::disabled()
        ))
        .is_err()
    );
    assert_eq!(totals(session.state()), (20, 5));
    assert_eq!(session.state().reply_usage.receipts().len(), 1);
    assert!(
        block_on(session.append_event(
            SessionUpdate::ReplyUsageRecorded(second.clone()),
            3,
            &Tracer::disabled()
        ))
        .is_err()
    );
    dir.faults().heal();
    drop(session);
    let mut session = reopen(&store, &name);
    assert_eq!(totals(session.state()), (20, 5));
    record(&mut session, second.clone());
    record(&mut session, second);
    drop(session);
    let restored = load(&store, &name);
    assert_eq!(totals(&restored), (24, 5));
    assert_eq!(restored.reply_usage.total().input_tokens, Some(7));
    assert_eq!(restored.reply_usage.total().cache_write_tokens, Some(0));
    assert_eq!(restored.reply_usage.receipts().len(), 2);
}

#[test]
fn archive_totals_below_retained_receipts_are_refused_before_publication() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("compat-incoherent-snapshot").unwrap();
    let mut session = start(&store, &name);
    commit(&mut session, 17, 5);
    record(
        &mut session,
        receipt(
            72,
            ProviderUsage {
                input_tokens: Some(9),
                ..Default::default()
            },
        ),
    );
    let before = dir.read(EVENTS_FILE).unwrap();
    let mut candidate = session.state().clone();
    candidate.total_input_tokens = 8;
    assert!(block_on(session.commit_durable_state_replacement(candidate, 12)).is_err());
    assert_eq!(totals(session.state()), (26, 5));
    assert_eq!(dir.read(EVENTS_FILE).unwrap(), before);
}

#[test]
fn zero_reset_and_title_rewrite_preserve_the_accounting_reader_requirement() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("compat-zero-title-reader").unwrap();
    let mut session = legacy_start65(&dir, &store, &name);
    commit(&mut session, 17, 5);
    commit(&mut session, 0, 0);
    block_on(session.rename_conversation("Saved zero totals")).unwrap();
    let metadata: serde_json::Value = serde_json::from_slice(&dir.read(MANIFEST_FILE).unwrap()).unwrap();
    assert_eq!(metadata["schema_version"], 6);
    let text = String::from_utf8(dir.read(EVENTS_FILE).unwrap()).unwrap();
    assert!(
        text.lines()
            .any(|line| { serde_json::from_str::<serde_json::Value>(line).unwrap()["schema_version"] == 3 })
    );
    drop(session);
    let mut session = reopen(&store, &name);
    assert_eq!(session.state().history.turns().len(), 2);
    assert_eq!(totals(session.state()), (0, 0));
    let candidate = session.state().clone();
    block_on(session.commit_durable_state_replacement(candidate, 12)).unwrap();
    drop(session);
    let metadata: serde_json::Value = serde_json::from_slice(&dir.read(MANIFEST_FILE).unwrap()).unwrap();
    assert_eq!(metadata["schema_version"], 7);
    let restored = load(&store, &name);
    assert_eq!(totals(&restored), (0, 0));
    assert_eq!(restored.history.turns().len(), 2);
    assert!(restored.reply_usage.is_empty());
}

#[test]
fn canonical_start_receipts_and_zero_title_rewrite_preserve_reader_requirement65() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("compat-canonical-reader65").unwrap();
    let mut session = start(&store, &name);
    let frames: Vec<serde_json::Value> = String::from_utf8(dir.read(EVENTS_FILE).unwrap())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["schema_version"], 4);
    assert!(frames[0].get("canonical_checkpoint").is_some());
    assert!(frames[0].get("compatibility_usage_totals").is_none());
    let first = receipt(
        64,
        ProviderUsage {
            input_tokens: Some(9),
            output_tokens: Some(0),
            ..Default::default()
        },
    );
    record(&mut session, first.clone());
    let frames: Vec<serde_json::Value> = String::from_utf8(dir.read(EVENTS_FILE).unwrap())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[1]["schema_version"], 2);
    assert!(frames[1].get("compatibility_usage_totals").is_none());
    drop(session);
    let restored = load(&store, &name);
    assert_eq!(totals(&restored), (9, 0));
    assert_eq!(restored.reply_usage.total(), first.usage);

    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("compat-canonical-zero65").unwrap();
    let mut session = start(&store, &name);
    commit(&mut session, 17, 5);
    commit(&mut session, 0, 0);
    block_on(session.rename_conversation("Saved zero totals")).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&dir.read(MANIFEST_FILE).unwrap()).unwrap()["schema_version"],
        7
    );
    let text = String::from_utf8(dir.read(EVENTS_FILE).unwrap()).unwrap();
    assert!(
        text.lines()
            .any(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["schema_version"] == 3)
    );
    drop(session);
    let mut session = reopen(&store, &name);
    assert_eq!(session.state().history.turns().len(), 2);
    assert_eq!(totals(session.state()), (0, 0));
    let candidate = session.state().clone();
    block_on(session.commit_durable_state_replacement(candidate, 12)).unwrap();
    drop(session);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&dir.read(MANIFEST_FILE).unwrap()).unwrap()["schema_version"],
        7
    );
    let restored = load(&store, &name);
    assert_eq!(totals(&restored), (0, 0));
    assert_eq!(restored.history.turns().len(), 2);
    assert!(restored.reply_usage.is_empty());
}

#[derive(Clone, Copy, Debug)]
enum ArchiveFailurePoint {
    Archive,
    Metadata,
    Permission,
    Recovery,
}

impl ArchiveFailurePoint {
    fn sync_call(self) -> u32 {
        match self {
            Self::Archive => 2,
            Self::Metadata => 3,
            Self::Permission => 4,
            Self::Recovery => 5,
        }
    }

    fn primary_error(self) -> LoadedWritableError {
        let failure = HostFailureError::Other("directory sync refused".to_owned());
        let storage = match self {
            Self::Archive => ConversationStorageError::Marker(MarkerError::Host(failure)),
            Self::Metadata | Self::Permission | Self::Recovery => {
                ConversationStorageError::Durable(DurableError::Indeterminate(failure))
            }
        };
        LoadedWritableError::Storage(storage)
    }
}

#[derive(Clone, Copy, Debug)]
enum ArchiveCaller {
    Loaded,
    Native,
}

#[derive(Clone, Copy, Debug)]
enum ArchiveFollowup {
    History,
    Receipt,
}

impl ArchiveFollowup {
    fn update(self) -> SessionUpdate {
        match self {
            Self::History => {
                let mut committed = turn(50, 12);
                committed.turn = HistoryTurn::from(AssistantHistoryTurn::new(
                    UserTurn::new("after replacement"),
                    "acknowledged after replacement",
                ));
                SessionUpdate::HistoryTurnCommitted(committed)
            }
            Self::Receipt => SessionUpdate::ReplyUsageRecorded(receipt(
                230,
                ProviderUsage {
                    input_tokens: Some(9),
                    output_tokens: Some(2),
                    ..Default::default()
                },
            )),
        }
    }

    fn event(self) -> Event {
        match self.update() {
            SessionUpdate::HistoryTurnCommitted(value) => Event::HistoryTurnCommitted(value),
            SessionUpdate::ReplyUsageRecorded(value) => Event::ReplyUsageRecorded(value),
            _ => unreachable!("the follow-up is history or a real receipt"),
        }
    }

    fn assert_durable_once(self, state: &DurableSessionState) {
        match self.update() {
            SessionUpdate::HistoryTurnCommitted(value) => {
                assert_eq!(totals(state), (50, 12));
                assert_eq!(state.history.turns().len(), 2);
                assert_eq!(state.history.turns()[1], value.turn);
                assert!(state.reply_usage.is_empty());
            }
            SessionUpdate::ReplyUsageRecorded(value) => {
                assert_eq!(totals(state), (40, 11));
                assert_eq!(state.history.turns().len(), 1);
                assert_eq!(state.reply_usage.receipts(), &[value]);
            }
            _ => unreachable!("the follow-up is history or a real receipt"),
        }
    }
}

fn archive_entry_inode(store: &PrivateStore, name: &str) -> u64 {
    block_on(store.handle().stat_child(&LeafName::new(name).unwrap()))
        .unwrap()
        .unwrap()
        .inode
}

fn archive_visible_files(dir: &MemoryPrivateDir) -> Vec<Option<Vec<u8>>> {
    [
        EVENTS_FILE,
        MANIFEST_FILE,
        PERMISSION_STATE_FILE,
        RECOVERY_CHECKPOINT_FILE,
        "component-publication-instance.json",
    ]
    .into_iter()
    .map(|name| dir.read(name))
    .collect()
}

fn archive_loaded(session: &mut NativeWritableSession) -> &mut LoadedWritableSession {
    match session {
        NativeWritableSession::Conversation(loaded) => loaded,
        NativeWritableSession::EventLog(_) => unreachable!("the fixture is a conversation"),
    }
}

fn archive_failure_cannot_lose_a_later_acknowledged_write(
    point: ArchiveFailurePoint,
    caller: ArchiveCaller,
    followup: ArchiveFollowup,
) {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("archive-retained-writer").unwrap();
    let mut loaded = start(&store, &name);
    commit(&mut loaded, 17, 5);
    drop(loaded);
    let loaded = reopen(&store, &name);
    assert_eq!(loaded.state().history.turns().len(), 1);
    let mut replacement = loaded.state().clone();
    replacement.total_input_tokens = 31;
    replacement.total_output_tokens = 9;
    replacement.updated_at = UnixMillis::new(12);
    let before = [EVENTS_FILE, MANIFEST_FILE, PERMISSION_STATE_FILE].map(|name| archive_entry_inode(&store, name));
    let mut session = NativeWritableSession::from_conversation(loaded);
    let fixed = FixedClock::new();
    let timer = FixedTimer::on(fixed.clone());
    let clock: Arc<dyn Clock> = Arc::new(fixed);
    let tracer = Arc::new(Tracer::disabled());
    let entropy = FixedEntropy::zeroed();
    let cancel = CancelToken::new();
    let host = SessionHost {
        clock: &clock,
        timer: &timer,
        entropy: &entropy,
        cancel: &cancel,
        tracer: &tracer,
    };
    let options = Options::default();
    let tail = FailedTailDisposition::RollbackBeforeAdapterContinue;
    dir.faults().fail_dir_sync_at(point.sync_call());
    match caller {
        ArchiveCaller::Loaded => assert_eq!(
            block_on(archive_loaded(&mut session).commit_durable_state_replacement(replacement.clone(), 12)),
            Err(point.primary_error()),
            "the original storage failure must survive: {point:?} {followup:?}",
        ),
        ArchiveCaller::Native => assert_eq!(
            block_on(session.commit_state_replacement(
                replacement,
                ReplacementReason::LogCompaction,
                tail,
                &options,
                &host,
            )),
            Err(CommitError::ProjectionsUnwritable),
        ),
    }
    assert_eq!(dir.faults().dir_syncs(), point.sync_call());
    let after = [EVENTS_FILE, MANIFEST_FILE, PERMISSION_STATE_FILE].map(|name| archive_entry_inode(&store, name));
    assert_ne!(before[0], after[0], "archive rename must have succeeded");
    assert_eq!(before[1] != after[1], point.sync_call() >= 3);
    assert_eq!(before[2] != after[2], point.sync_call() >= 4);
    assert!(dir.read(CONVERSATION_MIGRATION_TEMP_FILE).is_none());
    let published = load(&store, &name);
    assert_eq!(totals(&published), (31, 9));
    assert_eq!(published.history.turns().len(), 1);
    assert!(published.reply_usage.is_empty());
    dir.faults().heal();
    let visible = archive_visible_files(&dir);
    let acknowledged = match caller {
        ArchiveCaller::Loaded => block_on(archive_loaded(&mut session).append_event(followup.update(), 13, &tracer))
            .map_err(|error| {
                assert_eq!(
                    error,
                    LoadedWritableError::Writer(ConversationWriterError::SessionCommitFailed)
                );
            })
            .is_ok(),
        ArchiveCaller::Native => {
            block_on(session.append_event(followup.event(), UnixMillis::new(13), tail, &options, &host))
                .map_err(|error| assert_eq!(error, CommitError::ProjectionsUnwritable))
                .is_ok()
        }
    };
    if !acknowledged {
        let refused = LoadedWritableError::Writer(ConversationWriterError::SessionCommitFailed);
        assert_eq!(block_on(session.confirm_writer()), Err(refused.clone()));
        let loaded = archive_loaded(&mut session);
        assert_eq!(loaded.require_writable(), Err(refused.clone()));
        for next in [ArchiveFollowup::History, ArchiveFollowup::Receipt] {
            assert_eq!(
                block_on(loaded.append_event(next.update(), 14, &tracer)),
                Err(refused.clone()),
            );
        }
        assert_eq!(
            block_on(loaded.commit_durable_state_replacement(published.clone(), 15)),
            Err(refused.clone()),
        );
        assert_eq!(
            block_on(loaded.rename_conversation("must remain refused")),
            Err(refused.clone())
        );
        assert_eq!(
            block_on(loaded.replace_permission_state(published.permission_state.clone(), 16)),
            Err(refused),
        );
        assert_eq!(archive_visible_files(&dir), visible);
    }
    drop(session);
    let mut reopened = reopen(&store, &name);
    if acknowledged {
        followup.assert_durable_once(reopened.state());
    } else {
        assert_eq!(totals(reopened.state()), totals(&published));
        assert_eq!(reopened.state().history, published.history);
        assert_eq!(reopened.state().reply_usage, published.reply_usage);
        block_on(reopened.append_event(followup.update(), 17, &tracer)).unwrap();
        followup.assert_durable_once(&load(&store, &name));
    }
    if matches!(followup, ArchiveFollowup::Receipt) {
        block_on(reopened.append_event(followup.update(), 18, &tracer)).unwrap();
        block_on(reopened.append_event(followup.update(), 19, &tracer)).unwrap();
    }
    drop(reopened);
    followup.assert_durable_once(&load(&store, &name));
}

#[test]
fn archive_replacement_loaded_history_after_archive_sync_is_refused_or_durable() {
    archive_failure_cannot_lose_a_later_acknowledged_write(
        ArchiveFailurePoint::Archive,
        ArchiveCaller::Loaded,
        ArchiveFollowup::History,
    );
}

#[test]
fn archive_replacement_loaded_receipt_after_archive_sync_is_refused_or_durable() {
    archive_failure_cannot_lose_a_later_acknowledged_write(
        ArchiveFailurePoint::Archive,
        ArchiveCaller::Loaded,
        ArchiveFollowup::Receipt,
    );
}

#[test]
fn archive_replacement_native_history_after_archive_sync_is_refused_or_durable() {
    archive_failure_cannot_lose_a_later_acknowledged_write(
        ArchiveFailurePoint::Archive,
        ArchiveCaller::Native,
        ArchiveFollowup::History,
    );
}

#[test]
fn archive_replacement_native_receipt_after_archive_sync_is_refused_or_durable() {
    archive_failure_cannot_lose_a_later_acknowledged_write(
        ArchiveFailurePoint::Archive,
        ArchiveCaller::Native,
        ArchiveFollowup::Receipt,
    );
}

#[test]
fn archive_replacement_loaded_history_after_metadata_sync_is_refused_or_durable() {
    archive_failure_cannot_lose_a_later_acknowledged_write(
        ArchiveFailurePoint::Metadata,
        ArchiveCaller::Loaded,
        ArchiveFollowup::History,
    );
}

#[test]
fn archive_replacement_loaded_receipt_after_metadata_sync_is_refused_or_durable() {
    archive_failure_cannot_lose_a_later_acknowledged_write(
        ArchiveFailurePoint::Metadata,
        ArchiveCaller::Loaded,
        ArchiveFollowup::Receipt,
    );
}

#[test]
fn archive_replacement_native_history_after_metadata_sync_is_refused_or_durable() {
    archive_failure_cannot_lose_a_later_acknowledged_write(
        ArchiveFailurePoint::Metadata,
        ArchiveCaller::Native,
        ArchiveFollowup::History,
    );
}

#[test]
fn archive_replacement_native_receipt_after_metadata_sync_is_refused_or_durable() {
    archive_failure_cannot_lose_a_later_acknowledged_write(
        ArchiveFailurePoint::Metadata,
        ArchiveCaller::Native,
        ArchiveFollowup::Receipt,
    );
}

#[test]
fn archive_replacement_loaded_history_after_permission_sync_is_refused_or_durable() {
    archive_failure_cannot_lose_a_later_acknowledged_write(
        ArchiveFailurePoint::Permission,
        ArchiveCaller::Loaded,
        ArchiveFollowup::History,
    );
}

#[test]
fn archive_replacement_loaded_receipt_after_permission_sync_is_refused_or_durable() {
    archive_failure_cannot_lose_a_later_acknowledged_write(
        ArchiveFailurePoint::Permission,
        ArchiveCaller::Loaded,
        ArchiveFollowup::Receipt,
    );
}

#[test]
fn archive_replacement_native_history_after_permission_sync_is_refused_or_durable() {
    archive_failure_cannot_lose_a_later_acknowledged_write(
        ArchiveFailurePoint::Permission,
        ArchiveCaller::Native,
        ArchiveFollowup::History,
    );
}

#[test]
fn archive_replacement_native_receipt_after_permission_sync_is_refused_or_durable() {
    archive_failure_cannot_lose_a_later_acknowledged_write(
        ArchiveFailurePoint::Permission,
        ArchiveCaller::Native,
        ArchiveFollowup::Receipt,
    );
}

#[test]
fn archive_replacement_loaded_history_after_recovery_sync_is_refused_or_durable() {
    archive_failure_cannot_lose_a_later_acknowledged_write(
        ArchiveFailurePoint::Recovery,
        ArchiveCaller::Loaded,
        ArchiveFollowup::History,
    );
}

#[test]
fn archive_replacement_loaded_receipt_after_recovery_sync_is_refused_or_durable() {
    archive_failure_cannot_lose_a_later_acknowledged_write(
        ArchiveFailurePoint::Recovery,
        ArchiveCaller::Loaded,
        ArchiveFollowup::Receipt,
    );
}

#[test]
fn archive_replacement_native_history_after_recovery_sync_is_refused_or_durable() {
    archive_failure_cannot_lose_a_later_acknowledged_write(
        ArchiveFailurePoint::Recovery,
        ArchiveCaller::Native,
        ArchiveFollowup::History,
    );
}

#[test]
fn archive_replacement_native_receipt_after_recovery_sync_is_refused_or_durable() {
    archive_failure_cannot_lose_a_later_acknowledged_write(
        ArchiveFailurePoint::Recovery,
        ArchiveCaller::Native,
        ArchiveFollowup::Receipt,
    );
}

#[test]
fn archive_replacement_success_installs_a_writable_canonical_writer() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir);
    let name = SessionId::new("archive-success-writer").unwrap();
    let mut session = start(&store, &name);
    commit(&mut session, 17, 5);
    drop(session);
    let mut session = reopen(&store, &name);
    let mut replacement = session.state().clone();
    replacement.total_input_tokens = 31;
    replacement.total_output_tokens = 9;
    block_on(session.commit_durable_state_replacement(replacement, 12)).unwrap();
    block_on(session.confirm_writer()).unwrap();
    block_on(session.append_event(ArchiveFollowup::History.update(), 13, &Tracer::disabled())).unwrap();
    drop(session);
    ArchiveFollowup::History.assert_durable_once(&load(&store, &name));
}

#[test]
fn archive_replacement_validation_refusal_does_not_fence_an_unchanged_writer() {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir);
    let name = SessionId::new("archive-validation-writer").unwrap();
    let mut session = start(&store, &name);
    commit(&mut session, 17, 5);
    block_on(session.append_event(ArchiveFollowup::Receipt.update(), 2, &Tracer::disabled())).unwrap();
    let mut invalid = session.state().clone();
    invalid.total_input_tokens = 0;
    assert!(block_on(session.commit_durable_state_replacement(invalid, 12)).is_err());
    block_on(session.confirm_writer()).unwrap();
    record(
        &mut session,
        receipt(
            231,
            ProviderUsage {
                input_tokens: Some(3),
                ..Default::default()
            },
        ),
    );
    drop(session);
    let restored = load(&store, &name);
    assert_eq!(totals(&restored), (29, 7));
    assert_eq!(restored.reply_usage.receipts().len(), 2);
}

const PUBLICATION_COUNTER81: &str = "component-publication-instance.json";

fn counter_entries81(dir: &MemoryPrivateDir, store: &PrivateStore) -> Vec<(String, Option<Vec<u8>>, u64)> {
    let mut names = dir.names();
    names.sort();
    names
        .into_iter()
        .map(|name| {
            let bytes = dir.read(&name);
            let inode = archive_entry_inode(store, &name);
            (name, bytes, inode)
        })
        .collect()
}

fn counter_descriptor_instances81(dir: &MemoryPrivateDir) -> Vec<u64> {
    String::from_utf8(dir.read(EVENTS_FILE).unwrap())
        .unwrap()
        .lines()
        .filter_map(|line| {
            let frame: serde_json::Value = serde_json::from_str(line).unwrap();
            frame.get("canonical_checkpoint").map(|record| {
                assert_eq!(frame["schema_version"], 4);
                assert_eq!(record["kind"], "descriptor");
                assert_eq!(record["presence"], "absent");
                record["instance"].as_u64().unwrap()
            })
        })
        .collect()
}

fn counter_control_generations90(dir: &MemoryPrivateDir, instance: u64) {
    let events = String::from_utf8(dir.read(EVENTS_FILE).unwrap()).unwrap();
    assert!(events.lines().all(|line| {
        serde_json::from_str::<serde_json::Value>(line)
            .unwrap()
            .get("component_publication")
            .is_none()
    }));
    for control in [MANIFEST_FILE, PERMISSION_STATE_FILE] {
        let value: serde_json::Value = serde_json::from_slice(&dir.read(control).unwrap()).unwrap();
        assert!(value.get("component_generation").is_none(), "{control}");
    }
    let recovery: serde_json::Value = serde_json::from_slice(&dir.read(RECOVERY_CHECKPOINT_FILE).unwrap()).unwrap();
    assert_eq!(recovery["component_generation"], format!("instance-{instance}"));
}

fn counter_reservation_failure_keeps_old_state81(caller: ArchiveCaller, followup: ArchiveFollowup) {
    let dir = MemoryPrivateDir::new();
    let store = PrivateStore::new(dir.clone());
    let name = SessionId::new("archive-counter-reservation").unwrap();
    let mut old = initial(&name);
    old.history.push(turn(17, 5).turn);
    old.total_input_tokens = 17;
    old.total_output_tokens = 5;
    let loaded = block_on(create_conversation_session(
        locked(&store, &name),
        old.clone(),
        &FixedEntropy::zeroed(),
    ))
    .unwrap();
    assert_eq!(loaded.state(), &old);
    drop(loaded);
    let loaded = reopen(&store, &name);
    assert_eq!(loaded.state(), &old);
    assert_eq!(load(&store, &name), old);
    assert_eq!(counter_descriptor_instances81(&dir), vec![1]);
    assert_eq!(dir.read(PUBLICATION_COUNTER81).unwrap().as_slice(), b"1");
    assert!(dir.read(CONVERSATION_MIGRATION_TEMP_FILE).is_none());
    counter_control_generations90(&dir, 1);
    let before = counter_entries81(&dir, &store);
    let mut replacement = old.clone();
    replacement.total_input_tokens = 31;
    replacement.total_output_tokens = 9;
    replacement.updated_at = UnixMillis::new(12);
    let mut session = NativeWritableSession::from_conversation(loaded);
    let fixed = FixedClock::new();
    let timer = FixedTimer::on(fixed.clone());
    let clock: Arc<dyn Clock> = Arc::new(fixed);
    let tracer = Arc::new(Tracer::disabled());
    let entropy = FixedEntropy::zeroed();
    let cancel = CancelToken::new();
    let host = SessionHost {
        clock: &clock,
        timer: &timer,
        entropy: &entropy,
        cancel: &cancel,
        tracer: &tracer,
    };
    let options = Options::default();
    let tail = FailedTailDisposition::RollbackBeforeAdapterContinue;
    dir.faults().fail_dir_sync_at(1);
    match caller {
        ArchiveCaller::Loaded => assert_eq!(
            block_on(archive_loaded(&mut session).commit_durable_state_replacement(replacement.clone(), 12)),
            Err(LoadedWritableError::Storage(ConversationStorageError::Durable(
                DurableError::Indeterminate(HostFailureError::Other("directory sync refused".to_owned()))
            ))),
        ),
        ArchiveCaller::Native => assert_eq!(
            block_on(session.commit_state_replacement(
                replacement.clone(),
                ReplacementReason::LogCompaction,
                tail,
                &options,
                &host,
            )),
            Err(CommitError::ProjectionsUnwritable),
        ),
    }
    assert_eq!(dir.faults().dir_syncs(), 1);
    assert_eq!(archive_loaded(&mut session).state(), &old);
    assert_eq!(load(&store, &name), old);
    assert_eq!(counter_descriptor_instances81(&dir), vec![1]);
    assert_eq!(dir.read(PUBLICATION_COUNTER81).unwrap().as_slice(), b"2");
    assert_eq!(dir.read(CONVERSATION_MIGRATION_TEMP_FILE), Some(Vec::<u8>::new()),);
    let failed = counter_entries81(&dir, &store);
    let live = |entries: &[(String, Option<Vec<u8>>, u64)]| {
        entries
            .iter()
            .filter(|(name, _, _)| name != PUBLICATION_COUNTER81 && name != CONVERSATION_MIGRATION_TEMP_FILE)
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(live(&failed), live(&before));
    let counter_inode = |entries: &[(String, Option<Vec<u8>>, u64)]| {
        entries
            .iter()
            .find(|(name, _, _)| name == PUBLICATION_COUNTER81)
            .unwrap()
            .2
    };
    assert_ne!(counter_inode(&failed), counter_inode(&before));
    dir.faults().heal();
    assert_eq!(dir.faults().dir_syncs(), 0);
    assert_eq!(counter_entries81(&dir, &store), failed);
    let refused = LoadedWritableError::Writer(ConversationWriterError::SessionCommitFailed);
    match caller {
        ArchiveCaller::Loaded => assert_eq!(
            block_on(archive_loaded(&mut session).append_event(followup.update(), 13, &tracer)),
            Err(refused.clone()),
        ),
        ArchiveCaller::Native => assert_eq!(
            block_on(session.append_event(followup.event(), UnixMillis::new(13), tail, &options, &host,)),
            Err(CommitError::ProjectionsUnwritable),
        ),
    }
    assert_eq!(block_on(session.confirm_writer()), Err(refused.clone()));
    let loaded = archive_loaded(&mut session);
    assert_eq!(loaded.require_writable(), Err(refused.clone()));
    for next in [ArchiveFollowup::History, ArchiveFollowup::Receipt] {
        assert_eq!(
            block_on(loaded.append_event(next.update(), 14, &tracer)),
            Err(refused.clone()),
        );
    }
    assert_eq!(
        block_on(loaded.commit_durable_state_replacement(replacement.clone(), 15)),
        Err(refused.clone()),
    );
    assert_eq!(
        block_on(loaded.rename_conversation("must remain refused")),
        Err(refused.clone()),
    );
    assert_eq!(
        block_on(loaded.replace_permission_state(old.permission_state.clone(), 16)),
        Err(refused.clone()),
    );
    if matches!(caller, ArchiveCaller::Native) {
        for next in [ArchiveFollowup::History, ArchiveFollowup::Receipt] {
            assert_eq!(
                block_on(session.append_event(next.event(), UnixMillis::new(16), tail, &options, &host,)),
                Err(CommitError::ProjectionsUnwritable),
            );
        }
        assert_eq!(
            block_on(session.commit_state_replacement(
                replacement.clone(),
                ReplacementReason::LogCompaction,
                tail,
                &options,
                &host,
            )),
            Err(CommitError::ProjectionsUnwritable),
        );
    }
    assert_eq!(archive_loaded(&mut session).state(), &old);
    assert_eq!(load(&store, &name), old);
    assert_eq!(counter_entries81(&dir, &store), failed);
    assert_eq!(dir.faults().dir_syncs(), 0);
    drop(session);
    let mut reopened = reopen(&store, &name);
    assert_eq!(reopened.state(), &old);
    assert_eq!(counter_entries81(&dir, &store), failed);
    assert_eq!(dir.faults().dir_syncs(), 0);
    block_on(reopened.confirm_writer()).unwrap();
    reopened.require_writable().unwrap();
    block_on(reopened.commit_durable_state_replacement(replacement.clone(), 12)).unwrap();
    assert_eq!(reopened.state(), &replacement);
    assert_eq!(load(&store, &name), replacement);
    assert_eq!(dir.faults().dir_syncs(), 5);
    assert_eq!(dir.read(PUBLICATION_COUNTER81).unwrap().as_slice(), b"3");
    assert_eq!(counter_descriptor_instances81(&dir), vec![3]);
    assert!(dir.read(CONVERSATION_MIGRATION_TEMP_FILE).is_none());
    assert_ne!(
        archive_entry_inode(&store, EVENTS_FILE),
        before.iter().find(|(name, _, _)| name == EVENTS_FILE).unwrap().2,
    );
    counter_control_generations90(&dir, 3);
    drop(reopened);
    let mut resumed = NativeWritableSession::from_conversation(reopen(&store, &name));
    assert_eq!(archive_loaded(&mut resumed).state(), &replacement);
    match caller {
        ArchiveCaller::Loaded => {
            block_on(archive_loaded(&mut resumed).append_event(followup.update(), 17, &tracer)).unwrap();
        }
        ArchiveCaller::Native => {
            block_on(resumed.append_event(followup.event(), UnixMillis::new(17), tail, &options, &host)).unwrap();
        }
    }
    followup.assert_durable_once(&load(&store, &name));
    drop(resumed);
    let mut reopened = reopen(&store, &name);
    followup.assert_durable_once(reopened.state());
    let acknowledged = counter_entries81(&dir, &store);
    if matches!(followup, ArchiveFollowup::Receipt) {
        block_on(reopened.append_event(followup.update(), 18, &tracer)).unwrap();
        block_on(reopened.append_event(followup.update(), 19, &tracer)).unwrap();
        assert_eq!(counter_entries81(&dir, &store), acknowledged);
    }
    drop(reopened);
    let reopened = reopen(&store, &name);
    followup.assert_durable_once(reopened.state());
    assert_eq!(counter_descriptor_instances81(&dir), vec![3]);
    assert_eq!(dir.read(PUBLICATION_COUNTER81).unwrap().as_slice(), b"3");
    assert!(dir.read(CONVERSATION_MIGRATION_TEMP_FILE).is_none());
}

#[test]
fn archive_counter_reservation_loaded_history_is_fenced_until_reopen81() {
    counter_reservation_failure_keeps_old_state81(ArchiveCaller::Loaded, ArchiveFollowup::History);
}

#[test]
fn archive_counter_reservation_loaded_receipt_is_fenced_until_reopen81() {
    counter_reservation_failure_keeps_old_state81(ArchiveCaller::Loaded, ArchiveFollowup::Receipt);
}

#[test]
fn archive_counter_reservation_native_history_is_fenced_until_reopen81() {
    counter_reservation_failure_keeps_old_state81(ArchiveCaller::Native, ArchiveFollowup::History);
}

#[test]
fn archive_counter_reservation_native_receipt_is_fenced_until_reopen81() {
    counter_reservation_failure_keeps_old_state81(ArchiveCaller::Native, ArchiveFollowup::Receipt);
}
