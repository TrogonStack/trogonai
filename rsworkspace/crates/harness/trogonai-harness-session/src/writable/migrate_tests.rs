use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode, PrivateDirHandle};
use trogonai_harness_types::config::{EffortName, ReasoningEffort};
use trogonai_harness_types::{ModelId, SessionId};

use crate::durable_state::DurableSessionPreferences;
use crate::event_log_session::write_event_log_session;
use crate::layout::WorkspaceRoot;
use crate::log::NoCrashPoints;
use crate::log_markers::{AUTHORITY_INTENT_FILE, EVENTS_FILE};
use crate::stored_session::SchemaVersion;
use crate::writable::MigrationSource;

use trogonai_harness_images::SnapshotUnavailableError;

use super::*;

const SNAPSHOT: &str = r#"{"schema_version":2,"id":"s1","workspace_root":"/kept","created_at_ms":100,"updated_at_ms":900,"conversation_language":"en","history":[],"history_len":0,"total_input_tokens":7,"total_output_tokens":3}"#;

struct Counting(AtomicU8);

impl Entropy for Counting {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(self.0.fetch_add(1, Ordering::Relaxed));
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
            model: ModelId::new("r-model").expect("a model name"),
            effort: ReasoningEffort::Named(EffortName::new("medium").expect("an effort")),
            fast_mode: false,
        }
    }
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: FixedTimer,
    entropy: Counting,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer,
            entropy: Counting(AtomicU8::new(1)),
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

fn snapshot_dir(bytes: &str) -> Arc<MemoryPrivateDir> {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    dir.put_file(MANIFEST_FILE, bytes.as_bytes().to_vec(), Mode::PRIVATE_FILE);
    dir
}

fn writable(dir: &Arc<MemoryPrivateDir>) -> WritableSessionDir {
    WritableSessionDir::new(
        PrivateStore::new(Arc::clone(dir) as Arc<dyn PrivateDirHandle>),
        SessionId::new("s1").expect("a session id"),
        None,
    )
}

fn request(settings: &Settings) -> MigrationRequest<'_> {
    MigrationRequest {
        workspace_root: WorkspaceRoot::new("/asked-here").expect("an absolute root"),
        preference_source: MigrationPreferenceSource::PreservedWorkspace,
        settings,
        length: SourceLength::AskedForByName,
    }
}

fn migrate(dir: &Arc<MemoryPrivateDir>, harness: &Harness) -> Result<LoadedWritableSession, MigrationError> {
    let mut writable = writable(dir);
    block_on(writable.unpark(harness.clock.as_ref(), &harness.timer, &harness.cancel))
        .expect("the actual session writer lock");
    block_on(migrate_legacy_locked(
        writable,
        request(&Settings),
        &Options::default(),
        std::path::Path::new("/sessions"),
        &NoRepair,
        &harness.host(),
    ))
}

fn names(dir: &Arc<MemoryPrivateDir>) -> Vec<String> {
    let mut names: Vec<String> = block_on(dir.children())
        .expect("the directory answered")
        .into_iter()
        .map(|name| name.as_str().to_owned())
        .collect();
    names.sort();
    names
}

struct NoRepair;

#[async_trait::async_trait(?Send)]
impl SnapshotCapturer for NoRepair {
    async fn capture(
        &self,
        _attachment: &trogonai_harness_types::chat::ImageAttachment,
    ) -> Result<trogonai_harness_types::chat::ImageAttachment, SnapshotUnavailableError> {
        Err(SnapshotUnavailableError)
    }
}

#[test]
fn a_legacy_snapshot_becomes_a_conversation_session() {
    let dir = snapshot_dir(SNAPSHOT);
    let harness = Harness::new();
    let mut writable = writable(&dir);
    assert!(writable.is_parked());
    block_on(writable.unpark(harness.clock.as_ref(), &harness.timer, &harness.cancel))
        .expect("the actual session writer lock");
    assert!(!writable.is_parked());
    let settings = Settings;
    let request = MigrationRequest {
        workspace_root: WorkspaceRoot::new("/projects/trogonai").expect("an absolute root"),
        preference_source: MigrationPreferenceSource::RequestingWorkspace,
        settings: &settings,
        length: SourceLength::OpenedOnItsOwn,
    };
    let loaded = block_on(migrate_legacy_locked(
        writable,
        request,
        &Options {
            crash_points: Arc::new(NoCrashPoints),
            ..Options::default()
        },
        std::path::Path::new("/sessions"),
        &NoRepair,
        &harness.host(),
    ))
    .expect("a conversation import");
    assert_eq!(loaded.state().total_input_tokens, 7);
    assert!(loaded.migration_source().is_some());
}

#[test]
fn a_snapshot_becomes_a_conversation_and_takes_its_old_files_with_it() {
    let dir = snapshot_dir(SNAPSHOT);
    let harness = Harness::new();

    let session = migrate(&dir, &harness).expect("a migration");

    assert_eq!(session.state().total_input_tokens, 7);
    assert_eq!(session.state().workspace_root.as_str(), "/kept");
    assert_eq!(
        session.migration_source(),
        Some(&MigrationSource {
            schema_version: SchemaVersion::V2.number(),
            bytes: SNAPSHOT.len() as u64,
        })
    );
    let left = names(&dir);
    assert!(left.contains(&EVENTS_FILE.to_owned()));
    assert!(
        !left.contains(&LEGACY_MANIFEST_FILE.to_owned()),
        "a conversation that has been published has no use for the snapshot it came from"
    );
    assert!(
        !left.contains(&AUTHORITY_INTENT_FILE.to_owned()),
        "a swap that finished sweeps up the record of it being in flight"
    );
}

#[test]
fn a_directory_that_already_writes_a_log_is_not_migrated_again() {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let harness = Harness::new();
    let state = legacy_to_durable_state(
        parse_stored_session(SNAPSHOT).expect("a snapshot"),
        &WorkspaceRoot::new("/kept").expect("an absolute root"),
        block_on(Settings.for_workspace(&WorkspaceRoot::new("/kept").expect("an absolute root"))),
    );
    block_on(write_event_log_session(
        &PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>),
        &state,
        &harness.entropy,
    ));

    assert!(matches!(migrate(&dir, &harness), Err(MigrationError::AlreadyMigrated)));
}

#[test]
fn a_kept_copy_that_says_something_else_stops_the_migration() {
    let dir = snapshot_dir(SNAPSHOT);
    dir.put_file(
        LEGACY_MANIFEST_FILE,
        b"{\"schema_version\":2}".to_vec(),
        Mode::PRIVATE_FILE,
    );
    let harness = Harness::new();

    assert!(matches!(migrate(&dir, &harness), Err(MigrationError::Invalid(_))));
    assert!(
        !names(&dir).contains(&EVENTS_FILE.to_owned()),
        "nothing is written for a directory that may not be migrated"
    );
}

#[test]
fn a_snapshot_naming_another_session_is_not_this_directorys() {
    let elsewhere = SNAPSHOT.replace("\"id\":\"s1\"", "\"id\":\"s2\"");
    let dir = snapshot_dir(&elsewhere);
    let harness = Harness::new();

    assert!(matches!(migrate(&dir, &harness), Err(MigrationError::Invalid(_))));
}
