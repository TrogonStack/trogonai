//! Partial compaction retains the exact external-data suffix at a tool boundary.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use futures_executor::block_on;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use trogonai_harness_agent::context_compaction_plan::{RetainedWindowOptions, prepare_retained_compaction_window};
use trogonai_harness_agent::runtime_execution_memory::{
    CompactedExecutionBoundary, restored_steering_message, retained_message_offset,
};
use trogonai_harness_gateway::Capabilities;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode};
use trogonai_harness_session::context_history::context_history_range;
use trogonai_harness_session::conversation_event::{
    ConversationEnvelope, append_history_turn_conversation_events, conversation_event_schema,
    decode_conversation_envelope, encode_conversation_frame,
};
use trogonai_harness_session::conversation_storage::load_conversation_state_if_present;
use trogonai_harness_session::durable_state::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::event_log::{Event, HistoryTurnCommitted};
use trogonai_harness_session::history_messages::append_execution_memory_messages_with_steering;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log::{FailedTailDisposition, Options};
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::native_writable::NativeWritableSession;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::{durable_execution_json, parse_durable_execution};
use trogonai_harness_types::execution::{PersistedSteering, ToolExecutionStep};
use trogonai_harness_types::external_observation::{ExternalObservation, PersistedExternalObservation};
use trogonai_harness_types::history::CompactedSummaryHistoryTurn;
use trogonai_harness_types::{
    AssistantHistoryTurn, ContextHistoryCut, ExecutionMemory, HistoryTurn, Message, ModelId, PersistedToolResult,
    PersistedToolStatus, ProviderId, ProviderSelection, ToolCall, ToolCallId, ToolName, UserTurn,
};
use trogonai_harness_types::{SessionId, UnixMillis};

fn execution() -> ExecutionMemory {
    let call = ToolCall::local(
        ToolCallId::new("read-status").unwrap(),
        ToolName::new("read_status").unwrap(),
        "{}".into(),
    );
    ExecutionMemory {
        tool_steps: vec![ToolExecutionStep::new(
            vec![call.clone()],
            vec![PersistedToolResult::new(
                call.id,
                call.name,
                PersistedToolStatus::Success,
                "completed-status-result",
            )],
        )],
        steering: vec![PersistedSteering::new("retain the user directive", 1)],
        external_observations: (0..4)
            .map(|index| PersistedExternalObservation {
                after_tool_steps: usize::from(index >= 2),
                observation: ExternalObservation {
                    producer: "admitted-producer".into(),
                    subscription: "watch".into(),
                    generation: 1,
                    delivery: format!("event-{index}"),
                    position: index + 1,
                    text: format!("observation-{index}"),
                },
            })
            .collect(),
        ..ExecutionMemory::default()
    }
}

fn messages(execution: &ExecutionMemory) -> Vec<Message> {
    let mut messages = Vec::new();
    append_execution_memory_messages_with_steering(&mut messages, execution, restored_steering_message);
    messages
}

fn identities(execution: &ExecutionMemory) -> Vec<String> {
    execution
        .external_observations
        .iter()
        .map(|entry| entry.observation.delivery.clone())
        .collect()
}

fn assert_runtime_cut(steps: usize, count: usize, offset: usize) {
    let original = execution();
    let cut = CompactedExecutionBoundary {
        tool_steps: steps,
        steering: 0,
        external_observations: count,
    };
    let projected = cut.project(original.clone());
    let mut expected = original.external_observations[count..].to_vec();
    for entry in &mut expected {
        entry.after_tool_steps -= steps;
    }
    assert_eq!(projected.external_observations, expected);
    assert_eq!(retained_message_offset(&messages(&original), cut).unwrap(), offset);
    let reopened = parse_durable_execution(&durable_execution_json(&projected)).unwrap();
    assert_eq!(reopened, projected);
    let projected_messages = messages(&reopened);
    let data: Vec<_> = projected_messages
        .iter()
        .filter_map(|message| match message {
            Message::ExternalObservation { observation } => Some(observation.delivery.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(data, identities(&projected));
    assert_eq!(projected.steering.len(), 1);
    if steps == 0 {
        assert_eq!(projected.tool_steps[0].tool_calls.len(), 1);
        assert_eq!(projected.tool_steps[0].tool_results.len(), 1);
    }
}

#[test]
fn cuts_before_between_and_after_boundary_zero_data_keep_the_exact_suffix() {
    for count in 0..=2 {
        assert_runtime_cut(0, count, count);
    }
}

#[test]
fn cuts_at_a_completed_tool_boundary_do_not_drop_uncut_data() {
    for count in 2..=4 {
        assert_runtime_cut(1, count, count + 2);
    }
}

#[test]
fn persisted_history_prefix_and_suffix_partition_data_without_replay_or_loss() {
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("inspect status"), "done");
    turn.execution = execution();
    let history = [HistoryTurn::Assistant(Box::new(turn))];
    for (steps, count) in [(0, 1), (0, 2), (1, 2), (1, 3), (1, 4)] {
        let cut = ContextHistoryCut {
            turns: 0,
            tool_steps: steps,
            steering: 0,
            external_observations: count,
        };
        let prefix = context_history_range(&history, ContextHistoryCut::default(), Some(cut)).expect("exact prefix");
        let suffix = context_history_range(&history, cut, None).expect("exact suffix");
        let original = execution();
        assert_eq!(prefix.len(), 1);
        assert_eq!(suffix.len(), 1);
        assert_eq!(
            identities(prefix[0].execution().unwrap()),
            identities(&original)[..count]
        );
        let retained = suffix[0].execution().unwrap();
        assert_eq!(identities(retained), identities(&original)[count..]);
        for entry in &retained.external_observations {
            let source = original
                .external_observations
                .iter()
                .find(|source| source.observation == entry.observation)
                .unwrap();
            assert_eq!(entry.after_tool_steps, source.after_tool_steps - steps);
        }
        assert_eq!(
            parse_durable_execution(&durable_execution_json(retained)).unwrap(),
            *retained
        );
    }
}

#[test]
fn impossible_external_prefix_counts_are_refused_by_history_and_message_offsets() {
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("inspect status"), "done");
    turn.execution = execution();
    let history = [HistoryTurn::Assistant(Box::new(turn))];
    for (steps, count) in [(0, 5), (0, 3), (1, 1)] {
        let cut = ContextHistoryCut {
            turns: 0,
            tool_steps: steps,
            steering: 0,
            external_observations: count,
        };
        assert!(context_history_range(&history, cut, None).is_err());
        assert!(
            retained_message_offset(
                &messages(&execution()),
                CompactedExecutionBoundary {
                    tool_steps: steps,
                    steering: 0,
                    external_observations: count,
                },
            )
            .is_err()
        );
    }
}

#[test]
fn a_fully_compacted_active_prefix_counts_all_model_facing_external_data() {
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("inspect status"), "");
    turn.execution = execution();
    let window = prepare_retained_compaction_window(
        &[],
        Some(turn),
        &Capabilities::resolve("rust/fixture1", None),
        10_000,
        ProviderSelection {
            provider: ProviderId::Gateway,
            model: ModelId::new("rust/fixture1").unwrap(),
        },
        RetainedWindowOptions { target: Some(0) },
    )
    .unwrap();
    assert_eq!(window.cut.external_observations, 4);
    assert_eq!(window.cut.tool_steps, 1);
    assert_eq!(window.cut.steering, 1);
    assert!(window.retained_messages.is_empty());
}

#[test]
fn individually_cuttable_data_frames_refuse_a_legacy_envelope_version() {
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("inspect status"), "done");
    turn.execution.external_observations = execution().external_observations;
    for entry in &mut turn.execution.external_observations {
        entry.after_tool_steps = 0;
    }
    let mut events = Vec::new();
    append_history_turn_conversation_events(&mut events, &HistoryTurn::Assistant(Box::new(turn))).unwrap();
    let mut data_frames = 0;
    for (index, event) in events.into_iter().enumerate() {
        let frame = encode_conversation_frame(&ConversationEnvelope {
            schema_version: conversation_event_schema(&event),
            seq: index as u64 + 1,
            timestamp_ms: 0,
            event,
            compatibility_usage_totals: None,
        })
        .unwrap();
        let mut wire: serde_json::Value = serde_json::from_str(&frame).unwrap();
        if frame.contains("observation-") {
            data_frames += 1;
            assert!(wire["schema_version"].as_u64().unwrap() > 3);
            wire["schema_version"] = 3.into();
            assert!(decode_conversation_envelope(&wire.to_string()).is_err());
        }
    }
    assert_eq!(data_frames, 4, "each exact cut requires an individual frame");
}

#[test]
fn queued_worker_history_uses_the_same_exact_partial_cut() {
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("inspect status"), "done");
    turn.execution = execution();
    let history = [HistoryTurn::Assistant(Box::new(turn))];
    let cut = ContextHistoryCut {
        turns: 0,
        tool_steps: 1,
        steering: 0,
        external_observations: 3,
    };
    let projected = trogonai_harness_agent::worker_history::prepare_compacted_history(
        &history,
        CompactedSummaryHistoryTurn::new("Earlier context.", 0, 1),
        cut,
    )
    .unwrap();
    assert_eq!(projected.len(), 2);
    let retained = projected[1].execution().unwrap();
    assert_eq!(identities(retained), ["event-3"]);
    assert!(retained.tool_steps.is_empty());
    let mut impossible = cut;
    impossible.external_observations = 5;
    assert!(
        trogonai_harness_agent::worker_history::prepare_compacted_history(
            &history,
            CompactedSummaryHistoryTurn::new("Earlier context.", 0, 1),
            impossible,
        )
        .is_err()
    );
}

#[test]
fn a_native_conversation_compaction_reopens_the_exact_data_suffix() {
    struct Counter(AtomicU8);
    impl Entropy for Counter {
        fn fill(&self, bytes: &mut [u8]) {
            bytes.fill(self.0.fetch_add(1, Ordering::Relaxed));
        }
    }

    block_on(async {
        let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        let root = SessionsRoot::from_home(home.as_ref(), "/home/fixture", OpenMode::Writable)
            .await
            .unwrap();
        let fixed = FixedClock::new();
        let timer = FixedTimer::on(fixed.clone());
        let clock: Arc<dyn Clock> = Arc::new(fixed);
        let entropy = Counter(AtomicU8::new(1));
        let cancel = CancelToken::new();
        let tracer = Arc::new(trogonai_harness_host::trace::Tracer::disabled());
        let host = SessionHost {
            clock: &clock,
            timer: &timer,
            entropy: &entropy,
            cancel: &cancel,
            tracer: &tracer,
        };
        let id = SessionId::new("external-compaction").unwrap();
        let state = DurableSessionState::new(
            id.clone(),
            WorkspaceRoot::new("/workspace").unwrap(),
            UnixMillis::new(0),
            DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap()),
        );
        let options = Options::default();
        let mut loaded = root.start_conversation_session(state, &options, &host).await.unwrap();
        trogonai_harness_session::start::attach_loaded_writable_child_capability(root.display_root(), &mut loaded)
            .await
            .expect("public conversation writers retain a result artifact capability");
        let mut native = NativeWritableSession::from_conversation(loaded);
        let mut turn = AssistantHistoryTurn::new(UserTurn::new("inspect status"), "done");
        turn.execution = execution();
        let mut turn = HistoryTurn::Assistant(Box::new(turn));
        native
            .prepare_history_turn_for_commit(&mut turn)
            .await
            .expect("real tool results must be filed before conversation commit");
        native
            .append_event(
                Event::HistoryTurnCommitted(HistoryTurnCommitted {
                    conversation_language: Default::default(),
                    total_input_tokens: 0,
                    total_output_tokens: 0,
                    work_id: None,
                    turn,
                }),
                UnixMillis::new(0),
                FailedTailDisposition::RollbackBeforeAdapterContinue,
                &options,
                &host,
            )
            .await
            .expect("original turn and exact data are committed through the public writer");
        let store = native.store().clone();
        let before = load_conversation_state_if_present(&store, &id).await.unwrap().unwrap();
        assert_eq!(before.history.turns().len(), 1);
        assert_eq!(
            identities(before.history.turns()[0].execution().unwrap()),
            identities(&execution())
        );
        native
            .commit_context_compaction(
                CompactedSummaryHistoryTurn::new("Earlier context.", 0, 1),
                None,
                Some(ContextHistoryCut {
                    turns: 0,
                    tool_steps: 1,
                    steering: 0,
                    external_observations: 3,
                }),
                &host,
            )
            .await
            .expect("a partial external-data prefix must have exact conversation coverage");
        drop(native);
        let reopened = load_conversation_state_if_present(&store, &id).await.unwrap().unwrap();
        let retained: Vec<_> = reopened
            .history
            .turns()
            .iter()
            .filter_map(HistoryTurn::execution)
            .collect();
        assert_eq!(retained.len(), 1);
        assert_eq!(identities(retained[0]), ["event-3"]);
        assert_eq!(retained[0].external_observations[0].after_tool_steps, 0);
        assert!(retained[0].tool_steps.is_empty());
        assert_eq!(retained[0].steering.len(), 1);
        let archive = trogonai_harness_session::conversation_history::load_conversation_archive(&store)
            .await
            .unwrap();
        assert_eq!(archive.len(), 1);
        assert_eq!(
            identities(archive[0].execution().unwrap()),
            identities(&execution()),
            "compaction changes model context while retaining the original archive"
        );
    });
}
