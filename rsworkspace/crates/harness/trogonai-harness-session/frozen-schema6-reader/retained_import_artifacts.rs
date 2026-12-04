//! Frozen schema6 admission against retained newer import artifacts.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::private_state::{HostFailure, LeafName, Opened, PrivateFileHandle};
use trogonai_harness_host::{
    CancelToken, Clock, Mode, PrivateDirHandle, PrivateStore, Stat, Timer, Tracer,
};
use trogonai_harness_host_native::private_state::open_private_dir;
use trogonai_harness_images::SnapshotUnavailableError;
use trogonai_harness_session::durable_state::DurableSessionPreferences;
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log_markers::{MANIFEST_FILE, OpenMode};
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::recover_copy::{
    RecoveredReplay, RecoveredSnapshots, RecoverySupport,
};
use trogonai_harness_session::resume::LegacyImageRepair;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::store_types::ResumeOptions;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::{ModelId, SessionId};

const ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

#[derive(Debug)]
struct Settings;
#[async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _: &WorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences::new(ModelId::new("r-model").unwrap())
    }
}
struct NoEffects;
#[async_trait(?Send)]
impl LegacyImageRepair for NoEffects {
    async fn capture(
        &self,
        _: &Path,
        _: &ImageAttachment,
    ) -> Result<ImageAttachment, SnapshotUnavailableError> {
        panic!("R1_OLD_READER_ATTEMPTED_IMAGE_EFFECT")
    }
    async fn discard(&self, _: &str) {
        panic!("R1_OLD_READER_ATTEMPTED_IMAGE_DISCARD")
    }
}
impl RecoveredSnapshots for NoEffects {
    fn copy(&self, _: &Path, _: &ImageAttachment) -> Result<ImageAttachment, SnapshotUnavailableError> {
        panic!("R1_OLD_READER_ATTEMPTED_SNAPSHOT_COPY")
    }
}
#[async_trait]
impl RecoveredReplay for NoEffects {
    async fn reads_through(
        &self,
        _: &mut trogonai_harness_session::child_store::SessionChildCapability,
        _: &trogonai_harness_types::CommandOutputReplayDescriptor,
    ) -> bool {
        panic!("R1_OLD_READER_ATTEMPTED_REPLAY_COPY")
    }
}
struct Host {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: FixedEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}
impl Host {
    fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer: Arc::new(timer),
            entropy: FixedEntropy::zeroed(),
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
    fn wait(&self) -> HeldCommitWait {
        HeldCommitWait {
            within: Duration::from_secs(2),
            clock: self.clock.clone(),
            timer: self.timer.clone(),
            cancel: self.cancel.clone(),
        }
    }
}
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = std::env::var_os("TROGONAI_AGENT_TEST_SCRATCH_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = base.join(format!(
            "trogonai-retained-import-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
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
fn copy_tree(source: &Path, destination: &Path) {
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(destination)
        .unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            copy_tree(&entry.path(), &destination.join(entry.file_name()));
        } else {
            assert!(kind.is_file());
            std::fs::copy(entry.path(), destination.join(entry.file_name())).unwrap();
        }
    }
}
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, Stat)> {
    fn visit(root: &Path, relative: &Path, result: &mut BTreeMap<PathBuf, (Vec<u8>, Stat)>) {
        let dir = open_private_dir(&root.join(relative)).unwrap();
        result.insert(
            relative.join("."),
            (Vec::new(), block_on(dir.stat()).unwrap()),
        );
        for name in block_on(dir.children()).unwrap() {
            let stat = block_on(dir.stat_child(&name)).unwrap().unwrap();
            let path = relative.join(name.as_str());
            if stat.kind == trogonai_harness_host::private_state::FileKind::Directory {
                visit(root, &path, result);
            } else {
                let file = block_on(dir.open_child_file(&name)).unwrap().unwrap();
                result.insert(
                    path,
                    (block_on(file.read_all(4 * 1024 * 1024)).unwrap(), stat),
                );
            }
        }
    }
    let mut result = BTreeMap::new();
    visit(root, Path::new(""), &mut result);
    result
}

#[derive(Clone, Debug)]
struct PermissionCall100 {
    relative: PathBuf,
    native_identity: usize,
    requested: Mode,
    before: Stat,
    after: Stat,
}

struct ObservedDir100 {
    inner: Arc<dyn PrivateDirHandle>,
    relative: PathBuf,
    calls: Arc<Mutex<Vec<PermissionCall100>>>,
}

impl ObservedDir100 {
    fn child(
        &self,
        name: &LeafName,
        inner: Arc<dyn PrivateDirHandle>,
    ) -> Arc<dyn PrivateDirHandle> {
        Arc::new(Self {
            inner,
            relative: self.relative.join(name.as_str()),
            calls: self.calls.clone(),
        })
    }
}

fn native_dir100(mut directory: &dyn PrivateDirHandle) -> &dyn PrivateDirHandle {
    while let Some(observed) = (directory as &dyn std::any::Any).downcast_ref::<ObservedDir100>() {
        directory = observed.inner.as_ref();
    }
    directory
}

#[async_trait]
impl PrivateDirHandle for ObservedDir100 {
    async fn stat(&self) -> Result<Stat, HostFailure> {
        self.inner.stat().await
    }
    async fn stat_child(&self, name: &LeafName) -> Result<Option<Stat>, HostFailure> {
        self.inner.stat_child(name).await
    }
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailure> {
        let before = self.inner.stat().await?;
        self.inner.set_permissions(mode).await?;
        let after = self.inner.stat().await?;
        self.calls.lock().unwrap().push(PermissionCall100 {
            relative: self.relative.clone(),
            native_identity: std::ptr::from_ref(self.inner.as_ref()).cast::<()>() as usize,
            requested: mode,
            before,
            after,
        });
        Ok(())
    }
    async fn sync(&self) -> Result<(), HostFailure> {
        self.inner.sync().await
    }
    async fn open_or_create_child_dir(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Arc<dyn PrivateDirHandle>>, HostFailure> {
        Ok(
            match self.inner.open_or_create_child_dir(name, mode).await? {
                Opened::Created(inner) => Opened::Created(self.child(name, inner)),
                Opened::Existing(inner) => Opened::Existing(self.child(name, inner)),
            },
        )
    }
    async fn open_or_create_child_file(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Box<dyn PrivateFileHandle>>, HostFailure> {
        self.inner.open_or_create_child_file(name, mode).await
    }
    async fn children(&self) -> Result<Vec<LeafName>, HostFailure> {
        self.inner.children().await
    }
    async fn open_child_dir(
        &self,
        name: &LeafName,
    ) -> Result<Option<Arc<dyn PrivateDirHandle>>, HostFailure> {
        Ok(self
            .inner
            .open_child_dir(name)
            .await?
            .map(|inner| self.child(name, inner)))
    }
    async fn open_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailure> {
        self.inner.open_child_file(name).await
    }
    async fn open_existing_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailure> {
        self.inner.open_existing_child_file(name).await
    }
    async fn open_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailure> {
        self.inner.open_linked_child_file(name).await
    }
    async fn open_existing_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailure> {
        self.inner.open_existing_linked_child_file(name).await
    }
    async fn create_temp_child(
        &self,
        base: &LeafName,
        mode: Mode,
    ) -> Result<(LeafName, Box<dyn PrivateFileHandle>), HostFailure> {
        self.inner.create_temp_child(base, mode).await
    }
    async fn rename_child(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailure> {
        self.inner.rename_child(from, to).await
    }
    async fn rename_child_exclusive(
        &self,
        from: &LeafName,
        to: &LeafName,
    ) -> Result<(), HostFailure> {
        self.inner.rename_child_exclusive(from, to).await
    }
    async fn rename_child_into(
        &self,
        from: &LeafName,
        into: &dyn PrivateDirHandle,
        to: &LeafName,
    ) -> Result<(), HostFailure> {
        self.inner
            .rename_child_into(from, native_dir100(into), to)
            .await
    }
    async fn remove_child(&self, name: &LeafName) -> Result<(), HostFailure> {
        self.inner.remove_child(name).await
    }
    async fn remove_child_tree(&self, name: &LeafName) -> Result<(), HostFailure> {
        self.inner.remove_child_tree(name).await
    }
}

fn verify_permission_witness100(
    state: &str,
    operation: &str,
    refused: bool,
    before: &BTreeMap<PathBuf, (Vec<u8>, Stat)>,
    actual: &BTreeMap<PathBuf, (Vec<u8>, Stat)>,
    calls: &[PermissionCall100],
) -> Stat {
    assert_eq!(calls.len(), 1, "W100_EXACT_ONE_NATIVE_PERMISSION_CALL");
    let call = &calls[0];
    assert_eq!(call.relative, Path::new(ID));
    assert_ne!(call.native_identity, 0);
    assert_eq!(call.requested, Mode::PRIVATE_DIR);
    assert_eq!(call.before.mode, Mode::PRIVATE_DIR);
    assert_eq!(call.after.mode, Mode::PRIVATE_DIR);
    assert_eq!(
        call.before.kind,
        trogonai_harness_host::private_state::FileKind::Directory
    );
    assert_eq!(
        call.before,
        before[Path::new(".")].1,
        "W100_EFFECT_BEFORE_NATIVE_CALL"
    );
    let mut only_changed_time = call.before;
    only_changed_time.changed_ns = call.after.changed_ns;
    assert_eq!(
        call.after, only_changed_time,
        "W100_UNEXPECTED_NATIVE_PERMISSION_EFFECT"
    );
    let mut witnessed = before.clone();
    witnessed.get_mut(Path::new(".")).unwrap().1 = call.after;
    assert_eq!(actual, &witnessed, "W100_OTHER_PROTECTED_CHANGE");
    assert!(refused, "W100_RECOVERY_COPY_MUST_REFUSE");
    eprintln!(
        "PERMISSION_WITNESS100 state={state} operation={operation} refused={refused} call={call:?} other_full_entries_equal=true"
    );
    call.after
}

fn refuse_actual_artifacts(states: &[&str]) {
    let artifact_root = PathBuf::from(
        std::env::var_os("TROGONAI_AGENT_IMPORT_ARTIFACT_ROOT")
            .expect("SETUP_REQUIRES_ACTUAL_NEW_WRITER_ARTIFACT_ROOT"),
    );
    for &state in states {
        let artifact = artifact_root.join(state).join(ID);
        let metadata = std::fs::read_to_string(artifact.join(MANIFEST_FILE)).unwrap();
        assert_eq!(
            trogonai_harness_session::decode_session_metadata(&metadata),
            Err(trogonai_harness_session::SessionMetadataError::UnsupportedSchema),
            "SETUP_REQUIRES_FROZEN_SCHEMA6_READER_AND_REQUIREMENT7_ARTIFACT"
        );
        if !state.starts_with("rollback_") {
            let record_path = if state == "after_requirement" {
                "events.v4.tmp"
            } else {
                "events.jsonl"
            };
            let archive = std::fs::read_to_string(artifact.join(record_path)).unwrap();
            assert!(archive.lines().any(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["schema_version"] == 4), "SETUP_ACTUAL_RECORD4_ARTIFACT_REQUIRED");
        } else {
            assert!(
                artifact.join("conversation-import.v7.json").is_file(),
                "SETUP_CORRECTED_ROLLBACK_INTENT_REQUIRED"
            );
        }
        for operation in ["writable", "load", "discovery", "recovery-copy"] {
            let scratch = Scratch::new();
            copy_tree(&artifact, &scratch.0.join(ID));
            let sessions = open_private_dir(&scratch.0).unwrap();
            let source_path = scratch.0.join(ID);
            let mut before = snapshot(&source_path);
            let mut initial_names = block_on(sessions.children()).unwrap();
            initial_names.sort();
            let permission_calls = Arc::new(Mutex::new(Vec::new()));
            let observed_sessions = Arc::new(ObservedDir100 {
                inner: sessions.clone(),
                relative: PathBuf::new(),
                calls: permission_calls.clone(),
            });
            let root = SessionsRoot::over(
                PrivateStore::new(observed_sessions),
                &scratch.0,
                OpenMode::Writable,
            );
            let store = SessionStore::new(
                root,
                WorkspaceRoot::new("/work/repo").unwrap(),
                Arc::new(Settings),
            );
            let host = Host::new();
            let id = SessionId::new(ID).unwrap();
            let refused = match operation {
                "writable" => block_on(store.resume_for_write(
                    &id,
                    &ResumeOptions::default(),
                    &NoEffects,
                    &host.wait(),
                    &host.host(),
                ))
                .is_err(),
                "load" => {
                    block_on(store.load_read_only(&id, &ResumeOptions::default(), &host.host()))
                        .is_err()
                }
                "discovery" => block_on(trogonai_harness_session::listing::scan(
                    &store,
                    trogonai_harness_session::discovery::DiscoveryMode::ReadOnlyList,
                    &host.host(),
                ))
                .summaries
                .iter()
                .all(|summary| summary.id != id),
                "recovery-copy" => block_on(store.recover_session_copy(
                    &id,
                    &trogonai_harness_session::log::Options::default(),
                    &RecoverySupport {
                        snapshots: &NoEffects,
                        replay: &NoEffects,
                    },
                    &host.wait(),
                    &host.host(),
                ))
                .is_err(),
                _ => unreachable!(),
            };
            let calls = permission_calls.lock().unwrap().clone();
            if operation == "recovery-copy" {
                let actual = snapshot(&source_path);
                let post = verify_permission_witness100(
                    state, operation, refused, &before, &actual, &calls,
                );
                before.get_mut(Path::new(".")).unwrap().1 = post;
                let mut names = block_on(sessions.children()).unwrap();
                names.sort();
                assert_eq!(names, initial_names, "W100_COPIED_DESTINATION_CREATED");
            } else {
                assert!(calls.is_empty(), "W100_READ_ADMISSION_CHANGED_PERMISSIONS");
            }
            assert_eq!(
                snapshot(&source_path),
                before,
                "R1_PROTECTED_SOURCE_MUTATED state={state} operation={operation}"
            );
            let mut final_names = block_on(sessions.children()).unwrap();
            final_names.sort();
            assert_eq!(
                final_names, initial_names,
                "R1_OLD_READER_CREATED_COPIED_DESTINATION state={state} operation={operation}"
            );
            assert!(
                refused,
                "R1_OLD_READER_ADMITTED_IMPORT state={state} operation={operation}"
            );
            eprintln!("READER_ACCEPTED100 state={state} operation={operation} refused={refused}");
        }
    }
}

#[test]
fn frozen_schema6_refuses_actual_new_import_artifacts_without_protected_mutation() {
    refuse_actual_artifacts(&[
        "after_requirement",
        "after_record4_rename",
        "failed_backup_cleanup",
    ]);
}

#[test]
fn frozen_schema6_refuses_corrected_failed_rollback_artifacts_without_protected_mutation() {
    refuse_actual_artifacts(&[
        "rollback_remove_failure",
        "rollback_restore_failure",
        "rollback_both_failures",
        "rollback_restored_sync_failure",
    ]);
}

#[test]
fn frozen_schema6_refuses_actual_late_control29_artifacts_without_mutation() {
    refuse_actual_artifacts(&[
        "late_recovery_rename_noimage",
        "late_recovery_sync_noimage",
        "late_recovery_rename_image",
        "late_recovery_sync_image",
        "late_permission_rename_image",
        "late_permission_sync_image",
        "late_phase_notwritten_noimage",
        "late_phase_notwritten_image",
        "committed_visible_noimage",
        "committed_visible_image",
    ]);
}

#[test]
fn frozen_schema6_refuses_control_restore_failure29_artifact_without_mutation() {
    refuse_actual_artifacts(&["rollback_late_control_restore"]);
}
