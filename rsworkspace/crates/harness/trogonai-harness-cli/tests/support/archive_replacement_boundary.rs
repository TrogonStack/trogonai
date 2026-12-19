#![allow(clippy::panic, clippy::unwrap_used)]

use std::any::Any;
use std::future::poll_fn;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Poll, Waker};
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use std::num::{NonZeroU64, NonZeroUsize};
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::{
    CancelToken, HostFailureError, LeafName, Mode, Opened, PrivateDirHandle, PrivateFileHandle, PrivateStore, Stat,
    Tracer,
};
use trogonai_harness_host_native::private_state::{NativePrivateDir, open_private_dir};
use trogonai_harness_session::conversation_storage::load_conversation_state_if_present;
use trogonai_harness_session::conversation_writer::ConversationWriterError;
use trogonai_harness_session::durable::DurableBytes;
use trogonai_harness_session::durable_state::DurableHistory;
use trogonai_harness_session::durable_state::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::durable_state::{
    ProviderAttempts, RecoveryCheckpoint, RecoveryCheckpointDisposition, RecoveryToolState,
};
use trogonai_harness_session::event_log::HistoryTurnCommitted;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::loaded_writable::{
    LoadedWritableError, LoadedWritableSession, SessionUpdate, create_conversation_session,
    open_conversation_writable_session,
};
use trogonai_harness_session::log::WritableSessionDir;
use trogonai_harness_session::log_markers::{EVENTS_FILE, MANIFEST_FILE};
use trogonai_harness_session::session_metadata::CONVERSATION_MIGRATION_TEMP_FILE;
use trogonai_harness_session::turn_authority::TurnAuthority;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::{ModelId, SessionId, UnixMillis};
use trogonai_harness_types::{ModelRecoveryAction, ModelRecoveryCause, ProviderId};

struct ArchiveSequences {
    legacy: u64,
    canonical: u64,
    descriptor: u64,
}

#[derive(Default)]
struct BoundaryState {
    armed: bool,
    renamed: u32,
    entered: u32,
    released: bool,
    failure: Option<HostFailureError>,
    waiter: Option<Waker>,
}

#[derive(Default)]
pub(super) struct Boundary {
    state: Mutex<BoundaryState>,
}

impl Boundary {
    pub(super) fn arm(&self, failure: Option<HostFailureError>) {
        let mut state = self.state.lock().unwrap();
        assert!(!state.armed);
        *state = BoundaryState {
            armed: true,
            failure,
            ..Default::default()
        };
    }

    pub(super) fn observed(&self) -> (u32, u32) {
        let state = self.state.lock().unwrap();
        (state.renamed, state.entered)
    }

    pub(super) fn heal(&self) {
        let waiter = {
            let mut state = self.state.lock().unwrap();
            state.armed = false;
            state.released = true;
            state.failure = None;
            state.waiter.take()
        };
        if let Some(waiter) = waiter {
            waiter.wake();
        }
    }
}

struct BoundaryDir {
    inner: Arc<dyn PrivateDirHandle>,
    boundary: Arc<Boundary>,
}

#[async_trait]
impl PrivateDirHandle for BoundaryDir {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        self.inner.stat().await
    }
    async fn stat_child(&self, name: &LeafName) -> Result<Option<Stat>, HostFailureError> {
        self.inner.stat_child(name).await
    }
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        self.inner.set_permissions(mode).await
    }
    async fn sync(&self) -> Result<(), HostFailureError> {
        let intercept = {
            let mut state = self.boundary.state.lock().unwrap();
            let intercept = state.armed && state.renamed == 1;
            if intercept {
                state.entered += 1;
            }
            intercept
        };
        if intercept {
            poll_fn(|cx| {
                let mut state = self.boundary.state.lock().unwrap();
                if let Some(failure) = state.failure.take() {
                    state.armed = false;
                    return Poll::Ready(Err(failure));
                }
                if state.released {
                    return Poll::Ready(Ok(()));
                }
                state.waiter = Some(cx.waker().clone());
                Poll::Pending
            })
            .await?;
        }
        self.inner.sync().await
    }
    async fn open_or_create_child_dir(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        self.inner.open_or_create_child_dir(name, mode).await
    }
    async fn open_or_create_child_file(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.inner.open_or_create_child_file(name, mode).await
    }
    async fn children(&self) -> Result<Vec<LeafName>, HostFailureError> {
        self.inner.children().await
    }
    async fn open_child_dir(&self, name: &LeafName) -> Result<Option<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        self.inner.open_child_dir(name).await
    }
    async fn open_child_file(&self, name: &LeafName) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.inner.open_child_file(name).await
    }
    async fn open_existing_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.inner.open_existing_child_file(name).await
    }
    async fn open_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.inner.open_linked_child_file(name).await
    }
    async fn open_existing_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.inner.open_existing_linked_child_file(name).await
    }
    async fn create_temp_child(
        &self,
        base: &LeafName,
        mode: Mode,
    ) -> Result<(LeafName, Box<dyn PrivateFileHandle>), HostFailureError> {
        self.inner.create_temp_child(base, mode).await
    }
    async fn rename_child(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        let result = self.inner.rename_child(from, to).await;
        if result.is_ok() && from.as_str() == CONVERSATION_MIGRATION_TEMP_FILE && to.as_str() == EVENTS_FILE {
            let mut state = self.boundary.state.lock().unwrap();
            if state.armed {
                state.renamed += 1;
            }
        }
        result
    }
    async fn rename_child_exclusive(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        self.inner.rename_child_exclusive(from, to).await
    }
    async fn rename_child_into(
        &self,
        from: &LeafName,
        into: &dyn PrivateDirHandle,
        to: &LeafName,
    ) -> Result<(), HostFailureError> {
        let into = (into as &dyn Any)
            .downcast_ref::<Self>()
            .map_or(into, |wrapped| wrapped.inner.as_ref());
        self.inner.rename_child_into(from, into, to).await
    }
    async fn remove_child(&self, name: &LeafName) -> Result<(), HostFailureError> {
        self.inner.remove_child(name).await
    }
    async fn remove_child_tree(&self, name: &LeafName) -> Result<(), HostFailureError> {
        self.inner.remove_child_tree(name).await
    }
}

struct Scratch(PathBuf);
impl Scratch {
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            std_env_access,
            reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
        )
    )]
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = std::env::var_os("TROGONAI_AGENT_TEST_SCRATCH_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = base.join(format!(
            "trogonai-archive-fence-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let result = std::fs::remove_dir_all(&self.0);
        if !std::thread::panicking() {
            result.unwrap();
        }
    }
}

pub(super) struct Fixture {
    pub(super) store: PrivateStore,
    pub(super) boundary: Arc<Boundary>,
    name: SessionId,
    _scratch: Scratch,
}

fn leaf(name: &str) -> LeafName {
    LeafName::new(name).unwrap()
}

pub(super) fn followup() -> SessionUpdate {
    SessionUpdate::HistoryTurnCommitted(HistoryTurnCommitted {
        turn: HistoryTurn::from(AssistantHistoryTurn::new(
            UserTurn::new("after replacement"),
            "durable follow-up",
        )),
        conversation_language: Default::default(),
        total_input_tokens: 50,
        total_output_tokens: 12,
        work_id: None,
    })
}

impl Fixture {
    pub(super) fn new() -> Self {
        let scratch = Scratch::new();
        let inner = open_private_dir(&scratch.0).unwrap();
        assert!((inner.as_ref() as &dyn Any).is::<NativePrivateDir>());
        assert!(block_on(inner.stat()).unwrap().is_private_dir());
        let boundary = Arc::new(Boundary::default());
        let store = PrivateStore::new(Arc::new(BoundaryDir {
            inner,
            boundary: boundary.clone(),
        }));
        Self {
            store,
            boundary,
            name: SessionId::new("archive-platform").unwrap(),
            _scratch: scratch,
        }
    }

    fn locked(&self) -> WritableSessionDir {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        let lock = block_on(self.store.lock(
            &leaf("writer.lock"),
            Duration::ZERO,
            &clock,
            &timer,
            &CancelToken::new(),
        ))
        .unwrap();
        WritableSessionDir::new(self.store.clone(), self.name.clone(), Some(lock))
    }

    pub(super) fn reopen(&self) -> LoadedWritableSession {
        block_on(open_conversation_writable_session(
            self.locked(),
            10,
            &FixedEntropy::zeroed(),
            &Tracer::disabled(),
        ))
        .unwrap()
    }

    pub(super) fn seed(&self) -> LoadedWritableSession {
        let initial = DurableSessionState::new(
            self.name.clone(),
            WorkspaceRoot::new("/workspace").unwrap(),
            UnixMillis::new(0),
            DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap()),
        );
        let mut session = block_on(create_conversation_session(
            self.locked(),
            initial,
            &FixedEntropy::zeroed(),
        ))
        .unwrap();
        let mut first = match followup() {
            SessionUpdate::HistoryTurnCommitted(turn) => turn,
            _ => unreachable!(),
        };
        first.turn = HistoryTurn::from(AssistantHistoryTurn::new(UserTurn::new("seed question"), "seed answer"));
        first.total_input_tokens = 17;
        first.total_output_tokens = 5;
        block_on(session.append_event(SessionUpdate::HistoryTurnCommitted(first), 1, &Tracer::disabled())).unwrap();
        drop(session);
        let session = self.reopen();
        assert_eq!(session.state().history.turns().len(), 1);
        assert_eq!(
            (session.state().total_input_tokens, session.state().total_output_tokens),
            (17, 5)
        );
        assert!(session.state().component_images.is_empty());
        assert!(session.state().recovery_checkpoint.is_none());
        assert!(session.state().reply_usage.is_empty());
        let metadata: serde_json::Value = serde_json::from_slice(&self.bytes(MANIFEST_FILE)).unwrap();
        let canonical = self
            .archive_values()
            .iter()
            .any(|frame| frame.get("canonical_checkpoint").is_some());
        assert_eq!(metadata["schema_version"], if canonical { 7 } else { 6 });
        let expected = self.format_position(
            ArchiveSequences {
                legacy: 3,
                canonical: 4,
                descriptor: 1,
            },
            None,
            1,
            0,
            0,
            &["user", "assistant", "turn_completed"],
        );
        self.assert_commit_position(&session, expected);
        session
    }

    pub(super) fn replacement(&self, session: &LoadedWritableSession) -> DurableSessionState {
        let mut state = session.state().clone();
        state.total_input_tokens = 31;
        state.total_output_tokens = 9;
        state.updated_at = UnixMillis::new(12);
        state
    }

    pub(super) fn load(&self) -> DurableSessionState {
        block_on(load_conversation_state_if_present(&self.store, &self.name))
            .unwrap()
            .unwrap()
    }

    fn bytes(&self, name: &str) -> Vec<u8> {
        let file = block_on(self.store.handle().open_child_file(&leaf(name)))
            .unwrap()
            .unwrap();
        block_on(file.read_all(1024 * 1024)).unwrap()
    }

    pub(super) fn archive(&self) -> Box<dyn PrivateFileHandle> {
        block_on(self.store.handle().open_child_file(&leaf(EVENTS_FILE)))
            .unwrap()
            .unwrap()
    }

    pub(super) fn assert_published(&self, old: &dyn PrivateFileHandle) {
        let old_stat = block_on(old.stat()).unwrap();
        let current = block_on(self.store.handle().stat_child(&leaf(EVENTS_FILE)))
            .unwrap()
            .unwrap();
        assert_ne!(old_stat.inode, 0);
        assert_eq!(old_stat.device, current.device);
        assert_ne!(
            old_stat.inode, current.inode,
            "the native rename replaced the canonical file"
        );
        assert!(
            block_on(self.store.handle().stat_child(&leaf(CONVERSATION_MIGRATION_TEMP_FILE)))
                .unwrap()
                .is_none()
        );
        let state = self.load();
        assert_eq!((state.total_input_tokens, state.total_output_tokens), (31, 9));
        assert_eq!(state.history.turns().len(), 1);
        assert_eq!(
            state.history.turns()[0],
            HistoryTurn::from(AssistantHistoryTurn::new(UserTurn::new("seed question"), "seed answer"))
        );
        assert!(state.reply_usage.is_empty());
    }

    pub(super) fn visible(&self) -> Vec<(Vec<LeafName>, Stat, Vec<u8>)> {
        fn collect(directory: &dyn PrivateDirHandle, prefix: &[LeafName]) -> Vec<(Vec<LeafName>, Stat, Vec<u8>)> {
            let mut names = block_on(directory.children()).unwrap();
            names.sort();
            let mut entries = Vec::new();
            for name in names {
                let stat = block_on(directory.stat_child(&name)).unwrap().unwrap();
                let mut path = prefix.to_vec();
                path.push(name.clone());
                match stat.kind {
                    trogonai_harness_host::private_state::FileKind::File => {
                        let file = block_on(directory.open_child_file(&name)).unwrap().unwrap();
                        entries.push((path, stat, block_on(file.read_all(1024 * 1024)).unwrap()));
                    }
                    trogonai_harness_host::private_state::FileKind::Directory => {
                        let child = block_on(directory.open_child_dir(&name)).unwrap().unwrap();
                        entries.push((path.clone(), stat, Vec::new()));
                        entries.extend(collect(child.as_ref(), &path));
                    }
                    kind => panic!("unexpected fixture entry kind: {kind:?}"),
                }
            }
            entries
        }
        collect(self.store.handle().as_ref(), &[])
    }

    pub(super) fn finish(&self, mut session: LoadedWritableSession, expected_acknowledgement: Option<bool>) {
        let before = self.visible();
        let result = block_on(session.append_event(followup(), 13, &Tracer::disabled()));
        let acknowledged = match result {
            Ok(_) => true,
            Err(error) => {
                assert_eq!(error, refused());
                false
            }
        };
        if !acknowledged {
            assert_eq!(session.require_writable(), Err(refused()));
            assert_eq!(block_on(session.confirm_writer()), Err(refused()));
            assert_eq!(
                block_on(session.append_event(followup(), 14, &Tracer::disabled())),
                Err(refused())
            );
            assert_eq!(
                block_on(session.commit_durable_state_replacement(self.load(), 15)),
                Err(refused())
            );
            assert_eq!(self.visible(), before);
        }
        drop(session);
        let mut reopened = self.reopen();
        if !acknowledged {
            assert_eq!(
                (
                    reopened.state().total_input_tokens,
                    reopened.state().total_output_tokens
                ),
                (31, 9)
            );
            assert_eq!(reopened.state().history.turns().len(), 1);
            block_on(reopened.confirm_writer()).unwrap();
            block_on(reopened.append_event(followup(), 16, &Tracer::disabled())).unwrap();
        }
        assert_followup(&self.load());
        drop(reopened);
        assert_followup(&self.load());
        if let Some(expected) = expected_acknowledgement {
            assert_eq!(
                acknowledged, expected,
                "the retained writer must follow the boundary contract"
            );
        }
    }
}

fn refused() -> LoadedWritableError {
    LoadedWritableError::Writer(ConversationWriterError::SessionCommitFailed)
}

fn assert_followup(state: &DurableSessionState) {
    assert_eq!((state.total_input_tokens, state.total_output_tokens), (50, 12));
    assert_eq!(state.history.turns().len(), 2);
    let SessionUpdate::HistoryTurnCommitted(turn) = followup() else {
        unreachable!()
    };
    assert_eq!(state.history.turns()[1], turn.turn);
    assert!(state.reply_usage.is_empty());
}

fn snapshot_bytes() -> Vec<u8> {
    trogonai_harness_text::base64::decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==",
    )
    .unwrap()
}

fn snapshot_attachment() -> trogonai_harness_types::ImageAttachment {
    let digest = trogonai_harness_types::ContentHash::of(&snapshot_bytes()).to_string();
    trogonai_harness_types::ImageAttachment {
        id: 1,
        path: "never-opened.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: Some(format!("images/image-1-{}.bin", &digest[..16])),
        snapshot_sha256: Some(digest),
    }
}

fn image_seed_turn() -> HistoryTurn {
    let mut user = UserTurn::new("seed question");
    user.images.push(snapshot_attachment());
    HistoryTurn::from(AssistantHistoryTurn::new(user, "seed answer"))
}

fn replacement_turn() -> HistoryTurn {
    HistoryTurn::from(AssistantHistoryTurn::new(
        UserTurn::new("replacement extension"),
        "included before rename",
    ))
}

fn checkpoint(turn_id: u64) -> trogonai_harness_session::durable_state::RecoveryCheckpoint {
    RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(turn_id).unwrap(),
        user: UserTurn::new(format!("pending request {turn_id}")),
        assistant_source: DurableBytes::new(format!("partial response {turn_id}")),
        execution: Default::default(),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::RetryingRequest,
        tool_state: RecoveryToolState::None,
        authority: TurnAuthority::new(ProviderId::Gateway, ModelId::new("rust/fixture1").unwrap()),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::new(NonZeroUsize::new(3).unwrap()),
    }
}

impl Fixture {
    pub(super) fn seed_nonempty(&self) -> LoadedWritableSession {
        let attachment = snapshot_attachment();
        let verified = trogonai_harness_images::VerifiedSnapshot::verify(&attachment, snapshot_bytes()).unwrap();
        assert_eq!(verified.bytes(), snapshot_bytes());
        assert_eq!(verified.media_type(), "image/png");
        let mut initial = DurableSessionState::new(
            self.name.clone(),
            WorkspaceRoot::new("/workspace").unwrap(),
            UnixMillis::new(0),
            DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap()),
        );
        initial.history = DurableHistory::new(vec![image_seed_turn()]);
        initial.total_input_tokens = 17;
        initial.total_output_tokens = 5;
        initial
            .component_images
            .insert(attachment.snapshot_sha256.unwrap(), Some(snapshot_bytes()));
        initial.recovery_checkpoint = Some(checkpoint(7));
        let session = block_on(create_conversation_session(
            self.locked(),
            initial,
            &FixedEntropy::zeroed(),
        ))
        .unwrap();
        drop(session);
        let reopened = self.reopen();
        let loaded = self.load();
        assert_eq!(loaded.history.turns(), &[image_seed_turn()]);
        assert_eq!(loaded.recovery_checkpoint, Some(checkpoint(7)));
        assert_eq!((loaded.total_input_tokens, loaded.total_output_tokens), (17, 5));
        assert!(loaded.reply_usage.is_empty());
        assert_eq!(reopened.state(), &loaded);
        self.assert_native_snapshot(&loaded);
        self.assert_current_control(&loaded, false);
        let expected = self.format_position(
            ArchiveSequences {
                legacy: 4,
                canonical: 6,
                descriptor: 6,
            },
            Some(&checkpoint(7)),
            1,
            2,
            1,
            &["user", "assistant", "turn_completed", "component_publication"],
        );
        assert_eq!(self.archive_seq(), expected);
        self.assert_commit_position(&reopened, expected);
        assert_eq!(self.publication_instance(), 1);
        reopened
    }

    pub(super) fn nonempty_replacement(&self, session: &LoadedWritableSession) -> DurableSessionState {
        let mut state = self.replacement(session);
        state.history.push(replacement_turn());
        state.recovery_checkpoint = Some(checkpoint(8));
        state.validate().unwrap();
        state
    }

    fn archive_values(&self) -> Vec<serde_json::Value> {
        let bytes = self.bytes(EVENTS_FILE);
        std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    pub(super) fn archive_seq(&self) -> u64 {
        let frames = self.archive_values();
        for (index, frame) in frames.iter().enumerate() {
            assert_eq!(frame["seq"].as_u64().unwrap(), u64::try_from(index).unwrap() + 1);
        }
        frames.last().unwrap()["seq"].as_u64().unwrap()
    }

    fn publication_instance(&self) -> u64 {
        self.archive_values()
            .iter()
            .rev()
            .find_map(|frame| frame.get("component_publication"))
            .unwrap()["instance"]
            .as_u64()
            .unwrap()
    }

    fn generation(&self) -> String {
        format!("instance-{}", self.publication_instance())
    }

    fn recovery_sidecar(&self) -> serde_json::Value {
        serde_json::from_slice(&self.bytes(trogonai_harness_session::session_metadata::RECOVERY_CHECKPOINT_FILE))
            .unwrap()
    }

    fn assert_current_control(&self, state: &DurableSessionState, metadata_current: bool) {
        self.assert_current_recovery(state);
        let metadata: serde_json::Value = serde_json::from_slice(&self.bytes(MANIFEST_FILE)).unwrap();
        if metadata_current {
            assert_eq!(
                metadata["component_generation"].as_str(),
                Some(self.generation().as_str())
            );
        } else {
            assert!(metadata.get("component_generation").is_none());
        }
    }

    fn assert_current_recovery(&self, state: &DurableSessionState) {
        let recovery = self.recovery_sidecar();
        assert_eq!(recovery["conversation_seq"].as_u64().unwrap(), self.archive_seq());
        assert_eq!(
            recovery["component_generation"].as_str(),
            Some(self.generation().as_str())
        );
        assert_eq!(self.load().recovery_checkpoint, state.recovery_checkpoint);
    }

    fn assert_native_snapshot(&self, state: &DurableSessionState) {
        let attachment = snapshot_attachment();
        let digest = attachment.snapshot_sha256.as_ref().unwrap();
        assert_eq!(
            state.component_images,
            std::collections::BTreeMap::from([(digest.clone(), Some(snapshot_bytes()))])
        );
        assert_eq!(
            state.history.turns()[0].user().unwrap().images,
            vec![attachment.clone()]
        );
        let dir = block_on(self.store.handle().open_child_dir(&leaf("images")))
            .unwrap()
            .unwrap();
        assert!((dir.as_ref() as &dyn Any).is::<NativePrivateDir>());
        let directory = trogonai_harness_images::SnapshotDirectory::new(dir, "images");
        let loaded =
            block_on(directory.load_verified(&attachment, &trogonai_harness_images::CaptureBudget::unbounded()))
                .unwrap();
        assert_eq!(loaded.bytes(), snapshot_bytes());
        assert_eq!(loaded.media_type(), "image/png");
        assert_eq!(
            trogonai_harness_types::ContentHash::of(loaded.bytes()).to_string(),
            *digest
        );
    }

    pub(super) fn assert_nonempty_published(&self, old: &dyn PrivateFileHandle, controls_current: bool) {
        let old_stat = block_on(old.stat()).unwrap();
        let current = block_on(self.store.handle().stat_child(&leaf(EVENTS_FILE)))
            .unwrap()
            .unwrap();
        assert_ne!(old_stat.inode, 0);
        assert_eq!(old_stat.device, current.device);
        assert_ne!(old_stat.inode, current.inode);
        assert!(
            block_on(self.store.handle().stat_child(&leaf(CONVERSATION_MIGRATION_TEMP_FILE)))
                .unwrap()
                .is_none()
        );
        let expected = self.format_position(
            ArchiveSequences {
                legacy: 7,
                canonical: 9,
                descriptor: 9,
            },
            Some(&checkpoint(8)),
            2,
            2,
            1,
            &[
                "user",
                "assistant",
                "turn_completed",
                "user",
                "assistant",
                "turn_completed",
                "component_publication",
            ],
        );
        assert_eq!(self.archive_seq(), expected);
        assert_eq!(self.publication_instance(), 2);
        let state = self.load();
        assert_eq!(state.history.turns(), &[image_seed_turn(), replacement_turn()]);
        assert_eq!((state.total_input_tokens, state.total_output_tokens), (31, 9));
        assert_eq!(state.recovery_checkpoint, Some(checkpoint(8)));
        assert!(state.reply_usage.is_empty());
        self.assert_native_snapshot(&state);
        if controls_current {
            self.assert_current_control(&state, true);
        } else {
            let recovery = self.recovery_sidecar();
            assert_eq!(
                recovery["conversation_seq"].as_u64(),
                Some(
                    if self
                        .archive_values()
                        .iter()
                        .any(|frame| frame.get("canonical_checkpoint").is_some())
                    {
                        6
                    } else {
                        4
                    }
                )
            );
            assert_eq!(recovery["component_generation"].as_str(), Some("instance-1"));
        }
    }

    pub(super) fn finish_nonempty(&self, mut session: LoadedWritableSession, expected_acknowledgement: Option<bool>) {
        let before = self.visible();
        let metadata_before = self.bytes(MANIFEST_FILE);
        let image_dir = block_on(self.store.handle().open_child_dir(&leaf("images")))
            .unwrap()
            .unwrap();
        let image_names = block_on(image_dir.children()).unwrap();
        let result = block_on(session.append_event(followup(), 13, &Tracer::disabled()));
        let acknowledged = match result {
            Ok(_) => true,
            Err(error) => {
                assert_eq!(error, refused());
                false
            }
        };
        if !acknowledged {
            assert_eq!(session.require_writable(), Err(refused()));
            assert_eq!(block_on(session.confirm_writer()), Err(refused()));
            assert_eq!(
                block_on(session.append_event(followup(), 14, &Tracer::disabled())),
                Err(refused())
            );
            assert_eq!(
                block_on(session.commit_durable_state_replacement(self.load(), 15)),
                Err(refused())
            );
            assert_eq!(self.visible(), before);
            assert_eq!(block_on(image_dir.children()).unwrap(), image_names);
            self.assert_native_snapshot(&self.load());
        }
        drop(session);
        let mut reopened = self.reopen();
        if !acknowledged {
            assert_eq!(reopened.state(), &self.load());
            assert_eq!(reopened.state().recovery_checkpoint, Some(checkpoint(8)));
            assert_eq!(
                reopened.state().history.turns(),
                &[image_seed_turn(), replacement_turn()]
            );
            assert_eq!(
                (
                    reopened.state().total_input_tokens,
                    reopened.state().total_output_tokens
                ),
                (31, 9)
            );
            block_on(reopened.confirm_writer()).unwrap();
            block_on(reopened.append_event(followup(), 16, &Tracer::disabled())).unwrap();
        }
        self.assert_nonempty_followup();
        assert_eq!(self.bytes(MANIFEST_FILE), metadata_before);
        drop(reopened);
        let reopened = self.reopen();
        self.assert_nonempty_followup();
        assert_eq!(self.bytes(MANIFEST_FILE), metadata_before);
        assert_eq!(reopened.state(), &self.load());
        assert!(reopened.state().recovery_checkpoint.is_none());
        drop(reopened);
        if let Some(expected) = expected_acknowledgement {
            assert_eq!(
                acknowledged, expected,
                "the retained writer must follow the boundary contract"
            );
        }
    }

    fn assert_nonempty_followup(&self) {
        let state = self.load();
        assert_eq!(
            (state.total_input_tokens, state.total_output_tokens),
            (50, 12),
            "an acknowledged follow-up must survive public native reopen"
        );
        let SessionUpdate::HistoryTurnCommitted(last) = followup() else {
            unreachable!()
        };
        assert_eq!(
            state.history.turns(),
            &[image_seed_turn(), replacement_turn(), last.turn]
        );
        assert!(state.reply_usage.is_empty());
        assert!(state.recovery_checkpoint.is_none());
        let expected = self.format_position(
            ArchiveSequences {
                legacy: 10,
                canonical: 12,
                descriptor: 9,
            },
            Some(&checkpoint(8)),
            2,
            2,
            1,
            &[
                "user",
                "assistant",
                "turn_completed",
                "user",
                "assistant",
                "turn_completed",
                "component_publication",
                "user",
                "assistant",
                "turn_completed",
            ],
        );
        assert_eq!(self.archive_seq(), expected);
        assert_eq!(self.publication_instance(), 2);
        self.assert_native_snapshot(&state);
        // The follow-up leaves the passed checkpoint on disk, behind the log head.
        assert!(self.recovery_sidecar()["conversation_seq"].as_u64().unwrap() < self.archive_seq());
    }
}

impl Fixture {
    pub(super) fn checkpoint_position(
        &self,
        empty: bool,
        replaced: bool,
        checkpoint: &trogonai_harness_session::durable_state::RecoveryCheckpoint,
    ) -> u64 {
        match (empty, replaced) {
            (true, false) => self.format_position(
                ArchiveSequences {
                    legacy: 0,
                    canonical: 1,
                    descriptor: 1,
                },
                None,
                1,
                0,
                0,
                &[],
            ),
            (false, false) => self.format_position(
                ArchiveSequences {
                    legacy: 3,
                    canonical: 4,
                    descriptor: 1,
                },
                None,
                1,
                0,
                0,
                &["user", "assistant", "turn_completed"],
            ),
            (true, true) => self.format_position(
                ArchiveSequences {
                    legacy: 1,
                    canonical: 3,
                    descriptor: 3,
                },
                Some(checkpoint),
                2,
                0,
                0,
                &["component_publication"],
            ),
            (false, true) => self.format_position(
                ArchiveSequences {
                    legacy: 4,
                    canonical: 6,
                    descriptor: 6,
                },
                Some(checkpoint),
                2,
                0,
                0,
                &["user", "assistant", "turn_completed", "component_publication"],
            ),
        }
    }

    fn format_position(
        &self,
        seqs: ArchiveSequences,
        expected: Option<&trogonai_harness_session::durable_state::RecoveryCheckpoint>,
        instance: u64,
        legacy_publications: usize,
        new_publications: usize,
        ordinary: &[&str],
    ) -> u64 {
        let bytes = self.bytes(EVENTS_FILE);
        let text = std::str::from_utf8(&bytes).unwrap();
        let frames: Vec<serde_json::Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        for (index, line) in text.split_inclusive('\n').enumerate() {
            assert!(line.len() <= 8 * 1024 * 1024);
            let decoded = trogonai_harness_session::conversation_event::decode_conversation_envelope(line).unwrap();
            assert_eq!(decoded.seq, index as u64 + 1);
        }
        let new = frames
            .iter()
            .any(|frame| frame.get("canonical_checkpoint").is_some() || frame["schema_version"] == 4);
        let publication_count = frames
            .iter()
            .filter(|frame| frame.get("component_publication").is_some())
            .count();
        if !new {
            assert_eq!(frames.len() as u64, seqs.legacy);
            assert_eq!(publication_count, legacy_publications);
            assert!(
                frames
                    .iter()
                    .all(|frame| frame["schema_version"].as_u64().unwrap() <= 3)
            );
            // Legacy fixture event inventory differs only by its absent initial/suffix descriptor.
            let legacy_ordinary: Vec<&str> = frames
                .iter()
                .map(|frame| frame["event"].as_object().unwrap().keys().next().unwrap().as_str())
                .collect();
            assert_eq!(legacy_ordinary, ordinary);
            return seqs.legacy;
        }
        assert_eq!(frames.len() as u64, seqs.canonical);
        assert_eq!(publication_count, new_publications);
        let canonical: Vec<&serde_json::Value> = frames
            .iter()
            .filter(|frame| frame.get("canonical_checkpoint").is_some())
            .collect();
        let encoded = expected
            .map(|checkpoint| {
                trogonai_harness_session::durable_state_codec::encode_recovery_checkpoint(checkpoint).unwrap()
            })
            .unwrap_or_default();
        let expected_chunks = encoded.len().div_ceil(1024 * 1024);
        assert_eq!(canonical.len(), expected_chunks + 1);
        let mut reconstructed = Vec::new();
        for (index, frame) in canonical.iter().enumerate() {
            assert_eq!(frame["schema_version"], 4);
            assert_eq!(
                frame["seq"].as_u64(),
                Some(seqs.descriptor - expected_chunks as u64 + index as u64)
            );
            let record = &frame["canonical_checkpoint"];
            assert_eq!(record["instance"].as_u64(), Some(instance));
            assert_eq!(record["total_bytes"].as_u64(), Some(encoded.len() as u64));
            if index < expected_chunks {
                assert_eq!(record["kind"], "chunk");
                assert_eq!(record["index"].as_u64(), Some(index as u64));
                let payload = record["data"].as_str().unwrap();
                let length = (encoded.len() - index * 1024 * 1024).min(1024 * 1024);
                assert_eq!(payload.len(), length.div_ceil(3) * 4);
                let decoded = trogonai_harness_text::base64::decode(payload).unwrap();
                assert_eq!(decoded.len(), length);
                let digest: trogonai_harness_types::ContentHash =
                    serde_json::from_value(record["checksum"].clone()).unwrap();
                assert_eq!(digest, trogonai_harness_types::ContentHash::of(&decoded));
                reconstructed.extend(decoded);
            } else {
                assert_eq!(record["kind"], "descriptor");
                assert_eq!(
                    record["presence"],
                    if expected.is_some() { "present" } else { "absent" }
                );
                assert_eq!(record["chunks"].as_u64(), Some(expected_chunks as u64));
                assert_eq!(
                    record["first_seq"].as_u64(),
                    Some(seqs.descriptor - expected_chunks as u64)
                );
                let digest: trogonai_harness_types::ContentHash =
                    serde_json::from_value(record["checksum"].clone()).unwrap();
                assert_eq!(digest, trogonai_harness_types::ContentHash::of(encoded.as_bytes()));
            }
        }
        assert_eq!(reconstructed, encoded.as_bytes());
        let new_ordinary: Vec<&str> = frames
            .iter()
            .filter(|frame| frame.get("canonical_checkpoint").is_none())
            .map(|frame| frame["event"].as_object().unwrap().keys().next().unwrap().as_str())
            .collect();
        assert_eq!(new_ordinary, ordinary);
        let metadata: serde_json::Value = serde_json::from_slice(&self.bytes(MANIFEST_FILE)).unwrap();
        assert_eq!(metadata["schema_version"], 7);
        seqs.canonical
    }

    pub(super) fn assert_commit_position(&self, session: &LoadedWritableSession, seq: u64) {
        assert_eq!(session.position().through_seq.get(), seq.max(1));
        assert_eq!(
            session.position().through_event_log_bytes.get(),
            self.bytes(EVENTS_FILE).len().max(1) as u64
        );
    }
}
