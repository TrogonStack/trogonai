//! Completed provider replies retain nullable usage independently of history commits.
#![allow(clippy::unwrap_used)]

use std::num::NonZeroU64;

use futures_executor::block_on;
use trogonai_harness_session::durable_state::DurableSessionPreferences;
use trogonai_harness_session::event_log::{
    Envelope, Event, EventIdentifier, SessionStarted, encode_frame, reduce_jsonl,
};
use trogonai_harness_session::event_log::{
    IdentifierSequence, ReplacementReason, ReplacementWriteOptions, write_state_replacement,
};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::loaded_writable::{
    SessionUpdate, create_conversation_session, open_conversation_writable_session,
};
use trogonai_harness_session::reply_usage::ReplyUsage;
use trogonai_harness_session::reply_usage::ReplyUsageState;
use trogonai_harness_types::{ModelId, ProviderUsage, SessionId, UnixMillis};

fn id(value: u8) -> EventIdentifier {
    EventIdentifier::from_bytes([value; 16])
}
fn frame(seq: u64, event: Event) -> String {
    encode_frame(&Envelope {
        log_generation: id(1),
        seq: NonZeroU64::new(seq).unwrap(),
        event_id: id(seq as u8 + 1),
        timestamp: UnixMillis::new(seq as i64),
        event,
    })
    .unwrap()
}

#[test]
fn completed_reply_usage_reopens_once_without_a_committed_turn() {
    let root = WorkspaceRoot::new("/workspace").unwrap();
    let mut log = frame(
        1,
        Event::SessionStarted(SessionStarted {
            id: SessionId::new("usage-root").unwrap(),
            created_at: UnixMillis::new(1),
            origin_workspace_root: root.clone(),
            workspace_root: root,
            conversation_language: Default::default(),
            preferences: DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap()),
            subagent_child: false,
        }),
    );
    let reply = ReplyUsage {
        id: id(44),
        usage: ProviderUsage {
            input_tokens: Some(5),
            output_tokens: Some(2),
            cache_read_tokens: Some(0),
            cache_write_tokens: None,
            reasoning_tokens: Some(0),
            charged_micros: None,
        },
    };
    log.push_str(&frame(2, Event::ReplyUsageRecorded(reply.clone())));
    log.push_str(&frame(3, Event::ReplyUsageRecorded(reply)));
    let state = reduce_jsonl(&log, None).unwrap().state;
    assert!(state.history.turns().is_empty());
    assert_eq!(state.reply_usage.total().input_tokens, Some(5));
    assert_eq!(state.reply_usage.total().cache_read_tokens, Some(0));
    assert_eq!(state.reply_usage.total().cache_write_tokens, None);
    assert_eq!(reduce_jsonl(&log, None).unwrap().state.reply_usage, state.reply_usage);
}

fn locked(
    store: &trogonai_harness_host::PrivateStore,
    name: &SessionId,
) -> trogonai_harness_session::log::WritableSessionDir {
    let clock = trogonai_harness_host::memory::FixedClock::new();
    let timer = trogonai_harness_host::memory::FixedTimer::on(clock.clone());
    let lock = block_on(store.lock(
        &trogonai_harness_host::LeafName::new("writer.lock").unwrap(),
        std::time::Duration::ZERO,
        &clock,
        &timer,
        &trogonai_harness_host::CancelToken::new(),
    ))
    .unwrap();
    trogonai_harness_session::log::WritableSessionDir::new(store.clone(), name.clone(), Some(lock))
}

fn initial(name: &SessionId) -> trogonai_harness_session::durable_state::DurableSessionState {
    trogonai_harness_session::durable_state::DurableSessionState::new(
        name.clone(),
        WorkspaceRoot::new("/workspace").unwrap(),
        UnixMillis::new(0),
        DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap()),
    )
}

#[test]
fn a_completed_reply_survives_writer_drop_reopen_and_archive_replacement() {
    let dir = trogonai_harness_host::private_state::memory::MemoryPrivateDir::new();
    let store = trogonai_harness_host::PrivateStore::new(dir.clone());
    let name = SessionId::new("usage-conversation").unwrap();
    let entropy = trogonai_harness_host::memory::FixedEntropy::zeroed();
    let tracer = trogonai_harness_host::Tracer::disabled();
    let reply = ReplyUsage {
        id: id(77),
        usage: ProviderUsage {
            input_tokens: Some(9),
            cache_read_tokens: Some(0),
            ..Default::default()
        },
    };
    let mut session = block_on(create_conversation_session(
        locked(&store, &name),
        initial(&name),
        &entropy,
    ))
    .unwrap();
    block_on(session.append_event(SessionUpdate::ReplyUsageRecorded(reply.clone()), 1, &tracer)).unwrap();
    assert!(session.state().history.turns().is_empty());
    let metadata: serde_json::Value =
        serde_json::from_slice(&dir.read(trogonai_harness_session::log_markers::MANIFEST_FILE).unwrap()).unwrap();
    assert_eq!(metadata["schema_version"], 7);
    drop(session);
    let mut reopened = block_on(open_conversation_writable_session(
        locked(&store, &name),
        2,
        &entropy,
        &tracer,
    ))
    .unwrap();
    assert_eq!(reopened.state().reply_usage.total(), reply.usage);
    block_on(reopened.append_event(SessionUpdate::ReplyUsageRecorded(reply.clone()), 3, &tracer)).unwrap();
    assert_eq!(reopened.state().reply_usage.total().input_tokens, Some(9));
    let state = reopened.state().clone();
    block_on(reopened.commit_durable_state_replacement(state, 4)).unwrap();
    drop(reopened);
    let restored = block_on(open_conversation_writable_session(
        locked(&store, &name),
        5,
        &entropy,
        &tracer,
    ))
    .unwrap();
    assert_eq!(restored.state().reply_usage.total(), reply.usage);
}

#[test]
fn an_archive_replacement_cannot_erase_a_charged_reply() {
    let dir = trogonai_harness_host::private_state::memory::MemoryPrivateDir::new();
    let store = trogonai_harness_host::PrivateStore::new(dir);
    let name = SessionId::new("usage-replacement").unwrap();
    let entropy = trogonai_harness_host::memory::FixedEntropy::zeroed();
    let tracer = trogonai_harness_host::Tracer::disabled();
    let mut session = block_on(create_conversation_session(
        locked(&store, &name),
        initial(&name),
        &entropy,
    ))
    .unwrap();
    let reply = ReplyUsage {
        id: id(90),
        usage: ProviderUsage {
            input_tokens: Some(9),
            ..Default::default()
        },
    };
    block_on(session.append_event(SessionUpdate::ReplyUsageRecorded(reply.clone()), 1, &tracer)).unwrap();
    let mut candidate = session.state().clone();
    candidate.reply_usage = Default::default();
    assert!(
        block_on(session.commit_durable_state_replacement(candidate, 2)).is_err(),
        "a replacement must not discard published billing evidence"
    );
    assert_eq!(session.state().reply_usage.total(), reply.usage);
}

#[test]
fn a_journal_replacement_cannot_erase_a_charged_reply() {
    let root = WorkspaceRoot::new("/workspace").unwrap();
    let mut log = frame(
        1,
        Event::SessionStarted(SessionStarted {
            id: SessionId::new("usage-replacement").unwrap(),
            created_at: UnixMillis::new(1),
            origin_workspace_root: root.clone(),
            workspace_root: root,
            conversation_language: Default::default(),
            preferences: DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap()),
            subagent_child: false,
        }),
    );
    log.push_str(&frame(
        2,
        Event::ReplyUsageRecorded(ReplyUsage {
            id: id(91),
            usage: ProviderUsage {
                input_tokens: Some(9),
                ..Default::default()
            },
        }),
    ));
    let mut candidate = reduce_jsonl(&log, None).unwrap().state;
    candidate.reply_usage = Default::default();
    write_state_replacement(
        &mut log,
        &candidate,
        ReplacementWriteOptions {
            log_generation: id(1),
            first_seq: NonZeroU64::new(3).unwrap(),
            replacement_id: id(92),
            event_ids: &mut IdentifierSequence::from_seed(100),
            timestamp: UnixMillis::new(2),
            reason: ReplacementReason::LogCompaction,
        },
    )
    .unwrap();
    assert!(
        reduce_jsonl(&log, None).is_err(),
        "replay must refuse a replacement that drops published receipts"
    );
}

#[test]
fn indeterminate_reply_append_is_not_acknowledged_and_reopen_counts_it_at_most_once() {
    let dir = trogonai_harness_host::private_state::memory::MemoryPrivateDir::new();
    let store = trogonai_harness_host::PrivateStore::new(dir.clone());
    let name = SessionId::new("usage-failed-append").unwrap();
    let entropy = trogonai_harness_host::memory::FixedEntropy::zeroed();
    let tracer = trogonai_harness_host::Tracer::disabled();
    let first = ReplyUsage {
        id: id(80),
        usage: ProviderUsage {
            input_tokens: Some(3),
            ..Default::default()
        },
    };
    let second = ReplyUsage {
        id: id(81),
        usage: ProviderUsage {
            input_tokens: Some(4),
            cache_write_tokens: Some(0),
            ..Default::default()
        },
    };
    let mut session = block_on(create_conversation_session(
        locked(&store, &name),
        initial(&name),
        &entropy,
    ))
    .unwrap();
    block_on(session.append_event(SessionUpdate::ReplyUsageRecorded(first), 1, &tracer)).unwrap();
    dir.faults().fail_file_sync();
    assert!(block_on(session.append_event(SessionUpdate::ReplyUsageRecorded(second.clone()), 2, &tracer)).is_err());
    assert_eq!(session.state().reply_usage.total().input_tokens, Some(3));
    assert!(block_on(session.append_event(SessionUpdate::ReplyUsageRecorded(second.clone()), 3, &tracer)).is_err());
    dir.faults().heal();
    drop(session);
    let mut reopened = block_on(open_conversation_writable_session(
        locked(&store, &name),
        4,
        &entropy,
        &tracer,
    ))
    .unwrap();
    block_on(reopened.append_event(SessionUpdate::ReplyUsageRecorded(second), 5, &tracer)).unwrap();
    assert_eq!(reopened.state().reply_usage.total().input_tokens, Some(7));
    assert_eq!(reopened.state().reply_usage.total().cache_write_tokens, Some(0));
}

#[test]
fn conflicting_receipt_payload_cannot_mutate_the_published_totals() {
    let mut state = ReplyUsageState::default();
    let reply = ReplyUsage {
        id: id(42),
        usage: ProviderUsage {
            input_tokens: Some(u64::MAX),
            cache_read_tokens: Some(0),
            ..Default::default()
        },
    };
    state.record(reply.clone()).unwrap();
    assert!(
        state
            .record(ReplyUsage {
                usage: ProviderUsage {
                    input_tokens: Some(0),
                    ..reply.usage
                },
                ..reply.clone()
            })
            .is_err()
    );
    assert_eq!(state.total(), reply.usage);
    state
        .record(ReplyUsage {
            id: id(43),
            usage: ProviderUsage {
                input_tokens: Some(1),
                cache_write_tokens: Some(0),
                ..Default::default()
            },
        })
        .unwrap();
    assert_eq!(state.total().input_tokens, Some(u64::MAX));
    assert_eq!(state.total().cache_write_tokens, Some(0));
    let wire = serde_json::to_value(&reply).unwrap();
    assert_eq!(serde_json::from_value::<ReplyUsage>(wire.clone()).unwrap(), reply);
    let mut invalid = wire;
    invalid["usage"]["cache_read_tokens"] = serde_json::json!(-1);
    assert!(serde_json::from_value::<ReplyUsage>(invalid).is_err());
}
