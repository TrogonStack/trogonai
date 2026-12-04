use super::{
    ChildChat, ChildChatLoadResult, ChildChatLoader, LiveChildOwner, LiveLifecycleEvent, SessionHost, SessionStore,
    project_child_activity,
};
use trogonai_harness_output::tool_activity::{ActivityProjection, Tone};
use trogonai_harness_types::{
    FinishedTool, SessionId, StartedTool, ToolActivityKind, ToolCallId, ToolLifecycleEvent, ToolLifecycleId, ToolName,
    ToolOutcome, ToolOutcomeKind, TurnId, WorkId,
};

use crate::communication::ToolActivityPhase;
use crate::configuration::Configuration;
use crate::execution::presentation::{LivePresentation, LiveToolActivity, LiveToolName, PresentationRevision};
use crate::lifecycle::{Mode, State};
use crate::name::{OperationId, SubagentName};
use crate::ui_projection::{Activity, ChildUnavailable, MAX_ACTIVITY};

use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode as FileMode, Timer};
use trogonai_harness_session::log_markers::{MANIFEST_FILE, OpenMode};
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::{DurableSessionPreferences, INDEX_FILE, SessionIndex, WorkspaceRoot};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ModelId, Profile};

use crate::communication::{DeliveryContent, DeliveryInput, DeliveryPayload, Ledger};
use crate::communication_store;
use crate::control_store::{self, Record};
use crate::notification::{NotificationPolicy, NotificationPolicyInput};

#[derive(Debug, Clone, PartialEq, Eq)]
enum TestEvent {
    Lifecycle(Box<ToolLifecycleEvent>),
    SomethingElse,
}

impl LiveLifecycleEvent for TestEvent {
    fn tool_lifecycle(&self) -> Option<&ToolLifecycleEvent> {
        match self {
            Self::Lifecycle(event) => Some(event),
            Self::SomethingElse => None,
        }
    }
}

fn tool(raw: &str) -> ToolName {
    ToolName::new(raw).expect("the test names a valid tool")
}

fn call(raw: &str) -> ToolLifecycleId {
    ToolLifecycleId::new(TurnId::new(1), ToolCallId::new(raw).expect("a call id"))
}

fn started(name: &str) -> TestEvent {
    TestEvent::Lifecycle(Box::new(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
        id: call("read"),
        presentation_group: None,
        reconciles: None,
        tool_name: tool(name),
        activity_kind: ToolActivityKind::Read,
        arguments_json: None,
        place_after_current_transcript: false,
        resolved_display_target: None,
    })))
}

fn finished(kind: ToolOutcomeKind, summary: &str) -> TestEvent {
    TestEvent::Lifecycle(Box::new(ToolLifecycleEvent::Terminal(FinishedTool {
        id: call("read"),
        outcome: ToolOutcome::new(kind, summary),
        result: None,
        result_memory: None,
        command_artifact_handle: None,
    })))
}

fn live(tools: Vec<LiveToolActivity>, events: Vec<TestEvent>) -> LivePresentation<TestEvent> {
    LivePresentation {
        work_id: WorkId::new("work").expect("the test names valid work"),
        revision: PresentationRevision::default(),
        text: String::new(),
        text_truncated: false,
        tools,
        tools_truncated: false,
        events,
        events_truncated: false,
    }
}

fn reported(name: &str, phase: ToolActivityPhase) -> LiveToolActivity {
    LiveToolActivity {
        tool_name: LiveToolName::truncating(&tool(name)),
        phase,
    }
}

fn chat(state: State) -> ChildChat<TestEvent> {
    ChildChat {
        child_id: SessionId::new("child-chat").expect("the test names a valid session"),
        parent_id: None,
        mode: Mode::Persistent,
        state,
        generation: 1,
        configuration: Configuration::new(SubagentName::new("a child").expect("the test names a valid child")),
        external_busy: false,
        failure_reason: None,
        messages: Vec::new(),
        activity: Vec::new(),
        live: None,
        page: None,
    }
}

fn label_and_tone(projection: &ActivityProjection) -> (&str, Tone) {
    match projection {
        ActivityProjection::TurnThinking { label, tone } => (label.as_str(), *tone),
        ActivityProjection::None | ActivityProjection::ToolSlot { .. } => {
            panic!("the projection says something about the turn")
        }
    }
}

#[test]
fn a_retained_idle_presentation_does_not_make_a_child_look_busy() {
    let mut chat = chat(State::Idle);
    assert!(!chat.busy());

    chat.state = State::Running;
    assert!(chat.busy());

    chat.state = State::Idle;
    chat.external_busy = true;
    assert!(chat.busy());
}

#[test]
fn what_the_surfaces_own_worker_says_wins_over_an_idle_childs_activity() {
    let chat = chat(State::Idle);
    let projection = chat.activity_projection(Some(ActivityProjection::turn_thinking("retrying", Tone::Warning)));
    assert_eq!(label_and_tone(&projection), ("retrying", Tone::Warning));
}

#[test]
fn the_newest_live_lifecycle_event_is_the_one_the_row_reads() {
    let mut chat = chat(State::Running);
    chat.live = Some(live(
        Vec::new(),
        vec![started("read_file"), finished(ToolOutcomeKind::Failed, "read failed")],
    ));
    let projection = chat.activity_projection(None);
    assert_eq!(label_and_tone(&projection), ("read failed", Tone::Danger));
}

#[test]
fn an_event_that_is_not_a_tool_lifecycle_is_read_past_rather_than_drawn() {
    let mut chat = chat(State::Running);
    chat.live = Some(live(Vec::new(), vec![started("read_file"), TestEvent::SomethingElse]));
    let projection = chat.activity_projection(None);
    assert_eq!(label_and_tone(&projection), ("read_file", Tone::Thinking));
}

#[test]
fn a_turn_with_no_lifecycle_events_falls_back_to_the_latest_bounded_tool() {
    let mut chat = chat(State::Running);
    chat.live = Some(live(
        vec![
            reported("read_file", ToolActivityPhase::Started),
            reported("write_file", ToolActivityPhase::Succeeded),
        ],
        Vec::new(),
    ));
    let projection = chat.activity_projection(None);
    assert_eq!(label_and_tone(&projection), ("write_file", Tone::Success));

    chat.state = State::Idle;
    assert_eq!(chat.activity_projection(None), ActivityProjection::None);
}

#[test]
fn a_one_off_child_and_an_archived_one_are_both_past_being_sent_anything() {
    let mut chat = chat(State::Idle);
    assert!(chat.messageable());

    chat.state = State::Archived;
    assert!(!chat.messageable());

    chat.state = State::Idle;
    chat.mode = Mode::OneOff;
    assert!(!chat.messageable());
}

#[test]
fn the_page_a_chat_was_loaded_with_may_only_be_taken_once() {
    let mut chat = chat(State::Idle);
    assert!(chat.take_page().is_none());
    assert!(chat.page.is_none());
}

#[test]
fn a_load_that_did_not_find_the_child_carries_why_rather_than_a_chat() {
    let result: ChildChatLoadResult<TestEvent> = ChildChatLoadResult::Unavailable(ChildUnavailable::NotFound);
    assert_ne!(result, ChildChatLoadResult::StaleCursor);
}

/// What a session an older runtime wrote and nobody has touched since looks like.
fn stored_session(id: &str) -> Vec<u8> {
    format!(
            r#"{{"schema_version":2,"id":"{id}","workspace_root":"/projects/trogonai","created_at_ms":100,"updated_at_ms":900,"conversation_language":"en","history":[],"history_len":0,"total_input_tokens":0,"total_output_tokens":0}}"#
        )
        .into_bytes()
}

struct SameEntropy;

impl Entropy for SameEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
}

#[derive(Debug)]
struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("model-from-settings").expect("a model name"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
        }
    }
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: SameEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer: Arc::new(timer),
            entropy: SameEntropy,
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }
}

/// A home holding one session per name, ready for a store to open over.
async fn store_holding(names: &[&str]) -> SessionStore {
    let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    let sessions = home
        .put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
    for name in names {
        sessions.put_dir(name, FileMode::PRIVATE_DIR).put_file(
            MANIFEST_FILE,
            stored_session(name),
            FileMode::PRIVATE_FILE,
        );
    }
    sessions.put_file(
        INDEX_FILE,
        SessionIndex::new(Vec::new()).encode().into_bytes(),
        FileMode::PRIVATE_FILE,
    );
    let root = SessionsRoot::from_home(home.as_ref(), "/home/ada", OpenMode::Writable)
        .await
        .expect("a root under a fresh home");
    SessionStore::new(root, workspace(), Arc::new(Settings))
}

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/projects/trogonai").expect("an absolute root")
}

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a session id")
}

fn operation(raw: &str) -> OperationId {
    OperationId::new(raw).expect("an operation id")
}

fn child_record(child_id: &str) -> Record {
    Record {
        child_id: session(child_id),
        generation: 0,
        parent_id: Some(session("root-id")),
        mode: Mode::Persistent,
        configuration: Configuration {
            name: SubagentName::new("history child").expect("a subagent name"),
            model: None,
            effort: None,
            permission_mode: PermissionMode::Yolo,
            notifications: NotificationPolicy::validated(NotificationPolicyInput::default())
                .expect("a notification policy"),
            access: crate::configuration::ChildAccess::Full,
            isolation: crate::configuration::ChildIsolation::Shared,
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

async fn store_control(sessions: &SessionStore, record: &Record) {
    let mut capability = sessions
        .open_subagent_control_writable(&record.child_id)
        .await
        .expect("a writable subagent branch");
    control_store::Store::new(&mut capability, record.child_id.clone())
        .save(record)
        .await
        .expect("a saved control record");
}

/// One delivery from `child_id` to `target_id`, numbered so the order it
/// was produced in is readable from the assertion.
fn delivery(index: u64, child_id: &str, target_id: &str, work: Option<&str>) -> DeliveryInput {
    DeliveryInput {
        id: operation(&format!("delivery-{index:02}")),
        source_id: session(child_id),
        target_id: session(target_id),
        work_id: work.map(operation),
        operation_id: None,
        operation_identity_admitted: false,
        timestamp_ms: UnixMillis::new(i64::try_from(index).expect("a small index") + 1),
        payload: DeliveryPayload::Message(DeliveryContent::new(format!("reported {index}")).expect("delivery content")),
    }
}

async fn save_deliveries(sessions: &SessionStore, host: &SessionHost<'_>, child_id: &str, inputs: Vec<DeliveryInput>) {
    let mut ledger = Ledger::new(session(child_id));
    for input in inputs {
        ledger.append_delivery(input).expect("a delivery the ledger accepts");
    }
    let mut capability = sessions
        .open_subagent_control_writable(&session(child_id))
        .await
        .expect("a writable subagent branch");
    let mut store = communication_store::Store::new(&mut capability, session(child_id));
    let lock = store
        .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
        .await
        .expect("the writer lock");
    store.save(&ledger).await.expect("a saved record");
    drop(lock);
}

/// What `project_child_activity` makes of one child's record as it stands.
async fn activity_of(
    sessions: &SessionStore,
    child_id: &str,
    target_id: &str,
    live_work_id: Option<&str>,
) -> Vec<Activity> {
    let mut capability = sessions
        .open_subagent_control_read_only(&session(child_id))
        .await
        .expect("a readable subagent branch");
    project_child_activity(&mut capability, &session(child_id), &session(target_id), live_work_id)
        .await
        .expect("a readable communication record")
}

#[test]
fn a_child_that_has_never_written_a_record_has_reported_nothing() {
    block_on(async {
        let sessions = store_holding(&["child-quiet"]).await;
        assert_eq!(activity_of(&sessions, "child-quiet", "root-id", None).await, Vec::new());
    });
}

#[test]
fn only_what_was_sent_to_this_reader_is_counted_as_activity() {
    block_on(async {
        let harness = Harness::new();
        let sessions = store_holding(&["child-split"]).await;
        save_deliveries(
            &sessions,
            &harness.host(),
            "child-split",
            vec![
                delivery(0, "child-split", "root-id", None),
                delivery(1, "child-split", "someone-else", None),
                delivery(2, "child-split", "root-id", None),
            ],
        )
        .await;

        let mine = activity_of(&sessions, "child-split", "root-id", None).await;
        assert_eq!(
            mine.iter().map(|entry| entry.summary.as_str()).collect::<Vec<_>>(),
            ["reported 0", "reported 2"]
        );
    });
}

#[test]
fn a_child_that_reported_more_than_fits_keeps_the_newest_of_it() {
    block_on(async {
        let harness = Harness::new();
        let sessions = store_holding(&["child-loud"]).await;
        let overflow = u64::try_from(MAX_ACTIVITY).expect("a small bound") + 4;
        save_deliveries(
            &sessions,
            &harness.host(),
            "child-loud",
            (0..overflow)
                .map(|index| delivery(index, "child-loud", "root-id", None))
                .collect(),
        )
        .await;

        let kept = activity_of(&sessions, "child-loud", "root-id", None).await;
        assert_eq!(kept.len(), MAX_ACTIVITY);
        assert_eq!(kept.first().expect("a first entry").summary, "reported 4");
        assert_eq!(
            kept.last().expect("a last entry").summary,
            format!("reported {}", overflow - 1)
        );
    });
}

#[test]
fn work_the_live_presentation_is_already_drawing_is_not_reported_twice() {
    block_on(async {
        let harness = Harness::new();
        let sessions = store_holding(&["child-live"]).await;
        save_deliveries(
            &sessions,
            &harness.host(),
            "child-live",
            vec![
                delivery(0, "child-live", "root-id", Some("work-done")),
                delivery(1, "child-live", "root-id", Some("work-running")),
            ],
        )
        .await;

        let drawn = activity_of(&sessions, "child-live", "root-id", Some("work-running")).await;
        assert_eq!(
            drawn.iter().map(|entry| entry.summary.as_str()).collect::<Vec<_>>(),
            ["reported 0"]
        );
    });
}

#[test]
fn a_child_nobody_ever_created_is_reported_missing_rather_than_empty() {
    block_on(async {
        let harness = Harness::new();
        let sessions = store_holding(&[]).await;
        let loaded: ChildChatLoadResult<TestEvent> = ChildChatLoader::new(&sessions)
            .load(
                &harness.host(),
                &session("root-id"),
                None,
                &session("child-absent"),
                None,
            )
            .await;
        assert_eq!(loaded, ChildChatLoadResult::Unavailable(ChildUnavailable::NotFound));
    });
}

#[test]
fn a_child_with_a_page_but_no_control_record_is_reported_missing() {
    block_on(async {
        let harness = Harness::new();
        let sessions = store_holding(&["child-bare"]).await;
        let loaded: ChildChatLoadResult<TestEvent> = ChildChatLoader::new(&sessions)
            .load(&harness.host(), &session("root-id"), None, &session("child-bare"), None)
            .await;
        assert_eq!(loaded, ChildChatLoadResult::Unavailable(ChildUnavailable::NotFound));
    });
}

#[test]
fn a_loaded_chat_carries_the_record_and_what_the_child_reported() {
    block_on(async {
        let harness = Harness::new();
        let sessions = store_holding(&["child-read"]).await;
        store_control(&sessions, &child_record("child-read")).await;
        save_deliveries(
            &sessions,
            &harness.host(),
            "child-read",
            vec![delivery(0, "child-read", "root-id", None)],
        )
        .await;

        let loaded: ChildChatLoadResult<TestEvent> = ChildChatLoader::new(&sessions)
            .load(&harness.host(), &session("root-id"), None, &session("child-read"), None)
            .await;
        let ChildChatLoadResult::Chat(chat) = loaded else {
            panic!("a child that is there reads back as a chat");
        };
        assert_eq!(chat.child_id, session("child-read"));
        assert_eq!(chat.parent_id, Some(session("root-id")));
        assert_eq!(chat.state, State::Idle);
        assert!(!chat.external_busy);
        assert!(chat.live.is_none());
        assert_eq!(
            chat.activity
                .iter()
                .map(|entry| entry.summary.as_str())
                .collect::<Vec<_>>(),
            ["reported 0"]
        );
        assert!(chat.page.is_some());
    });
}

#[test]
fn without_an_owner_a_running_child_reads_as_what_is_written_down() {
    block_on(async {
        let harness = Harness::new();
        let sessions = store_holding(&["child-owned"]).await;
        store_control(&sessions, &child_record("child-owned")).await;

        let loaded: ChildChatLoadResult<TestEvent> = ChildChatLoader::new(&sessions)
            .load(
                &harness.host(),
                &session("root-id"),
                Some(&BusyOwner),
                &session("child-owned"),
                None,
            )
            .await;
        let ChildChatLoadResult::Chat(busy) = loaded else {
            panic!("a child that is there reads back as a chat");
        };
        assert!(busy.external_busy, "the owner is what knows this");

        let unowned: ChildChatLoadResult<TestEvent> = ChildChatLoader::new(&sessions)
            .load(
                &harness.host(),
                &session("root-id"),
                None,
                &session("child-owned"),
                None,
            )
            .await;
        let ChildChatLoadResult::Chat(written) = unowned else {
            panic!("a child that is there reads back as a chat");
        };
        assert!(
            !written.external_busy,
            "nothing written down says a child is busy elsewhere"
        );
    });
}

/// An owner holding every child busy with nothing to show.
struct BusyOwner;

impl LiveChildOwner<TestEvent> for BusyOwner {
    fn external_busy(&self, _child_id: &SessionId) -> bool {
        true
    }

    fn live_presentation(&self, _child_id: &SessionId) -> Option<LivePresentation<TestEvent>> {
        None
    }
}
