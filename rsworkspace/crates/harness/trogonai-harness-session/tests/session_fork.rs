//! A fork holds the turns before the chosen prompt, leaves its source alone,
//! and can be resumed like any other session.
#![allow(clippy::expect_used)]

#[path = "support/event_log_session.rs"]
mod event_log_session;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use event_log_session::write_event_log_session;
use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::LeafName;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode, Timer};
use trogonai_harness_images::SnapshotUnavailableError;
use trogonai_harness_session::durable_state::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::event_log::{Event, HistoryTurnCommitted};
use trogonai_harness_session::fork::{ForkTurn, SessionForkError};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log::{FailedTailDisposition, Options};
use trogonai_harness_session::log_markers::{EVENTS_FILE, MANIFEST_FILE, OpenMode};
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::native_writable::NativeWritableSession;
use trogonai_harness_session::recover_copy::{RecoveredReplay, RecoveredSnapshots, RecoverySupport};
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::session_metadata::decode_session_metadata;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::{
    CommandOutputReplayDescriptor, ContentHash, ModelId, OperationId, Profile, SessionId, TurnOperation, UnixMillis,
};

struct Sequence(AtomicU8);

impl Entropy for Sequence {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(self.0.fetch_add(1, Ordering::Relaxed));
    }
}

#[derive(Debug)]
struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        preferences()
    }
}

struct NoSnapshots;

impl RecoveredSnapshots for NoSnapshots {
    fn copy(
        &self,
        _images_dir: &Path,
        _attachment: &ImageAttachment,
    ) -> Result<ImageAttachment, SnapshotUnavailableError> {
        Err(SnapshotUnavailableError)
    }
}

struct NoReplay;

#[async_trait::async_trait]
impl RecoveredReplay for NoReplay {
    async fn reads_through(
        &self,
        _target: &mut trogonai_harness_session::child_store::SessionChildCapability,
        _descriptor: &CommandOutputReplayDescriptor,
    ) -> bool {
        false
    }
}

fn preferences() -> DurableSessionPreferences {
    DurableSessionPreferences {
        provider: None,
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        model: ModelId::new("r-model").expect("model"),
        effort: trogonai_harness_types::ReasoningEffort::Auto,
        fast_mode: false,
    }
}

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/work").expect("workspace")
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: Sequence,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        Self {
            timer: Arc::new(FixedTimer::on(clock.clone())),
            clock: Arc::new(clock),
            entropy: Sequence(AtomicU8::new(1)),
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

struct Conversation {
    home: Arc<MemoryPrivateDir>,
    store: SessionStore,
    native: NativeWritableSession,
    id: SessionId,
}

fn root(home: &Arc<MemoryPrivateDir>) -> SessionsRoot {
    block_on(SessionsRoot::from_home(home.as_ref(), "/home/test", OpenMode::Writable)).expect("sessions root")
}

impl Conversation {
    fn new(harness: &Harness, prompts: &[&str]) -> Self {
        Self::build(harness, prompts, None)
    }

    fn titled(harness: &Harness, prompts: &[&str], title: &str) -> Self {
        Self::build(harness, prompts, Some(title))
    }

    fn build(harness: &Harness, prompts: &[&str], title: Option<&str>) -> Self {
        let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        let writer_root = root(&home);
        let id = SessionId::new("fork-source").expect("session id");
        let state = DurableSessionState::new(id.clone(), workspace(), UnixMillis::new(100), preferences());
        let mut loaded = block_on(writer_root.start_conversation_session(state, &Options::default(), &harness.host()))
            .expect("native conversation");
        block_on(
            trogonai_harness_session::start::attach_loaded_writable_child_capability(
                writer_root.display_root(),
                &mut loaded,
            ),
        )
        .expect("managed child capability");
        if let Some(title) = title {
            block_on(loaded.rename_conversation(title)).expect("title");
        }
        let native = NativeWritableSession::from_conversation(loaded);
        let mut conversation = Self {
            store: SessionStore::new(root(&home), workspace(), Arc::new(Settings)),
            native,
            home,
            id,
        };
        for prompt in prompts {
            conversation.append(prompt, harness);
        }
        conversation
    }

    fn log(&self, id: &SessionId) -> Vec<u8> {
        self.home
            .dir(Profile::DIR_NAME)
            .expect("profile")
            .dir(Profile::SESSIONS_DIR)
            .expect("sessions")
            .dir(id.as_str())
            .expect("session")
            .read(EVENTS_FILE)
            .expect("events")
    }

    fn append(&mut self, prompt: &str, harness: &Harness) {
        self.append_turn(prompt, None, harness);
    }

    fn append_turn(&mut self, prompt: &str, definition: Option<ContentHash>, harness: &Harness) {
        let mut user = UserTurn::new(prompt);
        user.operations.push(TurnOperation {
            id: OperationId::new(prompt).expect("an operation id"),
            fingerprint: ContentHash::of(prompt.as_bytes()),
            answer: None,
        });
        let mut answered = AssistantHistoryTurn::new(user, format!("answer to {prompt}"));
        answered.definition = definition;
        let turn = HistoryTurn::Assistant(Box::new(answered));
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

    fn fork(&self, source: &SessionId, turn: u64, harness: &Harness) -> Result<SessionId, SessionForkError> {
        let support = RecoverySupport {
            snapshots: &NoSnapshots,
            replay: &NoReplay,
        };
        block_on(self.store.fork_session_before_turn(
            source,
            ForkTurn::new(turn).expect("a prompt position"),
            &Options::default(),
            &support,
            &harness.host(),
        ))
        .map(|fork| fork.forked_session_id)
    }

    fn manifest(&self, id: &SessionId) -> Vec<u8> {
        self.home
            .dir(Profile::DIR_NAME)
            .expect("profile")
            .dir(Profile::SESSIONS_DIR)
            .expect("sessions")
            .dir(id.as_str())
            .expect("session")
            .read(MANIFEST_FILE)
            .expect("manifest")
    }

    fn title_of(&self, id: &SessionId) -> Option<String> {
        let manifest = self.manifest(id);
        decode_session_metadata(std::str::from_utf8(&manifest).expect("utf8"))
            .expect("metadata")
            .title
    }

    fn users_of(&self, id: &SessionId, harness: &Harness) -> Vec<UserTurn> {
        let resumed = block_on(self.store.root().resume_conversation_for_write(
            id,
            &Options::default(),
            &harness.host(),
        ))
        .expect("the session resumes");
        resumed
            .state()
            .history
            .turns()
            .iter()
            .filter_map(|turn| turn.user().cloned())
            .collect()
    }

    fn prompts_of(&self, id: &SessionId, harness: &Harness) -> Vec<String> {
        self.users_of(id, harness).into_iter().map(|user| user.text).collect()
    }
}

const PROMPTS: [&str; 3] = ["alpha", "bravo", "charlie"];

#[test]
fn every_prompt_of_a_session_is_a_place_to_fork() {
    let harness = Harness::new();
    let conversation = Conversation::new(&harness, &PROMPTS);
    let points = block_on(conversation.store.fork_points(&conversation.id, &harness.host())).expect("fork points");
    let listed: Vec<(u64, &str)> = points
        .iter()
        .map(|point| (point.turn().get(), point.prompt()))
        .collect();
    assert_eq!(listed, vec![(1, "alpha"), (2, "bravo"), (3, "charlie")]);
}

#[test]
fn a_fork_holds_only_the_turns_before_the_chosen_prompt_and_leaves_its_source_alone() {
    let harness = Harness::new();
    let conversation = Conversation::new(&harness, &PROMPTS);
    let source_before = conversation.log(&conversation.id);

    let forked = conversation
        .fork(&conversation.id, 3, &harness)
        .expect("a fork before the third prompt");

    assert_ne!(forked, conversation.id);
    assert_eq!(conversation.log(&conversation.id), source_before);
    assert_eq!(conversation.prompts_of(&forked, &harness), vec!["alpha", "bravo"]);
}

#[test]
fn a_fork_does_not_answer_the_prompts_a_client_named_in_its_source() {
    let harness = Harness::new();
    let conversation = Conversation::new(&harness, &PROMPTS);
    let forked = conversation
        .fork(&conversation.id, 3, &harness)
        .expect("a fork before the third prompt");
    let source = String::from_utf8(conversation.log(&conversation.id)).expect("utf8");
    assert!(source.contains("\"operations\""), "the source keeps its own: {source}");
    let users = conversation.users_of(&forked, &harness);
    assert!(users.iter().all(|user| user.operations.is_empty()), "{users:?}");
}

#[test]
fn a_fork_before_the_first_prompt_is_an_empty_session() {
    let harness = Harness::new();
    let conversation = Conversation::new(&harness, &PROMPTS);
    let forked = conversation
        .fork(&conversation.id, 1, &harness)
        .expect("a fork before the first prompt");
    assert!(conversation.prompts_of(&forked, &harness).is_empty());
}

#[test]
fn a_fork_can_be_forked_again() {
    let harness = Harness::new();
    let conversation = Conversation::new(&harness, &PROMPTS);
    let first = conversation.fork(&conversation.id, 3, &harness).expect("first fork");
    let second = conversation.fork(&first, 2, &harness).expect("second fork");
    assert_eq!(conversation.prompts_of(&second, &harness), vec!["alpha"]);
    assert_eq!(conversation.prompts_of(&first, &harness), vec!["alpha", "bravo"]);
}

#[test]
fn a_fork_of_turns_that_name_their_agent_definition_can_be_forked_again() {
    let harness = Harness::new();
    let mut conversation = Conversation::new(&harness, &[]);
    for prompt in PROMPTS {
        conversation.append_turn(prompt, Some(ContentHash::of(b"the shipped definition")), &harness);
    }
    let first = conversation.fork(&conversation.id, 3, &harness).expect("first fork");
    let second = conversation.fork(&first, 2, &harness).expect("second fork");
    assert_eq!(conversation.prompts_of(&second, &harness), vec!["alpha"]);
}

#[test]
fn a_prompt_the_session_never_had_is_refused() {
    let harness = Harness::new();
    let conversation = Conversation::new(&harness, &PROMPTS);
    let refused = conversation.fork(&conversation.id, 4, &harness);
    assert!(matches!(
        refused,
        Err(SessionForkError::NoSuchPrompt(turn)) if turn.get() == 4
    ));
    assert_eq!(ForkTurn::new(0), None);
}

#[test]
fn a_session_stored_as_an_event_log_forks_the_same_way() {
    let harness = Harness::new();
    let conversation = Conversation::new(&harness, &PROMPTS);
    let mut state = block_on(conversation.store.load_read_only(
        &conversation.id,
        &trogonai_harness_session::store_types::ResumeOptions::default(),
        &harness.host(),
    ))
    .expect("the source reads");
    state.id = SessionId::new("older-source").expect("session id");
    let sessions = root(&conversation.home);
    block_on(async {
        let directory = sessions
            .require_writable()
            .expect("a writable root")
            .child(&LeafName::from_static("older-source"))
            .await
            .expect("a session directory");
        write_event_log_session(&directory, &state, &harness.entropy).await;
    });
    let source_before = conversation.log(&state.id);

    let forked = conversation
        .fork(&state.id, 2, &harness)
        .expect("a fork before the second prompt");

    assert_eq!(conversation.log(&state.id), source_before);
    assert_eq!(conversation.prompts_of(&forked, &harness), vec!["alpha"]);
}

#[test]
fn a_fork_is_written_in_the_conversation_format_and_opens() {
    let harness = Harness::new();
    let conversation = Conversation::new(&harness, &PROMPTS);

    let forked = conversation
        .fork(&conversation.id, 3, &harness)
        .expect("a fork before the third prompt");

    // Read before anything resumes the fork, which would convert an older format.
    let manifest = conversation.manifest(&forked);
    let metadata = decode_session_metadata(std::str::from_utf8(&manifest).expect("utf8"))
        .expect("a fork is written in the conversation format");
    assert_eq!(metadata.id, forked);
    assert_eq!(conversation.prompts_of(&forked, &harness), vec!["alpha", "bravo"]);
}

#[test]
fn a_fork_is_titled_after_its_source_marked_once_as_a_fork() {
    let harness = Harness::new();
    let conversation = Conversation::titled(&harness, &PROMPTS, "Plan");

    let first = conversation.fork(&conversation.id, 3, &harness).expect("first fork");
    assert_eq!(conversation.title_of(&first).as_deref(), Some("Plan (fork)"));
    assert_eq!(conversation.title_of(&conversation.id).as_deref(), Some("Plan"));

    let second = conversation.fork(&first, 2, &harness).expect("second fork");
    assert_eq!(conversation.title_of(&second).as_deref(), Some("Plan (fork)"));
}

#[test]
fn a_fork_of_an_untitled_session_is_titled_after_its_first_prompt() {
    let harness = Harness::new();
    let conversation = Conversation::new(&harness, &PROMPTS);
    let forked = conversation.fork(&conversation.id, 2, &harness).expect("fork");
    assert_eq!(conversation.title_of(&forked).as_deref(), Some("alpha (fork)"));
}
