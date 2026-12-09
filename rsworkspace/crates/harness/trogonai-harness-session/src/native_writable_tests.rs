use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use trogonai_harness_types::execution::{ExecutionMemory, ToolExecutionStep};
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{Clock, Entropy, Mode};
use trogonai_harness_types::ModelId;
use trogonai_harness_types::config::{EffortName, ReasoningEffort};
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::id::SessionId;
use trogonai_harness_types::time::UnixMillis;

use crate::durable_state::{DurableHistory, DurableSessionPreferences};
use crate::event_log::HistoryTurnCommitted;
use crate::layout::WorkspaceRoot;
use crate::log::Options;
use crate::log_markers::OpenMode;
use crate::root::SessionsRoot;
use crate::writable::SessionHost;

use super::*;

struct Counting(AtomicU8);

impl Entropy for Counting {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(self.0.fetch_add(1, Ordering::Relaxed));
    }
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: FixedTimer,
    entropy: Counting,
    cancel: trogonai_harness_host::CancelToken,
    tracer: Arc<trogonai_harness_host::trace::Tracer>,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer,
            entropy: Counting(AtomicU8::new(1)),
            cancel: trogonai_harness_host::CancelToken::new(),
            tracer: Arc::new(trogonai_harness_host::trace::Tracer::disabled()),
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

fn state(id: &str) -> DurableSessionState {
    DurableSessionState::new(
        SessionId::new(id).expect("a static session id"),
        WorkspaceRoot::new("/w").expect("an absolute workspace root"),
        UnixMillis::new(100),
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("r-model").expect("a model name"),
            effort: ReasoningEffort::Named(EffortName::new("medium").expect("an effort level")),
            fast_mode: true,
        },
    )
}

fn root(home: &Arc<MemoryPrivateDir>, mode: OpenMode) -> SessionsRoot {
    block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", mode)).expect("a root under a fresh home")
}

fn answered(question: &str) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new(question),
        "an answer",
    )))
}

/// The session the event log on disk holds, replayed from its first frame.
fn replayed(native: &NativeWritableSession) -> DurableSessionState {
    let NativeWritableSession::EventLog(session) = native else {
        panic!("an event-log session");
    };
    let dir = Arc::clone(session.log().store().handle());
    let file = block_on(crate::log::open_managed_file(
        dir.as_ref(),
        crate::constants::EVENTS_FILE,
        OpenMode::ReadOnly,
    ))
    .expect("the log is there");
    let log = String::from_utf8(block_on(file.read_all(usize::MAX)).expect("the log reads")).expect("the log is text");
    crate::replay::replay_boundary(&log, session.position()).expect("the log replays")
}

fn event_log_session(id: &str, turns: Vec<HistoryTurn>, harness: &Harness) -> NativeWritableSession {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let sessions = root(&home, OpenMode::Writable);
    let mut initial = state(id);
    initial.history = DurableHistory::new(turns);
    let event_log = block_on(sessions.start_writable_session(initial, &Options::default(), &harness.host()))
        .expect("a fresh event-log session");
    NativeWritableSession::from_event_log(event_log)
}

#[test]
fn event_log_compaction_starts_the_model_view_at_the_summary() {
    let harness = Harness::new();
    let mut native = event_log_session("event-log", vec![answered("first"), answered("second")], &harness);

    block_on(native.commit_context_compaction(
        CompactedSummaryHistoryTurn::new("earlier context", 2, 1),
        None,
        None,
        &harness.host(),
    ))
    .expect("a bare summary commits on the event-log format");

    for state in [native.state().clone(), replayed(&native)] {
        assert_eq!(3, state.history.len(), "the summary follows every earlier turn");
        assert!(matches!(
            state.history.context(),
            [HistoryTurn::CompactedSummary(summary)] if summary.summary == "earlier context"
        ));
    }
}

#[test]
fn event_log_compaction_keeps_the_active_prefix_and_the_turns_after_the_cut() {
    let harness = Harness::new();
    let mut native = event_log_session(
        "event-log-prefix",
        vec![answered("first"), answered("second")],
        &harness,
    );

    block_on(native.commit_context_compaction(
        CompactedSummaryHistoryTurn::new("earlier context", 1, 1),
        Some(AssistantHistoryTurn::new(UserTurn::new("third"), "")),
        Some(ContextHistoryCut {
            turns: 1,
            tool_steps: 0,
            steering: 0,
            external_observations: 0,
        }),
        &harness.host(),
    ))
    .expect("a prefix and a cut commit on the event-log format");

    for state in [native.state().clone(), replayed(&native)] {
        assert_eq!(3, state.history.context_start(), "every earlier turn stays on record");
        let questions: Vec<_> = state
            .history
            .context()
            .iter()
            .map(|turn| match turn {
                HistoryTurn::CompactedSummary(summary) => summary.summary.clone(),
                HistoryTurn::Assistant(turn) => turn.user.text.clone(),
                HistoryTurn::Interrupted(_) => "interrupted".to_owned(),
            })
            .collect();
        assert_eq!(vec!["earlier context", "second", "third"], questions);
    }
}

#[test]
fn event_log_compaction_refuses_a_cut_inside_a_turn_it_does_not_have() {
    let harness = Harness::new();
    let mut native = event_log_session("event-log-cut", vec![answered("first")], &harness);

    let error = block_on(native.commit_context_compaction(
        CompactedSummaryHistoryTurn::new("earlier context", 1, 1),
        None,
        Some(ContextHistoryCut {
            turns: 0,
            tool_steps: 1,
            steering: 0,
            external_observations: 0,
        }),
        &harness.host(),
    ))
    .expect_err("a cut past the turn's tool steps is refused");

    assert_eq!(CommitError::InvalidCompactionCut, error);
}

#[test]
fn conversation_compaction_derives_the_first_title_from_an_active_prefix() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let sessions = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let options = Options::default();
    let loaded =
        block_on(sessions.start_conversation_session(state("conversation-compaction"), &options, &harness.host()))
            .expect("a fresh conversation session");
    let mut native = NativeWritableSession::from_conversation(loaded);
    let prefix = AssistantHistoryTurn::new(UserTurn::new("name this session"), "");

    block_on(native.commit_context_compaction(
        CompactedSummaryHistoryTurn::new("Earlier context.", 0, 1),
        Some(prefix),
        Some(ContextHistoryCut {
            turns: 0,
            tool_steps: 0,
            steering: 0,
            external_observations: 0,
        }),
        &harness.host(),
    ))
    .expect("compaction with a prefix commits");

    let title = block_on(
        native
            .into_conversation()
            .expect("still a conversation session")
            .conversation_title(),
    )
    .expect("metadata reads back");
    assert_eq!(Some("name this session".to_owned()), title);
}

fn tool_result_turn(output: &str) -> HistoryTurn {
    let call = ToolCallId::new("call-shell").expect("a call id");
    let tool = ToolName::new("shell").expect("a tool name");
    let mut assistant = AssistantHistoryTurn::new(UserTurn::new("run it"), "ran it");
    assistant.execution = ExecutionMemory {
        tool_steps: vec![ToolExecutionStep::new(
            vec![ToolCall::local(call.clone(), tool.clone(), "{}".to_owned())],
            vec![PersistedToolResult::new(
                call,
                tool,
                PersistedToolStatus::Success,
                output,
            )],
        )],
        ..ExecutionMemory::default()
    };
    HistoryTurn::Assistant(Box::new(assistant))
}

fn committed(turn: HistoryTurn) -> Event {
    Event::HistoryTurnCommitted(HistoryTurnCommitted {
        conversation_language: trogonai_harness_types::config::ConversationLanguage::default(),
        total_input_tokens: 0,
        total_output_tokens: 0,
        work_id: None,
        turn,
    })
}

#[test]
fn a_conversation_tool_turn_commits_once_its_results_are_filed() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let sessions = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let options = Options::default();
    let mut loaded =
        block_on(sessions.start_conversation_session(state("conversation-tool-turn"), &options, &harness.host()))
            .expect("a fresh conversation session");
    block_on(crate::start::attach_loaded_writable_child_capability(
        sessions.display_root(),
        &mut loaded,
    ))
    .expect("a child hold beside the log");
    let mut native = NativeWritableSession::from_conversation(loaded);
    let mut turn = tool_result_turn("TROGONAI_TOOL_OUTPUT");

    let unprepared = block_on(native.append_event(
        committed(turn.clone()),
        UnixMillis::new(110),
        FailedTailDisposition::RollbackBeforeAdapterContinue,
        &options,
        &harness.host(),
    ));
    assert!(
        unprepared.is_err(),
        "the conversation log refuses a result no artifact holds"
    );

    block_on(native.prepare_history_turn_for_commit(&mut turn)).expect("tool results file beside the log");
    let HistoryTurn::Assistant(prepared) = &turn else {
        panic!("still an assistant turn");
    };
    assert!(
        prepared.execution.tool_steps[0].tool_results[0]
            .memory
            .output()
            .handle()
            .is_some()
    );
    block_on(native.append_event(
        committed(turn),
        UnixMillis::new(120),
        FailedTailDisposition::RetryExpectedTail,
        &options,
        &harness.host(),
    ))
    .expect("a prepared tool turn commits");
}

#[test]
fn an_event_log_tool_turn_needs_no_preparation() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let sessions = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let event_log =
        block_on(sessions.start_writable_session(state("event-log-tool-turn"), &Options::default(), &harness.host()))
            .expect("a fresh event-log session");
    let mut native = NativeWritableSession::from_event_log(event_log);
    let mut turn = tool_result_turn("TROGONAI_TOOL_OUTPUT");
    let before = turn.clone();

    block_on(native.prepare_history_turn_for_commit(&mut turn)).expect("the event log keeps results inline");

    assert_eq!(before, turn);
}

#[test]
fn a_conversation_session_this_run_still_writes_confirms_its_writer() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let sessions = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let loaded = block_on(sessions.start_conversation_session(
        state("conversation-confirmed"),
        &Options::default(),
        &harness.host(),
    ))
    .expect("a fresh conversation session");
    let mut native = NativeWritableSession::from_conversation(loaded);

    block_on(native.confirm_writer()).expect("this run still owns the writer");
}

#[test]
fn a_parked_conversation_session_refuses_to_confirm_its_writer() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let sessions = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let loaded = block_on(sessions.start_conversation_session(
        state("conversation-parked"),
        &Options::default(),
        &harness.host(),
    ))
    .expect("a fresh conversation session");
    let mut native = NativeWritableSession::from_conversation(loaded);
    native.log_mut().park();

    let refused = block_on(native.confirm_writer());

    assert!(matches!(refused, Err(LoadedWritableError::WriterParked)));
}

#[test]
fn a_parked_event_log_session_refuses_to_confirm_its_writer() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let sessions = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let event_log =
        block_on(sessions.start_writable_session(state("event-log-parked"), &Options::default(), &harness.host()))
            .expect("a fresh event-log session");
    let mut native = NativeWritableSession::from_event_log(event_log);
    block_on(native.confirm_writer()).expect("an unparked event log confirms");
    native.log_mut().park();

    let refused = block_on(native.confirm_writer());

    assert!(matches!(refused, Err(LoadedWritableError::WriterParked)));
}
