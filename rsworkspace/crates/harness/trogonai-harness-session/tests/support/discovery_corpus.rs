//! A sessions directory shaped like one a person has used for a long time.
//!
//! Every format discovery has to read sits side by side: snapshots written by an
//! older runtime, conversation logs short and long, sessions in the current event
//! log, subagent children that must stay out of sight, sessions renamed before
//! anything was said, and directories that will not read at all. The plan is
//! data, so the same corpus lands in memory for budget checks and on a real
//! disk for timing.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Mode, Timer};
use trogonai_harness_session::DurableSessionPreferences;
use trogonai_harness_session::conversation_event::{
    ConversationAssistant, ConversationEnvelope, ConversationEvent, ConversationTurnCompleted, ConversationUser,
    encode_conversation_frame,
};
use trogonai_harness_session::conversation_frame::CONVERSATION_SCHEMA_VERSION;
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log::Options;
use trogonai_harness_session::log_markers::{EVENTS_FILE, MANIFEST_FILE};
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::session_metadata::{SessionMetadata, TitleOrigin, encode_session_metadata};
use trogonai_harness_session::start::start_writable_session;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::summary_index::{INDEX_FILE, MARKER_FILE};
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::{ModelId, SessionId, UnixMillis};

/// The project a run in this corpus is started in.
pub const HOME_PROJECT: &str = "/projects/w0";

const PROJECTS: [&str; 4] = [HOME_PROJECT, "/projects/w1", "/projects/w2", "/projects/w3"];

const FIRST_UPDATE_MS: i64 = 1_700_000_000_000;

/// How many sessions a corpus holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionCount(pub usize);

/// How many bytes a long conversation log is padded out to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LongLogBytes(pub usize);

/// What one session directory holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    /// A snapshot written by an older trogonai.
    LegacySnapshot,
    /// A conversation log with a few turns in it.
    Conversation,
    /// A conversation log padded out to [`LongLogBytes`].
    LongConversation,
    /// A subagent child that no listing may show.
    ManagedChild,
    /// A session named by hand before anything was said in it.
    RenamedEmpty,
    /// A session in the current event log, started through the store.
    EventLog,
    /// A manifest that does not decode.
    Corrupt,
    /// A manifest that is not a regular file.
    NotAFile,
}

/// One session the corpus will hold.
#[derive(Debug, Clone)]
pub struct PlannedSession {
    pub id: SessionId,
    pub kind: SessionKind,
    pub workspace: WorkspaceRoot,
    pub updated_at: UnixMillis,
}

/// What the corpus leaves where the summary index would be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexState {
    /// No index and no mark.
    Missing,
    /// An index that does not decode.
    Corrupt,
}

/// The sessions a corpus of `count` holds, in a fixed order with fixed names.
///
/// Every seventh session ties the one before it on time, so tie-breaking is
/// exercised on every run.
#[must_use]
pub fn plan(count: SessionCount) -> Vec<PlannedSession> {
    let mut updated = FIRST_UPDATE_MS;
    (0..count.0)
        .map(|index| {
            if index % 7 != 0 {
                updated += 1_000;
            }
            let kind = match index % 32 {
                0 => SessionKind::LongConversation,
                1 | 17 => SessionKind::EventLog,
                3 => SessionKind::ManagedChild,
                5 => SessionKind::RenamedEmpty,
                11 => SessionKind::Corrupt,
                29 => SessionKind::NotAFile,
                value if value % 2 == 0 => SessionKind::LegacySnapshot,
                _ => SessionKind::Conversation,
            };
            PlannedSession {
                id: SessionId::new(format!("s{index:06}")).expect("a session id"),
                kind,
                workspace: WorkspaceRoot::new(PROJECTS[index % PROJECTS.len()]).expect("an absolute root"),
                updated_at: UnixMillis::new(updated),
            }
        })
        .collect()
}

/// The files a session other than an event-log one is written as.
#[must_use]
pub fn files(session: &PlannedSession, long: LongLogBytes) -> Vec<(&'static str, Vec<u8>)> {
    match session.kind {
        SessionKind::LegacySnapshot => vec![(MANIFEST_FILE, snapshot(session).into_bytes())],
        SessionKind::Conversation => conversation(session, false, None, 3, 0),
        SessionKind::LongConversation => conversation(session, false, None, 3, long.0),
        SessionKind::ManagedChild => conversation(session, true, None, 2, 0),
        SessionKind::RenamedEmpty => conversation(session, false, Some("Plans"), 0, 0),
        SessionKind::Corrupt => vec![(MANIFEST_FILE, b"{not a session}".to_vec())],
        SessionKind::EventLog | SessionKind::NotAFile => Vec::new(),
    }
}

fn snapshot(session: &PlannedSession) -> String {
    let turn = r#"{"kind":"assistant","user":{"text":"go","images":[]},"assistant":"ok"}"#;
    format!(
        r#"{{"schema_version":2,"id":"{id}","workspace_root":"{workspace}","created_at_ms":100,"updated_at_ms":{updated},"conversation_language":"en","history_len":1,"history":[{turn}],"total_input_tokens":0,"total_output_tokens":0}}"#,
        id = session.id.as_str(),
        workspace = session.workspace.as_str(),
        updated = session.updated_at.as_millis(),
    )
}

fn conversation(
    session: &PlannedSession,
    child: bool,
    title: Option<&str>,
    turns: usize,
    pad_to: usize,
) -> Vec<(&'static str, Vec<u8>)> {
    let mut metadata = SessionMetadata::new(
        session.id.clone(),
        session.workspace.clone(),
        session.workspace.clone(),
        session.updated_at,
        ModelId::new("corpus/model").expect("a model"),
    );
    metadata.subagent_child = child;
    if let Some(title) = title {
        metadata.title = Some(title.to_owned());
        metadata.title_origin = Some(TitleOrigin::User);
    }
    let mut log = String::new();
    let mut seq = 0u64;
    let mut turn = 0usize;
    let filler = "Reviewed the module and kept its behaviour. ".repeat(24);
    while turn < turns || (turns > 0 && log.len() < pad_to) {
        for event in [
            ConversationEvent::User(ConversationUser {
                text: format!("Look into module {turn}."),
                images: Vec::new(),
                work_id: None,
                message_id: None,
                operations: Vec::new(),
            }),
            ConversationEvent::Assistant(ConversationAssistant {
                text: filler.clone(),
                provider_replay: None,
                standalone_response: true,
            }),
            ConversationEvent::TurnCompleted(ConversationTurnCompleted {
                definition: None,
                files: Vec::new(),
                turn_summary: None,
            }),
        ] {
            seq += 1;
            log.push_str(
                &encode_conversation_frame(&ConversationEnvelope {
                    compatibility_usage_totals: None,
                    schema_version: CONVERSATION_SCHEMA_VERSION,
                    seq,
                    timestamp_ms: session.updated_at.as_millis(),
                    event,
                })
                .expect("a frame"),
            );
        }
        turn += 1;
    }
    vec![
        (
            MANIFEST_FILE,
            encode_session_metadata(&metadata).expect("metadata").into_bytes(),
        ),
        (EVENTS_FILE, log.into_bytes()),
    ]
}

/// Where a corpus is written.
pub trait CorpusTarget {
    /// Writes one session directory holding `files`.
    fn put_session(&self, id: &SessionId, files: &[(&'static str, Vec<u8>)]);
    /// Writes a session whose manifest is not a regular file.
    fn put_not_a_file(&self, id: &SessionId);
    /// Leaves the summary index in `state`.
    fn set_index(&self, state: IndexState);
}

/// A corpus held in memory.
pub struct MemoryCorpus(pub Arc<MemoryPrivateDir>);

impl CorpusTarget for MemoryCorpus {
    fn put_session(&self, id: &SessionId, files: &[(&'static str, Vec<u8>)]) {
        let dir = self.0.put_dir(id.as_str(), Mode::PRIVATE_DIR);
        for (name, bytes) in files {
            dir.put_file(name, bytes.clone(), Mode::PRIVATE_FILE);
        }
    }

    fn put_not_a_file(&self, id: &SessionId) {
        self.0
            .put_dir(id.as_str(), Mode::PRIVATE_DIR)
            .put_socket(MANIFEST_FILE, Mode::PRIVATE_FILE);
    }

    fn set_index(&self, state: IndexState) {
        let names = self.0.names();
        for name in [INDEX_FILE, MARKER_FILE] {
            if names.iter().any(|present| present == name) {
                block_on(trogonai_harness_host::PrivateDirHandle::remove_child(
                    self.0.as_ref(),
                    &trogonai_harness_host::LeafName::new(name).expect("a name"),
                ))
                .expect("removed");
            }
        }
        if state == IndexState::Corrupt {
            self.0
                .put_file(INDEX_FILE, b"{not an index".to_vec(), Mode::PRIVATE_FILE);
        }
    }
}

/// A corpus on a real disk, under a sessions directory the runtime would use.
pub struct DiskCorpus<'a>(pub &'a Path);

impl CorpusTarget for DiskCorpus<'_> {
    fn put_session(&self, id: &SessionId, files: &[(&'static str, Vec<u8>)]) {
        let dir = self.0.join(id.as_str());
        fs::create_dir(&dir).expect("a session directory");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("a private mode");
        for (name, bytes) in files {
            let path = dir.join(name);
            fs::write(&path, bytes).expect("a session file");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("a private mode");
        }
    }

    fn put_not_a_file(&self, id: &SessionId) {
        let dir = self.0.join(id.as_str());
        fs::create_dir(&dir).expect("a session directory");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("a private mode");
        fs::create_dir(dir.join(MANIFEST_FILE)).expect("a directory in the manifest's place");
    }

    fn set_index(&self, state: IndexState) {
        for name in [INDEX_FILE, MARKER_FILE] {
            let _ = fs::remove_file(self.0.join(name));
        }
        if state == IndexState::Corrupt {
            let path = self.0.join(INDEX_FILE);
            fs::write(&path, b"{not an index").expect("an index");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("a private mode");
        }
    }
}

/// Writes every planned session, starting event-log ones through `store`.
pub fn materialize(
    target: &impl CorpusTarget,
    store: &SessionStore,
    harness: &Harness,
    sessions: &[PlannedSession],
    long: LongLogBytes,
) {
    for session in sessions {
        match session.kind {
            SessionKind::EventLog => {
                let started = block_on(start_writable_session(
                    store,
                    DurableSessionState::new(
                        session.id.clone(),
                        session.workspace.clone(),
                        session.updated_at,
                        preferences(),
                    ),
                    &Options::default(),
                    harness.wait(),
                    &harness.host(),
                ))
                .expect("a fresh session");
                drop(started);
            }
            SessionKind::NotAFile => target.put_not_a_file(&session.id),
            _ => target.put_session(&session.id, &files(session, long)),
        }
    }
}

/// The newest session of [`HOME_PROJECT`] a writable resume should offer.
#[must_use]
pub fn expected_writable_latest(sessions: &[PlannedSession]) -> Option<SessionId> {
    sessions
        .iter()
        .filter(|session| {
            session.workspace.as_str() == HOME_PROJECT
                && matches!(
                    session.kind,
                    SessionKind::LegacySnapshot
                        | SessionKind::Conversation
                        | SessionKind::LongConversation
                        | SessionKind::RenamedEmpty
                        | SessionKind::EventLog
                )
        })
        .max_by(|left, right| {
            left.updated_at
                .cmp(&right.updated_at)
                .then_with(|| left.id.as_str().cmp(right.id.as_str()))
        })
        .map(|session| session.id.clone())
}

#[derive(Debug)]
struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        preferences()
    }
}

fn preferences() -> DurableSessionPreferences {
    DurableSessionPreferences {
        provider: None,
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        model: ModelId::new("corpus/model").expect("a model"),
        effort: trogonai_harness_types::config::ReasoningEffort::Auto,
        fast_mode: false,
    }
}

/// A store over `root`, working in [`HOME_PROJECT`].
#[must_use]
pub fn store(root: trogonai_harness_session::root::SessionsRoot) -> SessionStore {
    SessionStore::new(
        root,
        WorkspaceRoot::new(HOME_PROJECT).expect("an absolute root"),
        Arc::new(Settings),
    )
}

/// The clock, timer and tokens a walk runs against.
pub struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: FixedEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    #[must_use]
    pub fn new() -> Self {
        let clock = FixedClock::new();
        Self {
            timer: Arc::new(FixedTimer::on(clock.clone())),
            clock: Arc::new(clock),
            entropy: FixedEntropy::repeating([7]),
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }

    #[must_use]
    pub fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }

    #[must_use]
    pub fn wait(&self) -> HeldCommitWait {
        HeldCommitWait {
            within: Duration::from_millis(2000),
            clock: Arc::clone(&self.clock),
            timer: Arc::clone(&self.timer),
            cancel: self.cancel.clone(),
        }
    }
}
