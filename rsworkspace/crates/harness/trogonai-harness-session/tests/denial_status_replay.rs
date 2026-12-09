//! Typed denial provenance survives canonical save and reopen.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use futures_executor::block_on;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode};
use trogonai_harness_session::conversation_event::{
    ConversationEvent, decode_conversation_envelope, encode_conversation_frame,
};
use trogonai_harness_session::durable_state::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::event_log::{Event, HistoryTurnCommitted};
use trogonai_harness_session::history_messages::append_history_messages;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log::{FailedTailDisposition, Options};
use trogonai_harness_session::log_markers::{EVENTS_FILE, OpenMode};
use trogonai_harness_session::native_writable::NativeWritableSession;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::session_json::{SessionTokenUsage, render_session_json};
use trogonai_harness_session::stored_session::parse_stored_session;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::execution::{ToolExecutionStep, UserTurn};
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::{
    ConversationLanguage, Message, ModelId, PersistedToolResult, Profile, SessionId, ToolCall, ToolCallId, ToolName,
    ToolStatus, UnixMillis,
};

struct Sequence(AtomicU8);

impl Entropy for Sequence {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(self.0.fetch_add(1, Ordering::Relaxed));
    }
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: FixedTimer,
    entropy: Sequence,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        Self {
            timer: FixedTimer::on(clock.clone()),
            clock: Arc::new(clock),
            entropy: Sequence(AtomicU8::new(1)),
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: &self.timer,
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }
}

struct Conversation {
    home: Arc<MemoryPrivateDir>,
    root: SessionsRoot,
    native: NativeWritableSession,
    id: SessionId,
}

impl Conversation {
    fn new(harness: &Harness) -> Self {
        let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        let root =
            block_on(SessionsRoot::from_home(home.as_ref(), "/home/test", OpenMode::Writable)).expect("sessions root");
        let id = SessionId::new("denial-status-replay").expect("session id");
        let state = DurableSessionState::new(
            id.clone(),
            WorkspaceRoot::new("/work").expect("workspace"),
            UnixMillis::new(100),
            DurableSessionPreferences {
                provider: None,
                service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
                model: ModelId::new("r-model").expect("model"),
                effort: trogonai_harness_types::ReasoningEffort::Auto,
                fast_mode: false,
            },
        );
        let mut loaded = block_on(root.start_conversation_session(state, &Options::default(), &harness.host()))
            .expect("native conversation");
        block_on(
            trogonai_harness_session::start::attach_loaded_writable_child_capability(root.display_root(), &mut loaded),
        )
        .expect("native managed child capability");
        Self {
            home,
            root,
            native: NativeWritableSession::from_conversation(loaded),
            id,
        }
    }

    fn bytes(&self) -> Vec<u8> {
        self.home
            .dir(Profile::DIR_NAME)
            .expect("profile")
            .dir(Profile::SESSIONS_DIR)
            .expect("sessions")
            .dir(self.id.as_str())
            .expect("session")
            .read(EVENTS_FILE)
            .expect("events")
    }

    fn append(&mut self, mut turn: HistoryTurn, harness: &Harness) {
        block_on(self.native.prepare_history_turn_for_commit(&mut turn)).expect("canonical result retention");
        block_on(self.native.append_event(
            Event::HistoryTurnCommitted(HistoryTurnCommitted {
                conversation_language: self.native.state().conversation_language.clone(),
                total_input_tokens: 0,
                total_output_tokens: 0,
                work_id: None,
                turn,
            }),
            UnixMillis::new(120),
            FailedTailDisposition::RollbackBeforeAdapterContinue,
            &Options::default(),
            &harness.host(),
        ))
        .expect("turn committed");
    }

    fn resume(self, harness: &Harness) -> trogonai_harness_session::LoadedWritableSession {
        drop(self.native);
        block_on(
            self.root
                .resume_conversation_for_write(&self.id, &Options::default(), &harness.host()),
        )
        .expect("public native resume")
    }
}

fn mixed_turn() -> HistoryTurn {
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("read the permitted sources"), "done");
    let calls: Vec<_> = (0..4)
        .map(|i| {
            ToolCall::local(
                ToolCallId::new(format!("call-{i}")).unwrap(),
                ToolName::new("read_file").unwrap(),
                r#"{"path":"report.txt"}"#.to_owned(),
            )
        })
        .collect();
    let outcomes = [
        ToolStatus::Denied,
        ToolStatus::Error,
        ToolStatus::Success,
        ToolStatus::Denied,
    ];
    let results = calls
        .iter()
        .zip(outcomes)
        .map(|(call, status)| {
            let mut result = PersistedToolResult::new(
                call.id.clone(),
                call.name.clone(),
                status.into(),
                // The body is deliberately identical. Only typed provenance distinguishes it.
                "tool_permission_denied",
            );
            result.review_feedback = status == ToolStatus::Denied;
            result
        })
        .collect();
    turn.execution.tool_steps.push(ToolExecutionStep::new(calls, results));
    HistoryTurn::Assistant(Box::new(turn))
}

fn statuses(history: &[HistoryTurn]) -> Vec<ToolStatus> {
    let mut messages = Vec::new();
    append_history_messages(&mut messages, history);
    messages
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult { status, .. } => Some(*status),
            _ => None,
        })
        .collect()
}

#[test]
fn canonical_writer_reopen_preserves_mixed_denial_provenance() {
    let harness = Harness::new();
    let mut conversation = Conversation::new(&harness);
    conversation.append(mixed_turn(), &harness);
    assert!(!conversation.bytes().is_empty());
    let loaded = conversation.resume(&harness);
    assert_eq!(
        statuses(loaded.state().history.turns()),
        [
            ToolStatus::Denied,
            ToolStatus::Error,
            ToolStatus::Success,
            ToolStatus::Denied
        ]
    );
}

#[test]
fn snapshot_roundtrip_preserves_new_denials_and_legacy_failure_stays_error() {
    let encoded = render_session_json(
        &SessionId::new("denial-snapshot").unwrap(),
        UnixMillis::new(1),
        UnixMillis::new(2),
        &ConversationLanguage::default(),
        None,
        &[mixed_turn()],
        SessionTokenUsage::default(),
    );
    let restored = parse_stored_session(&encoded).unwrap();
    assert_eq!(
        statuses(&restored.history),
        [
            ToolStatus::Denied,
            ToolStatus::Error,
            ToolStatus::Success,
            ToolStatus::Denied
        ]
    );
    let legacy = encoded.replace("\"denied\"", "\"failure\"");
    assert_eq!(
        statuses(&parse_stored_session(&legacy).unwrap().history),
        [
            ToolStatus::Error,
            ToolStatus::Error,
            ToolStatus::Success,
            ToolStatus::Error
        ]
    );
    let malformed = encoded.replace("\"denied\"", "\"unknown-status\"");
    assert!(parse_stored_session(&malformed).is_err());
}

#[test]
fn denial_wire_roundtrip_keeps_review_feedback_local_and_unknown_statuses_closed() {
    for (status, native, feedback, valid) in [
        ("failure", false, true, true),
        ("denied", false, true, true),
        ("failure", true, true, false),
        ("denied", true, true, false),
        ("success", false, true, false),
        ("unknown", false, false, false),
    ] {
        let frame = serde_json::json!({
            "schema_version":2,"seq":1,"timestamp_ms":1,
            "event":{"tool_result":{
                "call_id":"call-review","tool_name":"read_file","status":status,
                "artifact_ref":"result.txt","stored_bytes":0,"completeness":"complete",
                "provider_native":native,"review_feedback":feedback,
            }}
        })
        .to_string()
            + "\n";
        let decoded = decode_conversation_envelope(&frame);
        if !valid {
            assert!(decoded.is_err(), "{status} native={native} feedback={feedback}");
            continue;
        }
        let decoded = decoded.expect("explicit local failed or denied feedback");
        let encoded = encode_conversation_frame(&decoded).unwrap();
        let reopened = decode_conversation_envelope(&encoded).unwrap();
        let ConversationEvent::ToolResult(result) = &reopened.event else {
            panic!("tool result")
        };
        assert_eq!(result.status.label(), status);
        assert!(result.review_feedback);
        assert!(!result.provider_native);
        let mut invalid = reopened;
        let ConversationEvent::ToolResult(result) = &mut invalid.event else {
            unreachable!()
        };
        result.provider_native = true;
        assert!(encode_conversation_frame(&invalid).is_err());
    }
}
