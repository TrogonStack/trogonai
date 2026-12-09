//! An interrupted import must preserve authority and allow a verified public retry.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::any::Any;
use std::collections::BTreeMap;
use std::future::{Future, poll_fn};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Poll, Waker};
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use std::num::NonZeroU64;
use std::os::unix::fs::PermissionsExt;
use trogonai_harness_host::Environment as _;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::{
    CancelToken, HostFailureError, LeafName, Mode, Opened, PrivateDirHandle, PrivateFileHandle, PrivateStore, Stat,
    Tracer,
};
use trogonai_harness_host_native::ProcessEnvironment;
use trogonai_harness_host_native::private_state::{NativePrivateDir, open_private_dir};
use trogonai_harness_session::conversation_storage::{
    ConversationStorageError, import_legacy_snapshot_state, load_conversation_state_if_present,
    recover_interrupted_legacy_import,
};
use trogonai_harness_session::event_log::EventIdentifier;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log::{MarkerError, WritableSessionDir};
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::log_markers::{AuthorityIntent, AuthorityKind};
use trogonai_harness_session::log_markers::{EVENTS_FILE, MANIFEST_FILE, SESSION_LOCK_FILE};
use trogonai_harness_session::migration::load_schema_v3_read_only;
use trogonai_harness_session::replay::CommitPosition;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::session_metadata::CONVERSATION_MIGRATION_TEMP_FILE;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_types::SessionId;

const ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const INTENT: &str = "conversation-import.v7.json";
const BACKUP: &str = "events.import-v7.backup";
const OLD_BACKUP: &str = "events.v3.backup";
const OLD_EVENTS: &str = include_str!("fixtures/event_log_v3/events.jsonl");
const OLD_METADATA: &str = include_str!("fixtures/event_log_v3/session.json");
const FIXTURE_FILES: &[(&str, &str)] = &[
    (EVENTS_FILE, OLD_EVENTS),
    (MANIFEST_FILE, OLD_METADATA),
    ("authority.json", include_str!("fixtures/event_log_v3/authority.json")),
    ("checkpoint.json", include_str!("fixtures/event_log_v3/checkpoint.json")),
    (
        "commit.00000000000000000000000000000000.json",
        include_str!("fixtures/event_log_v3/commit.00000000000000000000000000000000.json"),
    ),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cut {
    Requirement,
    Rename,
    Cleanup,
    RecoveryRename,
    RecoverySynced,
    PermissionRename,
    PermissionSynced,
    CommittedRename,
    CommittedSynced,
    PreimageRename,
    None,
}
#[derive(Clone, Copy)]
struct Faults {
    cut: Cut,
    pause: bool,
    remove: bool,
    restore: bool,
}
impl Faults {
    fn paused(cut: Cut) -> Self {
        Self {
            cut,
            pause: true,
            remove: false,
            restore: false,
        }
    }
    fn rollback(remove: bool, restore: bool) -> Self {
        Self {
            cut: Cut::Rename,
            pause: false,
            remove,
            restore,
        }
    }
}
struct Observations {
    faults: Faults,
    requirement_pending: bool,
    requirement_synced: bool,
    renamed: bool,
    hit: u32,
    remove_attempts: u32,
    restore_attempts: u32,
    cleanup_attempts: u32,
    downgrade_attempts: u32,
    waiter: Option<Waker>,
    mutation_pause_at: Option<u32>,
    mutations: u32,
    restored: bool,
    fail_restored_sync: bool,
    tagged_recovery: u32,
    tagged_permissions: u32,
    late_sync: Option<Cut>,
    fail_late_metadata: bool,
    fail_phase_notwritten: bool,
    late_failure_fired: bool,
    phase_visible: bool,
    fail_control_restore: Option<&'static str>,
    file46: Option<FileFault46>,
    remove_pause46: bool,
    remove_hit46: u32,
    intent_fault46: Option<IntentFault46>,
    fail_recovery_sync57: bool,
    recovery_sync_hits57: u32,
    source_swap130: bool,
    source_swap_hit130: u32,
    observe_permissions69: bool,
    permissions69: Vec<(Mode, Stat, Stat)>,
    first_effect128: Option<FirstEffectCut128>,
}
impl Observations {
    fn new(faults: Faults) -> Self {
        Self {
            faults,
            requirement_pending: false,
            requirement_synced: false,
            renamed: false,
            hit: 0,
            remove_attempts: 0,
            restore_attempts: 0,
            cleanup_attempts: 0,
            downgrade_attempts: 0,
            waiter: None,
            mutation_pause_at: None,
            mutations: 0,
            restored: false,
            fail_restored_sync: false,
            tagged_recovery: 0,
            tagged_permissions: 0,
            late_sync: None,
            fail_late_metadata: false,
            fail_phase_notwritten: false,
            late_failure_fired: false,
            phase_visible: false,
            fail_control_restore: None,
            file46: None,
            remove_pause46: false,
            remove_hit46: 0,
            intent_fault46: None,
            fail_recovery_sync57: false,
            recovery_sync_hits57: 0,
            source_swap130: false,
            source_swap_hit130: 0,
            observe_permissions69: false,
            permissions69: Vec::new(),
            first_effect128: None,
        }
    }
}
struct FaultDir {
    inner: Arc<dyn PrivateDirHandle>,
    seen: Arc<Mutex<Observations>>,
}
fn leaf(name: &str) -> LeafName {
    LeafName::new(name).unwrap()
}
fn primary() -> HostFailureError {
    HostFailureError::Other("import-postrename-primary".into())
}
impl FaultDir {
    async fn late_boundary29(&self, cut: Cut) -> Result<(), HostFailureError> {
        let stop = {
            let mut seen = self.seen.lock().unwrap();
            if seen.faults.cut == cut && seen.hit == 0 {
                seen.hit += 1;
                true
            } else {
                false
            }
        };
        if stop {
            poll_fn(|cx| {
                let mut seen = self.seen.lock().unwrap();
                if seen.faults.cut == Cut::None {
                    return Poll::Ready(Ok(()));
                }
                if !seen.faults.pause {
                    return Poll::Ready(Err(primary()));
                }
                seen.waiter = Some(cx.waker().clone());
                Poll::Pending
            })
            .await?;
        }
        Ok(())
    }
    async fn mutation_boundary(&self) {
        let stop = {
            let mut seen = self.seen.lock().unwrap();
            seen.mutations += 1;
            seen.mutation_pause_at == Some(seen.mutations)
        };
        if stop {
            poll_fn(|cx| {
                self.seen.lock().unwrap().waiter = Some(cx.waker().clone());
                Poll::<()>::Pending
            })
            .await;
        }
    }
}

#[async_trait]
impl PrivateDirHandle for FaultDir {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        self.inner.stat().await
    }
    async fn stat_child(&self, name: &LeafName) -> Result<Option<Stat>, HostFailureError> {
        self.inner.stat_child(name).await
    }
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        if !self.seen.lock().unwrap().observe_permissions69 {
            return self.inner.set_permissions(mode).await;
        }
        let before = self.inner.stat().await?;
        self.inner.set_permissions(mode).await?;
        let after = self.inner.stat().await?;
        self.seen.lock().unwrap().permissions69.push((mode, before, after));
        Ok(())
    }
    async fn sync(&self) -> Result<(), HostFailureError> {
        let fail_recovery = {
            let mut seen = self.seen.lock().unwrap();
            let primary_seen = seen.late_failure_fired
                || seen.intent_fault46.as_ref().is_some_and(|fault| fault.hit > 0)
                || seen.file46.as_ref().is_some_and(|fault| fault.fail && fault.hit > 0);
            if seen.fail_recovery_sync57 && primary_seen {
                seen.recovery_sync_hits57 += 1;
                true
            } else {
                false
            }
        };
        if fail_recovery {
            return Err(HostFailureError::Other("import57-recovery-sync-secondary".into()));
        }
        let fail_restored = {
            let seen = self.seen.lock().unwrap();
            seen.restored && seen.fail_restored_sync
        };
        if fail_restored {
            return Err(HostFailureError::Other("import-restored-sync-secondary".into()));
        }
        let requirement = {
            let mut seen = self.seen.lock().unwrap();
            std::mem::take(&mut seen.requirement_pending)
        };
        if requirement {
            self.inner.sync().await?;
            self.seen.lock().unwrap().requirement_synced = true;
        }
        let intercept = {
            let mut seen = self.seen.lock().unwrap();
            let active = seen.hit == 0
                && ((seen.faults.cut == Cut::Requirement && requirement)
                    || (seen.faults.cut == Cut::Rename && seen.renamed));
            if active {
                seen.hit += 1;
            }
            active
        };
        if intercept {
            poll_fn(|cx| {
                let mut seen = self.seen.lock().unwrap();
                if seen.faults.cut == Cut::None {
                    return Poll::Ready(Ok(()));
                }
                if !seen.faults.pause {
                    return Poll::Ready(Err(primary()));
                }
                seen.waiter = Some(cx.waker().clone());
                Poll::Pending
            })
            .await?;
        }
        if !requirement {
            self.inner.sync().await?;
        }
        self.first_effect_boundary128().await?;
        let late = self.seen.lock().unwrap().late_sync.take();
        if let Some(cut) = late {
            self.late_boundary29(cut).await?;
        }
        self.mutation_boundary().await;
        Ok(())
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
        let opened = self.inner.open_or_create_child_file(name, mode).await?;
        match opened {
            Opened::Created(file) => Ok(Opened::Created(self.wrap_file46(name.as_str(), name, file).await?)),
            Opened::Existing(file) => Ok(Opened::Existing(self.wrap_file46(name.as_str(), name, file).await?)),
        }
    }
    async fn children(&self) -> Result<Vec<LeafName>, HostFailureError> {
        self.inner.children().await
    }
    async fn open_child_dir(&self, name: &LeafName) -> Result<Option<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        let child = self.inner.open_child_dir(name).await?;
        if self.seen.lock().unwrap().observe_permissions69 {
            return Ok(child.map(|inner| {
                Arc::new(Self {
                    inner,
                    seen: self.seen.clone(),
                }) as Arc<dyn PrivateDirHandle>
            }));
        }
        Ok(child)
    }
    async fn open_child_file(&self, name: &LeafName) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        let file = self.inner.open_child_file(name).await?;
        if name.as_str() == "metadata.import-v7.preimage" && self.seen.lock().unwrap().source_swap130 {
            return Ok(file.map(|inner| {
                Box::new(SourceFile130 {
                    inner,
                    dir: self.inner.clone(),
                    seen: self.seen.clone(),
                }) as Box<dyn PrivateFileHandle>
            }));
        }
        Ok(file)
    }
    async fn open_existing_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        let file = self.inner.open_existing_child_file(name).await?;
        if name.as_str() == "metadata.import-v7.preimage" && self.seen.lock().unwrap().source_swap130 {
            return Ok(file.map(|inner| {
                Box::new(SourceFile130 {
                    inner,
                    dir: self.inner.clone(),
                    seen: self.seen.clone(),
                }) as Box<dyn PrivateFileHandle>
            }));
        }
        Ok(file)
    }
    async fn open_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        let file = self.inner.open_linked_child_file(name).await?;
        if name.as_str() == "metadata.import-v7.preimage" && self.seen.lock().unwrap().source_swap130 {
            return Ok(file.map(|inner| {
                Box::new(SourceFile130 {
                    inner,
                    dir: self.inner.clone(),
                    seen: self.seen.clone(),
                }) as Box<dyn PrivateFileHandle>
            }));
        }
        Ok(file)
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
        let (name, file) = self.inner.create_temp_child(base, mode).await?;
        let file = self.wrap_file46(base.as_str(), &name, file).await?;
        Ok((name, file))
    }
    async fn rename_child(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        let restore = (from.as_str() == BACKUP || from.as_str() == OLD_BACKUP) && to.as_str() == EVENTS_FILE;
        if restore {
            let mut seen = self.seen.lock().unwrap();
            seen.restore_attempts += 1;
            if seen.faults.restore {
                return Err(HostFailureError::Other("import-restore-secondary".into()));
            }
        }
        let committed = if to.as_str() == INTENT {
            let file = self.inner.open_child_file(from).await?.unwrap();
            let value: serde_json::Value = serde_json::from_slice(&file.read_all(397_312).await?).unwrap();
            value["phase"] == "committed"
        } else {
            false
        };
        {
            let mut seen = self.seen.lock().unwrap();
            if seen.restored && seen.fail_control_restore == Some(to.as_str()) {
                return Err(HostFailureError::Other("import29-control-restore-secondary".into()));
            }
            if !seen.late_failure_fired
                && ((to.as_str() == MANIFEST_FILE && seen.tagged_recovery > 0 && seen.fail_late_metadata)
                    || (committed && seen.fail_phase_notwritten))
            {
                seen.late_failure_fired = true;
                return Err(HostFailureError::Other("import29-before-rename-primary".into()));
            }
        }
        self.inner.rename_child(from, to).await?;
        self.first_effect_rename128(to).await?;
        if to.as_str() == INTENT {
            let file = self.inner.open_child_file(to).await?.unwrap();
            let value: serde_json::Value = serde_json::from_slice(&file.read_all(397_312).await?).unwrap();
            let mut seen = self.seen.lock().unwrap();
            if let Some(fault) = seen.intent_fault46.as_mut() {
                let selected = if fault.label == "write-witness" {
                    value["phase"] == "preparing" && !value["permissions"]["staging"].is_null()
                } else {
                    value["phase"] == fault.label
                };
                if selected && fault.hit == 0 {
                    fault.hit += 1;
                    return Err(HostFailureError::Other("capture46-visible-intent-primary".into()));
                }
            }
        }
        if to.as_str() == "recovery.json" || to.as_str() == "permissions.json" {
            let file = self.inner.open_child_file(to).await?.unwrap();
            let value: serde_json::Value =
                serde_json::from_slice(&file.read_all(64 * 1024 * 1024 + 1024).await?).unwrap();
            if value["component_generation"]
                .as_str()
                .is_some_and(|generation| generation.starts_with("instance-"))
            {
                let (renamed, synced) = if to.as_str() == "recovery.json" {
                    self.seen.lock().unwrap().tagged_recovery += 1;
                    (Cut::RecoveryRename, Cut::RecoverySynced)
                } else {
                    self.seen.lock().unwrap().tagged_permissions += 1;
                    (Cut::PermissionRename, Cut::PermissionSynced)
                };
                self.seen.lock().unwrap().late_sync = Some(synced);
                self.late_boundary29(renamed).await?;
            }
        }
        if to.as_str().ends_with(".import-v7.preimage") {
            self.late_boundary29(Cut::PreimageRename).await?;
        }
        if committed {
            {
                let mut seen = self.seen.lock().unwrap();
                seen.phase_visible = true;
                seen.late_sync = Some(Cut::CommittedSynced);
            }
            self.late_boundary29(Cut::CommittedRename).await?;
        }
        if restore {
            self.seen.lock().unwrap().restored = true;
        }
        if from.as_str() == CONVERSATION_MIGRATION_TEMP_FILE && to.as_str() == EVENTS_FILE {
            let mut seen = self.seen.lock().unwrap();
            assert!(seen.requirement_synced, "SETUP_REQUIREMENT_NOT_DURABLE_BEFORE_RECORD4");
            seen.renamed = true;
        }
        if to.as_str() == MANIFEST_FILE {
            let file = self.inner.open_child_file(to).await?.unwrap();
            let value: serde_json::Value = serde_json::from_slice(&file.read_all(64 * 1024).await?).unwrap();
            let mut seen = self.seen.lock().unwrap();
            if value["schema_version"] == 7 {
                seen.requirement_pending = true;
            } else if seen.renamed {
                seen.downgrade_attempts += 1;
            }
        }
        self.mutation_boundary().await;
        Ok(())
    }
    async fn rename_child_exclusive(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        self.inner.rename_child_exclusive(from, to).await?;
        if to.as_str().ends_with(".import-v7.preimage") {
            self.late_boundary29(Cut::PreimageRename).await?;
        }
        self.mutation_boundary().await;
        Ok(())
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
        let resource = {
            let seen = self.seen.lock().unwrap();
            name.as_str() == WRITE46
                || seen
                    .file46
                    .as_ref()
                    .is_some_and(|fault| fault.leaf.as_deref() == Some(name.as_str()))
        };
        if resource
            && self
                .seen
                .lock()
                .unwrap()
                .file46
                .as_ref()
                .is_some_and(|fault| fault.fail_remove)
        {
            self.seen.lock().unwrap().remove_hit46 += 1;
            return Err(HostFailureError::Other("capture46-discard-secondary".into()));
        }
        {
            let mut seen = self.seen.lock().unwrap();
            if seen.restored && seen.fail_control_restore == Some(name.as_str()) {
                return Err(HostFailureError::Other("import29-control-restore-secondary".into()));
            }
            if name.as_str() == EVENTS_FILE && seen.renamed {
                seen.remove_attempts += 1;
                if seen.faults.remove {
                    return Err(HostFailureError::Other("import-remove-secondary".into()));
                }
            }
            if (name.as_str() == BACKUP || name.as_str() == OLD_BACKUP)
                && seen.renamed
                && seen.faults.cut == Cut::Cleanup
            {
                seen.cleanup_attempts += 1;
                return Err(HostFailureError::Other("import-backup-cleanup".into()));
            }
        }
        self.inner.remove_child(name).await?;
        if resource && self.seen.lock().unwrap().remove_pause46 {
            self.seen.lock().unwrap().remove_hit46 += 1;
            poll_fn(|cx| {
                self.seen.lock().unwrap().waiter = Some(cx.waker().clone());
                Poll::<()>::Pending
            })
            .await;
        }
        self.mutation_boundary().await;
        Ok(())
    }
    async fn remove_child_tree(&self, name: &LeafName) -> Result<(), HostFailureError> {
        self.inner.remove_child_tree(name).await
    }
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = ProcessEnvironment
            .var("TROGONAI_AGENT_TEST_SCRATCH_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = base.join(format!(
            "trogonai-import-protocol-{}-{}",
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

struct Fixture {
    store: PrivateStore,
    seen: Arc<Mutex<Observations>>,
    scratch: Scratch,
}
impl Fixture {
    fn new(faults: Faults) -> Self {
        let scratch = Scratch::new();
        let inner = open_private_dir(&scratch.0).unwrap();
        assert!((inner.as_ref() as &dyn Any).is::<NativePrivateDir>());
        let seen = Arc::new(Mutex::new(Observations::new(faults)));
        let store = PrivateStore::new(Arc::new(FaultDir {
            inner,
            seen: seen.clone(),
        }));
        for (name, text) in FIXTURE_FILES {
            block_on(store.replace(&leaf(name), text.as_bytes())).unwrap();
        }
        Self { store, seen, scratch }
    }
    fn locked(&self) -> WritableSessionDir {
        block_on(self.locked_async())
    }
    async fn locked_async(&self) -> WritableSessionDir {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        let lock = self
            .store
            .lock(
                &leaf(SESSION_LOCK_FILE),
                Duration::ZERO,
                &clock,
                &timer,
                &CancelToken::new(),
            )
            .await
            .unwrap();
        WritableSessionDir::new(self.store.clone(), SessionId::new(ID).unwrap(), Some(lock))
    }
    async fn import(&self) -> Result<trogonai_harness_session::LoadedWritableSession, ConversationStorageError> {
        let input = load_schema_v3_read_only(self.store.handle().as_ref(), &SessionId::new(ID).unwrap())
            .await
            .expect("SETUP_SCHEMA3_SOURCE_MUST_LOAD");
        assert_eq!(input.state.history.turns().len(), 2);
        let bytes = input.source_bytes;
        let generation = input.generation;
        import_legacy_snapshot_state(
            self.locked_async().await,
            input.state,
            3,
            bytes,
            Some(generation),
            &self.scratch.0,
            &FixedEntropy::zeroed(),
            &Tracer::disabled(),
        )
        .await
    }
    fn heal(&self) {
        let waiter = {
            let mut seen = self.seen.lock().unwrap();
            seen.faults = Faults {
                cut: Cut::None,
                pause: false,
                remove: false,
                restore: false,
            };
            seen.fail_restored_sync = false;
            seen.source_swap130 = false;
            seen.mutation_pause_at = None;
            seen.fail_late_metadata = false;
            seen.fail_phase_notwritten = false;
            seen.late_sync = None;
            seen.fail_control_restore = None;
            seen.file46 = None;
            seen.remove_pause46 = false;
            seen.intent_fault46 = None;
            seen.fail_recovery_sync57 = false;
            seen.first_effect128 = None;
            seen.waiter.take()
        };
        if let Some(waiter) = waiter {
            waiter.wake();
        }
    }
    fn recover(&self) {
        block_on(recover_interrupted_legacy_import(&self.locked())).unwrap();
    }
    fn bytes(&self, name: &str) -> Option<Vec<u8>> {
        block_on(self.store.handle().open_child_file(&leaf(name)))
            .unwrap()
            .map(|file| block_on(file.read_all(4 * 1024 * 1024)).unwrap())
    }
    fn schema(&self) -> u64 {
        serde_json::from_slice::<serde_json::Value>(&self.bytes(MANIFEST_FILE).unwrap()).unwrap()["schema_version"]
            .as_u64()
            .unwrap()
    }
    fn assert_old(&self) {
        assert_eq!(
            self.bytes(EVENTS_FILE).unwrap(),
            OLD_EVENTS.as_bytes(),
            "R6_OLD_ARCHIVE_NOT_RESTORED"
        );
        assert_eq!(
            self.bytes(MANIFEST_FILE).unwrap(),
            OLD_METADATA.as_bytes(),
            "R6_OLD_METADATA_NOT_RESTORED"
        );
        let loaded = block_on(load_schema_v3_read_only(
            self.store.handle().as_ref(),
            &SessionId::new(ID).unwrap(),
        ))
        .unwrap();
        assert_eq!(loaded.state.history.turns().len(), 2);
        assert_eq!(
            self.bytes("authority.json").unwrap(),
            FIXTURE_FILES
                .iter()
                .find(|(name, _)| *name == "authority.json")
                .unwrap()
                .1
                .as_bytes(),
            "R6_OLD_AUTHORITY_NOT_RESTORED"
        );
        assert!(self.bytes(INTENT).is_none());
        assert!(self.bytes(BACKUP).is_none());
    }
    fn assert_new(&self) {
        assert_eq!(self.schema(), 7);
        let state = block_on(load_conversation_state_if_present(
            &self.store,
            &SessionId::new(ID).unwrap(),
        ))
        .unwrap()
        .unwrap();
        assert_eq!(state.history.turns().len(), 2);
        assert_eq!(
            state.history.turns()[0].assistant_text(),
            Some("it says the session resumed")
        );
        assert_eq!(
            state.history.turns()[1].assistant_text(),
            Some("the second turn is here too")
        );
        assert!(state.recovery_checkpoint.is_none());
        let expected = trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        for (name, text) in FIXTURE_FILES {
            expected.put_file(name, text.as_bytes().to_vec(), Mode::PRIVATE_FILE);
        }
        let expected = block_on(load_schema_v3_read_only(
            expected.as_ref(),
            &SessionId::new(ID).unwrap(),
        ))
        .unwrap()
        .state;
        assert!(
            state.history.turns() == expected.history.turns(),
            "IMPORT_FULL_HISTORY_CHANGED"
        );
        assert_eq!((state.total_input_tokens, state.total_output_tokens), (120, 45));
        assert_eq!(state.permission_state, expected.permission_state);
        assert_eq!(state.preferences, expected.preferences);
        assert_eq!(state.reply_usage, expected.reply_usage);
        assert_eq!(state.workspace_root, expected.workspace_root);
        assert!(state.component_images.is_empty());
        assert!(self.bytes(INTENT).is_none());
        assert!(self.bytes(BACKUP).is_none());
    }
    fn export(&self, label: &str) {
        if let Some(root) = ProcessEnvironment.var("TROGONAI_AGENT_IMPORT_ARTIFACT_ROOT") {
            self.export_to(Path::new(&root), label);
        }
    }
    fn export_to(&self, root: &Path, label: &str) {
        let destination = root.join(label).join(ID);
        assert!(!destination.exists(), "SETUP_ARTIFACT_DESTINATION_MUST_BE_FRESH");
        copy_private_tree(&self.scratch.0, &destination);
    }
}

fn copy_private_tree(source: &Path, destination: &Path) {
    std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
    std::fs::DirBuilder::new().mode(0o700).create(destination).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let stat = entry.file_type().unwrap();
        if stat.is_dir() {
            copy_private_tree(&entry.path(), &destination.join(entry.file_name()));
        } else {
            assert!(stat.is_file());
            std::fs::copy(entry.path(), destination.join(entry.file_name())).unwrap();
        }
    }
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, Stat)> {
    fn visit(root: &Path, relative: &Path, result: &mut BTreeMap<PathBuf, (Vec<u8>, Stat)>) {
        let dir = open_private_dir(&root.join(relative)).unwrap();
        result.insert(relative.join("."), (Vec::new(), block_on(dir.stat()).unwrap()));
        for name in block_on(dir.children()).unwrap() {
            let path = relative.join(name.as_str());
            let stat = block_on(dir.stat_child(&name)).unwrap().unwrap();
            if stat.kind == trogonai_harness_host::private_state::FileKind::Directory {
                visit(root, &path, result);
            } else {
                let file = block_on(dir.open_child_file(&name)).unwrap().unwrap();
                result.insert(path, (block_on(file.read_all(4 * 1024 * 1024)).unwrap(), stat));
            }
        }
    }
    let mut result = BTreeMap::new();
    visit(root, Path::new(""), &mut result);
    result
}

fn pause_once<F: Future>(future: std::pin::Pin<&mut F>) {
    let mut future = future;
    block_on(poll_fn(|cx| {
        assert!(
            future.as_mut().poll(cx).is_pending(),
            "SETUP_DID_NOT_REACH_OWNED_IMPORT_AWAIT"
        );
        Poll::Ready(())
    }));
}

#[test]
fn capture_actual_import_artifacts_at_requirement_record4_and_cleanup() {
    for (cut, label) in [
        (Cut::Requirement, "after_requirement"),
        (Cut::Rename, "after_record4_rename"),
    ] {
        let fixture = Fixture::new(Faults::paused(cut));
        let mut future = Box::pin(fixture.import());
        pause_once(future.as_mut());
        assert_eq!(fixture.seen.lock().unwrap().hit, 1);
        assert_eq!(fixture.schema(), 7, "SETUP_REQUIRES_PRODUCTION11_NOT_FROZEN_SCHEMA6");
        if cut == Cut::Rename {
            assert!(
                fixture
                    .bytes(EVENTS_FILE)
                    .unwrap()
                    .split(|b| *b == b'\n')
                    .filter(|line| !line.is_empty())
                    .any(|line| serde_json::from_slice::<serde_json::Value>(line).unwrap()["schema_version"] == 4),
                "SETUP_RECORD4_NOT_WRITER_PRODUCED"
            );
        }
        let before = snapshot(&fixture.scratch.0);
        drop(future);
        assert_eq!(
            snapshot(&fixture.scratch.0),
            before,
            "DROP_PERFORMED_PROTECTED_STORAGE_EFFECT"
        );
        fixture.heal();
        assert_eq!(snapshot(&fixture.scratch.0), before);
        fixture.export(label);
    }
    let fixture = Fixture::new(Faults {
        cut: Cut::Cleanup,
        pause: false,
        remove: false,
        restore: false,
    });
    let result = block_on(fixture.import());
    drop(result);
    assert_eq!(
        fixture.seen.lock().unwrap().cleanup_attempts,
        1,
        "SETUP_BACKUP_CLEANUP_NOT_REACHED"
    );
    assert_eq!(fixture.schema(), 7);
    assert!(
        fixture.bytes(BACKUP).is_some() || fixture.bytes(OLD_BACKUP).is_some(),
        "SETUP_BACKUP_NOT_RETAINED"
    );
    fixture.export("failed_backup_cleanup");
}

#[test]
fn owned_import_drop_recovers_old_archive_without_old_reader_sentinel() {
    for cut in [Cut::Requirement, Cut::Rename] {
        let fixture = Fixture::new(Faults::paused(cut));
        let mut future = Box::pin(fixture.import());
        pause_once(future.as_mut());
        assert_eq!(fixture.schema(), 7, "SETUP_REQUIRES_PRODUCTION11");
        let before = snapshot(&fixture.scratch.0);
        drop(future);
        assert_eq!(
            snapshot(&fixture.scratch.0),
            before,
            "DROP_PERFORMED_PROTECTED_STORAGE_EFFECT"
        );
        fixture.heal();
        assert!(
            fixture.bytes(OLD_BACKUP).is_none(),
            "R1_OLD_READER_DESTRUCTIVE_SENTINEL_PUBLISHED"
        );
        assert!(fixture.bytes(INTENT).is_some(), "R1_TYPED_IMPORT_INTENT_MISSING");
        assert!(matches!(
            block_on(load_conversation_state_if_present(
                &fixture.store,
                &SessionId::new(ID).unwrap()
            )),
            Err(ConversationStorageError::MigrationIncomplete)
        ));
        fixture.recover();
        fixture.assert_old();
        let before = snapshot(&fixture.scratch.0);
        fixture.recover();
        assert_eq!(snapshot(&fixture.scratch.0), before);
    }
}

#[test]
fn failed_backup_cleanup_recovers_committed_new_archive() {
    let fixture = Fixture::new(Faults {
        cut: Cut::Cleanup,
        pause: false,
        remove: false,
        restore: false,
    });
    let result = block_on(fixture.import());
    assert_eq!(fixture.seen.lock().unwrap().cleanup_attempts, 1);
    assert!(
        matches!(result, Err(ConversationStorageError::Durable(trogonai_harness_host::private_state::DurableError::NotWritten(HostFailureError::Other(ref message)))) if message == "import-backup-cleanup"),
        "R1_CLEANUP_FAILURE_NOT_REPORTED"
    );
    assert!(
        fixture.bytes(OLD_BACKUP).is_none(),
        "R1_OLD_READER_DESTRUCTIVE_SENTINEL_PUBLISHED"
    );
    assert_eq!(fixture.schema(), 7);
    assert!(
        fixture.bytes(INTENT).is_some(),
        "R1_CLEANUP_FAILURE_LOST_DURABLE_EVIDENCE"
    );
    fixture.heal();
    fixture.recover();
    fixture.assert_new();
}

fn rollback_case(remove: bool, restore: bool) {
    let fixture = Fixture::new(Faults::rollback(remove, restore));
    let result = block_on(fixture.import());
    assert!(
        matches!(result, Err(ConversationStorageError::Marker(MarkerError::Host(error))) if error == primary()),
        "R6_PRIMARY_ERROR_REPLACED"
    );
    assert!(fixture.seen.lock().unwrap().renamed, "SETUP_RECORD4_RENAME_NOT_REACHED");
    assert_eq!(fixture.seen.lock().unwrap().remove_attempts, 1);
    assert_eq!(
        fixture.schema(),
        7,
        "R6_METADATA_DOWNGRADED_WITHOUT_OLD_ARCHIVE_RESTORATION"
    );
    assert!(
        fixture.bytes(INTENT).is_some(),
        "R6_ROLLBACK_FAILURE_LOST_DURABLE_EVIDENCE"
    );
    assert_eq!(
        fixture.seen.lock().unwrap().downgrade_attempts,
        0,
        "R6_UNCONFIRMED_METADATA_RESTORE_ATTEMPT"
    );
    if remove {
        assert_eq!(fixture.seen.lock().unwrap().restore_attempts, 0);
    } else {
        assert_eq!(fixture.seen.lock().unwrap().restore_attempts, 1);
    }
    fixture.heal();
    fixture.recover();
    fixture.assert_old();
}

#[test]
fn postrename_sync_and_events_removal_failure_keep_requirement7() {
    rollback_case(true, false);
}
#[test]
fn postrename_sync_and_backup_restore_failure_keep_requirement7() {
    rollback_case(false, true);
}
#[test]
fn postrename_sync_removal_and_restore_faults_keep_requirement7() {
    rollback_case(true, true);
}

#[test]
fn successful_rollback_restores_old_archive_before_old_metadata() {
    let fixture = Fixture::new(Faults::rollback(false, false));
    assert!(
        matches!(block_on(fixture.import()), Err(ConversationStorageError::Marker(MarkerError::Host(error))) if error == primary())
    );
    assert_eq!(fixture.seen.lock().unwrap().restore_attempts, 1);
    assert_eq!(fixture.seen.lock().unwrap().downgrade_attempts, 1);
    fixture.assert_old();
}

#[test]
fn release_and_success_controls_import_exact_history() {
    let fixture = Fixture::new(Faults::paused(Cut::Rename));
    let mut future = Box::pin(fixture.import());
    pause_once(future.as_mut());
    assert_eq!(fixture.schema(), 7, "SETUP_REQUIRES_PRODUCTION11");
    fixture.heal();
    let session = block_on(future).unwrap();
    drop(session);
    fixture.assert_new();
    let fixture = Fixture::new(Faults {
        cut: Cut::None,
        pause: false,
        remove: false,
        restore: false,
    });
    drop(block_on(fixture.import()).unwrap());
    fixture.assert_new();
}

#[test]
fn restored_archive_sync_failure_retains_requirement7_until_recovery() {
    let fixture = Fixture::new(Faults::rollback(false, false));
    fixture.seen.lock().unwrap().fail_restored_sync = true;
    assert!(
        matches!(block_on(fixture.import()), Err(ConversationStorageError::Marker(MarkerError::Host(error))) if error == primary())
    );
    assert_eq!(fixture.bytes(EVENTS_FILE).unwrap(), OLD_EVENTS.as_bytes());
    assert_eq!(
        fixture.schema(),
        7,
        "R6_METADATA_DOWNGRADED_BEFORE_RESTORED_ARCHIVE_SYNC"
    );
    assert!(fixture.bytes(INTENT).is_some());
    assert_eq!(fixture.seen.lock().unwrap().downgrade_attempts, 0);
    fixture.heal();
    fixture.recover();
    fixture.assert_old();
}

#[test]
fn new_protocol_drop_at_each_namespace_mutation_is_recoverable() {
    let control = Fixture::new(Faults {
        cut: Cut::None,
        pause: false,
        remove: false,
        restore: false,
    });
    control.seen.lock().unwrap().mutations = 0;
    drop(block_on(control.import()).unwrap());
    control.assert_new();
    let total = control.seen.lock().unwrap().mutations;
    assert!(
        total > 0 && total <= 128,
        "SETUP_MUTATION_MATRIX_EXCEEDS_BOUNDED_FIXTURE"
    );
    for at in 1..=total {
        let fixture = Fixture::new(Faults {
            cut: Cut::None,
            pause: false,
            remove: false,
            restore: false,
        });
        let expected = fixture.source_state29();
        {
            let mut seen = fixture.seen.lock().unwrap();
            seen.mutations = 0;
            seen.mutation_pause_at = Some(at);
        }
        let mut future = Box::pin(fixture.import());
        pause_once(future.as_mut());
        assert_eq!(fixture.seen.lock().unwrap().mutations, at);
        let before = snapshot(&fixture.scratch.0);
        drop(future);
        assert_eq!(
            snapshot(&fixture.scratch.0),
            before,
            "DROP_PERFORMED_PROTECTED_STORAGE_EFFECT at={at}"
        );
        fixture.heal();
        fixture.recover();
        if fixture.schema() == 7 {
            fixture.assert_new();
        } else {
            fixture.assert_old();
        }
        let stable = snapshot(&fixture.scratch.0);
        fixture.recover();
        assert_eq!(snapshot(&fixture.scratch.0), stable, "RECOVERY_NOT_IDEMPOTENT at={at}");
        public_resume_copy29(&fixture, &expected, "C26_NAMESPACE_PUBLIC_RESUME");
    }
}

#[test]
fn malformed_or_orphaned_new_intent_refuses_without_mutation() {
    for case in [
        "duplicate_phase",
        "unknown_phase",
        "wrong_id",
        "wrong_digest",
        "wrong_fence",
        "orphan_backup",
    ] {
        let fixture = Fixture::new(Faults::paused(Cut::Rename));
        let mut future = Box::pin(fixture.import());
        pause_once(future.as_mut());
        drop(future);
        fixture.heal();
        let original = fixture.bytes(INTENT).expect("SETUP_CORRECTED_NEW_PROTOCOL_REQUIRED");
        let mut value: serde_json::Value = serde_json::from_slice(&original).unwrap();
        match case {
            "duplicate_phase" => {
                let mut bytes = original;
                bytes.pop();
                bytes.extend_from_slice(b",\"phase\":\"committed\"}");
                block_on(fixture.store.replace(&leaf(INTENT), &bytes)).unwrap();
            }
            "unknown_phase" => {
                value["phase"] = "future_phase".into();
                block_on(
                    fixture
                        .store
                        .replace(&leaf(INTENT), &serde_json::to_vec(&value).unwrap()),
                )
                .unwrap();
            }
            "wrong_id" => {
                value["session_id"] = "another-session".into();
                block_on(
                    fixture
                        .store
                        .replace(&leaf(INTENT), &serde_json::to_vec(&value).unwrap()),
                )
                .unwrap();
            }
            "wrong_digest" => {
                value["old_archive"]["checksum"] = serde_json::to_value([0_u8; 32]).unwrap();
                block_on(
                    fixture
                        .store
                        .replace(&leaf(INTENT), &serde_json::to_vec(&value).unwrap()),
                )
                .unwrap();
            }
            "wrong_fence" => {
                let mut fence: serde_json::Value =
                    serde_json::from_slice(&fixture.bytes("authority.pending.json").unwrap()).unwrap();
                fence["session_id"] = "another-session".into();
                block_on(
                    fixture
                        .store
                        .replace(&leaf("authority.pending.json"), &serde_json::to_vec(&fence).unwrap()),
                )
                .unwrap();
            }
            "orphan_backup" => {
                block_on(fixture.store.handle().remove_child(&leaf(INTENT))).unwrap();
            }
            _ => unreachable!(),
        }
        let locked = fixture.locked();
        let before = snapshot(&fixture.scratch.0);
        assert!(
            matches!(
                block_on(recover_interrupted_legacy_import(&locked)),
                Err(ConversationStorageError::MigrationIncomplete)
            ),
            "NEW_PROTOCOL_AMBIGUITY_ADMITTED case={case}"
        );
        assert_eq!(
            snapshot(&fixture.scratch.0),
            before,
            "NEW_PROTOCOL_AMBIGUITY_MUTATED_SOURCE case={case}"
        );
    }
}

#[test]
fn new_reader_recovers_actual_corrected_import_artifacts() {
    let (artifact_root, _owned_artifacts) = actual_corrected_artifacts();
    for label in ["after_requirement", "after_record4_rename", "failed_backup_cleanup"] {
        let artifact = artifact_root.join(label).join(ID);
        let original = snapshot(&artifact);
        let scratch_parent = Scratch::new();
        let path = scratch_parent.0.join("source");
        copy_private_tree(&artifact, &path);
        let inner = open_private_dir(&path).unwrap();
        let seen = Arc::new(Mutex::new(Observations::new(Faults {
            cut: Cut::None,
            pause: false,
            remove: false,
            restore: false,
        })));
        let store = PrivateStore::new(Arc::new(FaultDir {
            inner,
            seen: seen.clone(),
        }));
        let fixture = Fixture {
            store,
            seen,
            scratch: Scratch(path),
        };
        assert!(
            fixture.bytes(INTENT).is_some(),
            "SETUP_REQUIRES_CORRECTED_NEW_PROTOCOL_ARTIFACT"
        );
        assert!(fixture.bytes(OLD_BACKUP).is_none());
        fixture.recover();
        if label == "failed_backup_cleanup" {
            fixture.assert_new();
        } else {
            fixture.assert_old();
        }
        let stable = snapshot(&fixture.scratch.0);
        fixture.recover();
        assert_eq!(snapshot(&fixture.scratch.0), stable);
        assert_eq!(snapshot(&artifact), original, "NEW_READER_MUTATED_EXPORTED_ARTIFACT");
    }
}

#[test]
fn old_interrupted_import_recovery_remains_separate() {
    let fixture = Fixture::new(Faults {
        cut: Cut::None,
        pause: false,
        remove: false,
        restore: false,
    });
    block_on(
        fixture
            .store
            .handle()
            .rename_child(&leaf(EVENTS_FILE), &leaf(OLD_BACKUP)),
    )
    .unwrap();
    fixture.recover();
    fixture.assert_old();
    let fixture = Fixture::new(Faults {
        cut: Cut::None,
        pause: false,
        remove: false,
        restore: false,
    });
    block_on(fixture.store.replace(&leaf(OLD_BACKUP), OLD_EVENTS.as_bytes())).unwrap();
    block_on(fixture.store.replace(
        &leaf(MANIFEST_FILE),
        include_bytes!("fixtures/conversation_v4/session.json"),
    ))
    .unwrap();
    block_on(fixture.store.replace(
        &leaf(EVENTS_FILE),
        include_bytes!("fixtures/conversation_v4/events.jsonl"),
    ))
    .unwrap();
    fixture.recover();
    assert!(fixture.bytes(OLD_BACKUP).is_none());
    assert_eq!(
        fixture.bytes(EVENTS_FILE).unwrap(),
        include_bytes!("fixtures/conversation_v4/events.jsonl")
    );
    assert_eq!(fixture.schema(), 4);
    assert_eq!(
        block_on(load_conversation_state_if_present(
            &fixture.store,
            &SessionId::new(ID).unwrap()
        ))
        .unwrap()
        .unwrap()
        .history
        .turns()
        .len(),
        2
    );
}

#[test]
fn capture_corrected_failed_rollback_artifacts() {
    for (remove, restore, label) in [
        (true, false, "rollback_remove_failure"),
        (false, true, "rollback_restore_failure"),
        (true, true, "rollback_both_failures"),
    ] {
        let fixture = Fixture::new(Faults::rollback(remove, restore));
        assert!(
            matches!(block_on(fixture.import()), Err(ConversationStorageError::Marker(MarkerError::Host(error))) if error == primary())
        );
        assert_eq!(
            fixture.schema(),
            7,
            "R6_METADATA_DOWNGRADED_WITHOUT_OLD_ARCHIVE_RESTORATION"
        );
        assert!(fixture.bytes(INTENT).is_some(), "SETUP_CORRECTED_PROTOCOL_REQUIRED");
        fixture.export(label);
    }
    let fixture = Fixture::new(Faults::rollback(false, false));
    fixture.seen.lock().unwrap().fail_restored_sync = true;
    assert!(
        matches!(block_on(fixture.import()), Err(ConversationStorageError::Marker(MarkerError::Host(error))) if error == primary())
    );
    assert_eq!(
        fixture.schema(),
        7,
        "R6_METADATA_DOWNGRADED_BEFORE_RESTORED_ARCHIVE_SYNC"
    );
    fixture.export("rollback_restored_sync_failure");
}

#[test]
fn new_reader_recovers_actual_corrected_failed_rollback_artifacts() {
    let (artifact_root, _owned_artifacts) = actual_corrected_artifacts();
    for label in [
        "rollback_remove_failure",
        "rollback_restore_failure",
        "rollback_both_failures",
        "rollback_restored_sync_failure",
    ] {
        let artifact = artifact_root.join(label).join(ID);
        let original = snapshot(&artifact);
        let scratch_parent = Scratch::new();
        let path = scratch_parent.0.join("source");
        copy_private_tree(&artifact, &path);
        let inner = open_private_dir(&path).unwrap();
        let seen = Arc::new(Mutex::new(Observations::new(Faults {
            cut: Cut::None,
            pause: false,
            remove: false,
            restore: false,
        })));
        let store = PrivateStore::new(Arc::new(FaultDir {
            inner,
            seen: seen.clone(),
        }));
        let fixture = Fixture {
            store,
            seen,
            scratch: Scratch(path),
        };
        assert_eq!(fixture.schema(), 7);
        assert!(fixture.bytes(INTENT).is_some());
        fixture.recover();
        fixture.assert_old();
        assert_eq!(
            snapshot(&artifact),
            original,
            "NEW_READER_MUTATED_EXPORTED_ROLLBACK_ARTIFACT"
        );
    }
}

fn actual_corrected_artifacts() -> (PathBuf, Option<Scratch>) {
    if let Some(root) = ProcessEnvironment.var("TROGONAI_AGENT_IMPORT_ARTIFACT_ROOT") {
        return (PathBuf::from(root), None);
    }
    let root = Scratch::new();
    for (cut, label) in [
        (Cut::Requirement, "after_requirement"),
        (Cut::Rename, "after_record4_rename"),
    ] {
        let fixture = Fixture::new(Faults::paused(cut));
        let mut future = Box::pin(fixture.import());
        pause_once(future.as_mut());
        drop(future);
        fixture.heal();
        assert_eq!(fixture.schema(), 7);
        fixture.export_to(&root.0, label);
    }
    let fixture = Fixture::new(Faults {
        cut: Cut::Cleanup,
        pause: false,
        remove: false,
        restore: false,
    });
    drop(block_on(fixture.import()));
    assert_eq!(fixture.seen.lock().unwrap().cleanup_attempts, 1);
    fixture.export_to(&root.0, "failed_backup_cleanup");
    for (remove, restore, label) in [
        (true, false, "rollback_remove_failure"),
        (false, true, "rollback_restore_failure"),
        (true, true, "rollback_both_failures"),
    ] {
        let fixture = Fixture::new(Faults::rollback(remove, restore));
        assert!(
            matches!(block_on(fixture.import()), Err(ConversationStorageError::Marker(MarkerError::Host(error))) if error == primary())
        );
        assert_eq!(fixture.schema(), 7);
        fixture.export_to(&root.0, label);
    }
    let fixture = Fixture::new(Faults::rollback(false, false));
    fixture.seen.lock().unwrap().fail_restored_sync = true;
    assert!(
        matches!(block_on(fixture.import()), Err(ConversationStorageError::Marker(MarkerError::Host(error))) if error == primary())
    );
    assert_eq!(fixture.schema(), 7);
    fixture.export_to(&root.0, "rollback_restored_sync_failure");
    (root.0.clone(), Some(root))
}

#[derive(Debug)]
struct PublicSettings;
#[async_trait]
impl trogonai_harness_session::migration::MigrationSettings for PublicSettings {
    async fn for_workspace(
        &self,
        _: &trogonai_harness_session::layout::WorkspaceRoot,
    ) -> trogonai_harness_session::durable_state::DurableSessionPreferences {
        trogonai_harness_session::durable_state::DurableSessionPreferences::new(
            trogonai_harness_types::ModelId::new("gpt-5").unwrap(),
        )
    }
}
struct NoImageEffects;
#[async_trait(?Send)]
impl trogonai_harness_session::resume::LegacyImageRepair for NoImageEffects {
    async fn capture(
        &self,
        _: &Path,
        _: &trogonai_harness_types::chat::ImageAttachment,
    ) -> Result<trogonai_harness_types::chat::ImageAttachment, trogonai_harness_images::SnapshotUnavailableError> {
        panic!("IMPORT_RECOVERY_MUST_NOT_MANUFACTURE_IMAGE_EFFECTS")
    }
    async fn discard(&self, _: &str) {
        panic!("IMPORT_RECOVERY_MUST_NOT_DISCARD_IMAGE_EFFECTS")
    }
}

#[test]
fn public_writable_resume_settles_every_actual_corrected_import_artifact() {
    let (root, _owned) = actual_corrected_artifacts();
    for label in [
        "after_requirement",
        "after_record4_rename",
        "failed_backup_cleanup",
        "rollback_remove_failure",
        "rollback_restore_failure",
        "rollback_both_failures",
        "rollback_restored_sync_failure",
    ] {
        let artifact = root.join(label).join(ID);
        let protected = snapshot(&artifact);
        let scratch = Scratch::new();
        copy_private_tree(&artifact, &scratch.0.join(ID));
        let sessions = open_private_dir(&scratch.0).unwrap();
        let store = SessionStore::new(
            SessionsRoot::over(PrivateStore::new(sessions), &scratch.0, OpenMode::Writable),
            WorkspaceRoot::new("/work/repo").unwrap(),
            Arc::new(PublicSettings),
        );
        let fixed = FixedClock::new();
        let timer: Arc<dyn trogonai_harness_host::Timer> = Arc::new(FixedTimer::on(fixed.clone()));
        let clock: Arc<dyn trogonai_harness_host::Clock> = Arc::new(fixed);
        let cancel = CancelToken::new();
        let entropy = FixedEntropy::zeroed();
        let tracer = Arc::new(Tracer::disabled());
        let host = trogonai_harness_session::writable::SessionHost {
            clock: &clock,
            timer: timer.as_ref(),
            entropy: &entropy,
            cancel: &cancel,
            tracer: &tracer,
        };
        let wait = trogonai_harness_session::latest_publish::HeldCommitWait {
            within: Duration::from_secs(2),
            clock: clock.clone(),
            timer: timer.clone(),
            cancel: cancel.clone(),
        };
        let session = block_on(store.resume_for_write(
            &SessionId::new(ID).unwrap(),
            &trogonai_harness_session::store_types::ResumeOptions::default(),
            &NoImageEffects,
            &wait,
            &host,
        ))
        .unwrap();
        assert_eq!(session.state().history.turns().len(), 2);
        assert_eq!(
            (session.state().total_input_tokens, session.state().total_output_tokens),
            (120, 45)
        );
        assert!(session.state().recovery_checkpoint.is_none());
        assert!(session.state().component_images.is_empty());
        drop(session);
        assert_eq!(
            snapshot(&artifact),
            protected,
            "PUBLIC_NEW_READER_MUTATED_EXPORTED_ARTIFACT label={label}"
        );
    }
}

#[test]
fn readonly_schema3_events_and_authority_keep_import_compatibility() {
    let fixture = Fixture::new(Faults {
        cut: Cut::None,
        pause: false,
        remove: false,
        restore: false,
    });
    for name in [EVENTS_FILE, "authority.json"] {
        let file = block_on(fixture.store.handle().open_child_file(&leaf(name)))
            .unwrap()
            .unwrap();
        block_on(file.set_permissions(Mode::new(0o400))).unwrap();
    }
    drop(block_on(fixture.import()).unwrap());
    fixture.assert_new();
}

const COUNTER29: &str = "component-publication-instance.json";
const PREIMAGES29: [&str; 2] = ["permissions.import-v7.preimage", "recovery.import-v7.preimage"];
type State29 = trogonai_harness_session::durable_state::DurableSessionState;

fn quiet29() -> Faults {
    Faults {
        cut: Cut::None,
        pause: false,
        remove: false,
        restore: false,
    }
}
fn image_bytes29() -> Vec<u8> {
    trogonai_harness_text::base64::decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==",
    )
    .unwrap()
}
fn attachment29() -> trogonai_harness_types::ImageAttachment {
    let digest = trogonai_harness_types::ContentHash::of(&image_bytes29()).to_string();
    trogonai_harness_types::ImageAttachment {
        id: 1,
        path: "never-opened.png".into(),
        media_type: "image/png".into(),
        snapshot_path: Some(format!("images/image-1-{}.bin", &digest[..16])),
        snapshot_sha256: Some(digest),
    }
}
fn with_payload29(mut state: State29) -> State29 {
    if state.history.turns()[0].user().unwrap().images.len() == 1 {
        state
            .component_images
            .insert(attachment29().snapshot_sha256.unwrap(), Some(image_bytes29()));
    }
    state
}
impl Fixture {
    fn source_state29(&self) -> State29 {
        block_on(load_schema_v3_read_only(
            self.store.handle().as_ref(),
            &SessionId::new(ID).unwrap(),
        ))
        .expect("SETUP29_VALID_LEGACY_SOURCE")
        .state
    }
    async fn import29(&self) -> Result<trogonai_harness_session::LoadedWritableSession, ConversationStorageError> {
        let input = load_schema_v3_read_only(self.store.handle().as_ref(), &SessionId::new(ID).unwrap())
            .await
            .expect("SETUP29_LEGACY_SOURCE");
        let state = with_payload29(input.state);
        import_legacy_snapshot_state(
            self.locked_async().await,
            state,
            3,
            input.source_bytes,
            Some(input.generation),
            &self.scratch.0,
            &FixedEntropy::zeroed(),
            &Tracer::disabled(),
        )
        .await
    }
    fn counter29(&self) -> u64 {
        self.bytes(COUNTER29)
            .map(|bytes| serde_json::from_slice(&bytes).unwrap())
            .unwrap_or(0)
    }
    fn old_controls29(&self) -> [Option<Vec<u8>>; 2] {
        [self.bytes("permissions.json"), self.bytes("recovery.json")]
    }
    fn assert_settled29(&self) {
        for name in [
            INTENT,
            BACKUP,
            OLD_BACKUP,
            "session.v3.backup",
            "authority.pending.json",
            "events.v4.tmp",
            PREIMAGES29[0],
            PREIMAGES29[1],
        ] {
            assert!(self.bytes(name).is_none(), "C26_UNSETTLED_RESOURCE name={name}");
        }
    }
}
fn fixture29(image: bool) -> Fixture {
    let fixture = Fixture::new(quiet29());
    if image {
        let mut state = fixture.source_state29();
        state.history.turns_mut()[0]
            .user_mut()
            .unwrap()
            .images
            .push(attachment29());
        let canonical = trogonai_harness_session::migration::build_migration_canonical(
            &state,
            trogonai_harness_session::stored_session::SchemaVersion::V2,
            b"{\"schema_version\":2}",
            &FixedEntropy::zeroed(),
        )
        .expect("SETUP29_REAL_SCHEMA3_PRODUCER");
        for (name, bytes) in [
            (EVENTS_FILE, canonical.events.as_bytes()),
            (canonical.watermark_name.as_str(), canonical.watermark.as_bytes()),
            ("checkpoint.json", canonical.checkpoint.as_bytes()),
            ("authority.json", canonical.authority.as_bytes()),
        ] {
            block_on(fixture.store.replace(&leaf(name), bytes)).unwrap();
        }
        let stat = block_on(trogonai_harness_session::authority::event_file_stat(
            fixture.store.handle().as_ref(),
            EVENTS_FILE,
        ))
        .unwrap();
        let metadata =
            trogonai_harness_session::migration::encode_migration_manifest(&state, &canonical, &stat).unwrap();
        block_on(fixture.store.replace(&leaf(MANIFEST_FILE), metadata.as_bytes())).unwrap();
        let opened = block_on(
            fixture
                .store
                .handle()
                .open_or_create_child_dir(&leaf("images"), Mode::PRIVATE_DIR),
        )
        .unwrap();
        let directory = PrivateStore::new(opened.into_handle());
        let attachment = attachment29();
        let image_leaf = attachment
            .snapshot_path
            .as_ref()
            .unwrap()
            .strip_prefix("images/")
            .unwrap();
        block_on(directory.replace(&leaf(image_leaf), &image_bytes29())).unwrap();
        let permission =
            trogonai_harness_session::durable_state_codec::encode_permission_state(&state.permission_state).unwrap();
        block_on(fixture.store.replace(&leaf("permissions.json"), permission.as_bytes())).unwrap();
        block_on(fixture.store.replace(
            &leaf("recovery.json"),
            b"{\"conversation_seq\":0,\"checkpoint\":null}\n",
        ))
        .unwrap();
        assert!(fixture.source_state29() == state, "SETUP29_IMAGE_LEGACY_ROUNDTRIP");
    }
    {
        let mut seen = fixture.seen.lock().unwrap();
        seen.mutations = 0;
        seen.requirement_pending = false;
        seen.requirement_synced = false;
    }
    fixture
}
fn verify_image29(root: &Path, expected: &State29) {
    if expected.history.turns()[0].user().unwrap().images.is_empty() {
        return;
    }
    let native = open_private_dir(root).unwrap();
    let directory = block_on(native.open_child_dir(&leaf("images"))).unwrap().unwrap();
    let snapshots = trogonai_harness_images::SnapshotDirectory::new(directory, "images");
    let verified =
        block_on(snapshots.load_verified(&attachment29(), &trogonai_harness_images::CaptureBudget::unbounded()))
            .unwrap();
    assert_eq!(verified.bytes(), image_bytes29());
    assert_eq!(verified.media_type(), "image/png");
}
fn assert_no_resources_at29(root: &Path) {
    assert!(!root.join(WRITE46).exists(), "C38_OWNED_WRITE_RESOURCE_REMAINS");
    for entry in std::fs::read_dir(root).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(
            !name.starts_with(".recovery.import-v7.preimage.tmp.")
                && !name.starts_with(".permissions.import-v7.preimage.tmp.")
                && !name.starts_with(".recovery.json.tmp.")
                && !name.starts_with(".permissions.json.tmp."),
            "C38_UNACCOUNTED_CAPTURE_RESOURCE name={name}"
        );
    }
    for name in [
        INTENT,
        BACKUP,
        OLD_BACKUP,
        "session.v3.backup",
        "authority.pending.json",
        "events.v4.tmp",
        PREIMAGES29[0],
        PREIMAGES29[1],
    ] {
        assert!(!root.join(name).exists(), "C26_PUBLIC_UNSETTLED name={name}");
    }
}
fn public_resume_copy29(fixture: &Fixture, expected: &State29, marker: &str) {
    let counter = fixture.counter29();
    public_resume_copy46(
        fixture,
        expected,
        marker,
        if fixture.schema() == 7 {
            counter
        } else {
            counter.checked_add(1).unwrap()
        },
    );
}
fn public_resume_copy46(fixture: &Fixture, expected: &State29, marker: &str, expected_counter: u64) {
    public_resume_copy_inner58(fixture, expected, marker, expected_counter, None);
}
fn public_resume_copy_inner58(
    fixture: &Fixture,
    expected: &State29,
    marker: &str,
    expected_counter: u64,
    forward_residue: Option<&ForwardResidue58>,
) {
    let protected = snapshot(&fixture.scratch.0);
    let scratch = Scratch::new();
    let path = scratch.0.join(ID);
    copy_private_tree(&fixture.scratch.0, &path);
    let store = SessionStore::new(
        SessionsRoot::over(
            PrivateStore::new(open_private_dir(&scratch.0).unwrap()),
            &scratch.0,
            OpenMode::Writable,
        ),
        WorkspaceRoot::new("/work/repo").unwrap(),
        Arc::new(PublicSettings),
    );
    let fixed = FixedClock::new();
    let timer: Arc<dyn trogonai_harness_host::Timer> = Arc::new(FixedTimer::on(fixed.clone()));
    let clock: Arc<dyn trogonai_harness_host::Clock> = Arc::new(fixed);
    let entropy = FixedEntropy::zeroed();
    let cancel = CancelToken::new();
    let tracer = Arc::new(Tracer::disabled());
    let host = trogonai_harness_session::writable::SessionHost {
        clock: &clock,
        timer: timer.as_ref(),
        entropy: &entropy,
        cancel: &cancel,
        tracer: &tracer,
    };
    let wait = trogonai_harness_session::latest_publish::HeldCommitWait {
        within: Duration::from_secs(2),
        clock: clock.clone(),
        timer: timer.clone(),
        cancel: cancel.clone(),
    };
    let mut projected = expected.clone();
    trogonai_harness_session::store::resolve_snapshot_locators(
        projected.history.turns_mut(),
        &scratch.0,
        &SessionId::new(ID).unwrap(),
    )
    .expect("SETUP29_PUBLIC_IMAGE_PROJECTION");
    let copied_residue = forward_residue.map(|residue| snapshot(&path).get(Path::new(&residue.name)).unwrap().clone());
    let mut first_counter = None;
    for attempt in 0..2 {
        let result = block_on(store.resume_for_write(
            &SessionId::new(ID).unwrap(),
            &trogonai_harness_session::store_types::ResumeOptions::default(),
            &NoImageEffects,
            &wait,
            &host,
        ));
        let session = match result {
            Ok(session) => session,
            Err(error) => {
                panic!("{marker}: C26_FRESH_PUBLIC_RESUME_FAILED attempt={attempt} err={error:?}")
            }
        };
        assert!(
            session.state() == &projected,
            "{marker}: C26_FULL_STATE_CHANGED attempt={attempt}"
        );
        assert!(session.state().recovery_checkpoint.is_none(), "C26_PENDING_RESURRECTED");
        drop(session);
        if let Some(residue) = forward_residue {
            assert_forward_residue58(&path, residue);
            assert_eq!(
                snapshot(&path).get(Path::new(&residue.name)),
                copied_residue.as_ref(),
                "C58_GENERIC_FORWARD_TEMP_BYTES_AND_STATS_CHANGED"
            );
        } else {
            assert_no_resources_at29(&path);
        }
        verify_image29(&path, expected);
        let counter: u64 = serde_json::from_slice(&std::fs::read(path.join(COUNTER29)).unwrap()).unwrap();
        assert_eq!(counter, expected_counter, "C26_COUNTER_GAP_REUSED");
        if let Some(previous) = first_counter {
            assert_eq!(counter, previous, "C26_REPEAT_RESUME_RESERVED_AGAIN");
        }
        first_counter = Some(counter);
        for name in [MANIFEST_FILE, "permissions.json", "recovery.json"] {
            let value: serde_json::Value = serde_json::from_slice(&std::fs::read(path.join(name)).unwrap()).unwrap();
            if let Some(generation) = value["component_generation"].as_str() {
                assert_eq!(
                    generation,
                    format!("instance-{counter}"),
                    "C26_CONTROL_GENERATION name={name}"
                );
            }
        }
        let recovery: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path.join("recovery.json")).unwrap()).unwrap();
        assert_eq!(recovery["component_generation"], format!("instance-{counter}"));
        assert!(recovery["checkpoint"].is_null());
    }
    assert_eq!(
        snapshot(&fixture.scratch.0),
        protected,
        "C26_PROTECTED_ARTIFACT_CHANGED"
    );
}

#[test]
fn setup29_public_noimage_fixture_and_resume_are_valid() {
    let fixture = fixture29(false);
    let expected = fixture.source_state29();
    drop(block_on(fixture.import29()).expect("SETUP29_NOIMAGE_IMPORT_MUST_SUCCEED"));
    public_resume_copy29(&fixture, &expected, "SETUP29_NOIMAGE_PUBLIC");
}
#[test]
fn setup29_public_image_fixture_and_resume_are_valid() {
    let fixture = fixture29(true);
    let expected = with_payload29(fixture.source_state29());
    drop(block_on(fixture.import29()).expect("SETUP29_IMAGE_IMPORT_MUST_SUCCEED"));
    public_resume_copy29(&fixture, &expected, "SETUP29_IMAGE_PUBLIC");
}
fn late_drop29(image: bool, cut: Cut) {
    let fixture = fixture29(image);
    let expected = fixture.source_state29();
    let old = fixture.old_controls29();
    fixture.seen.lock().unwrap().faults = Faults::paused(cut);
    let mut future = Box::pin(fixture.import29());
    pause_once(future.as_mut());
    assert_eq!(fixture.seen.lock().unwrap().hit, 1, "SETUP29_LATE_CONTROL_NOT_REACHED");
    assert_eq!(fixture.schema(), 7);
    let before = snapshot(&fixture.scratch.0);
    drop(future);
    assert_eq!(snapshot(&fixture.scratch.0), before, "C26_DROP_MUTATION");
    fixture.heal();
    assert_eq!(snapshot(&fixture.scratch.0), before, "C26_HEAL_MUTATION");
    assert_eq!(fixture.counter29(), 1, "SETUP29_FIRST_RESERVATION");
    public_resume_copy46(&fixture, &expected, "C38_PUBLIC_FIRST_LATE", 2);
    fixture.recover();
    assert_eq!(fixture.counter29(), 1, "C26_ROLLBACK_REUSED_COUNTER");
    public_resume_copy29(&fixture, &expected, "C26_LATE_DROP");
    assert!(fixture.old_controls29() == old, "C26_CONTROL_PREIMAGES_NOT_RESTORED");
    fixture.assert_settled29();
    let stable = snapshot(&fixture.scratch.0);
    fixture.recover();
    assert_eq!(snapshot(&fixture.scratch.0), stable, "C26_REPEAT_ROLLBACK_MUTATION");
}
#[test]
fn late_recovery_rename_drop_noimage_resumes_publicly() {
    late_drop29(false, Cut::RecoveryRename);
}
#[test]
fn late_recovery_synced_drop_noimage_resumes_publicly() {
    late_drop29(false, Cut::RecoverySynced);
}
#[test]
fn late_recovery_rename_drop_image_resumes_publicly() {
    late_drop29(true, Cut::RecoveryRename);
}
#[test]
fn late_recovery_synced_drop_image_resumes_publicly() {
    late_drop29(true, Cut::RecoverySynced);
}
#[test]
fn late_permission_rename_drop_image_resumes_publicly() {
    late_drop29(true, Cut::PermissionRename);
}
#[test]
fn late_permission_synced_drop_image_resumes_publicly() {
    late_drop29(true, Cut::PermissionSynced);
}

fn late_error29(image: bool, phase: bool) {
    let fixture = fixture29(image);
    let expected = fixture.source_state29();
    let old = fixture.old_controls29();
    {
        let mut seen = fixture.seen.lock().unwrap();
        seen.fail_late_metadata = !phase;
        seen.fail_phase_notwritten = phase;
    }
    let result = block_on(fixture.import29());
    assert!(
        fixture.seen.lock().unwrap().late_failure_fired,
        "SETUP29_PRIMARY_NOT_REACHED"
    );
    assert!(
        matches!(result, Err(ConversationStorageError::Durable(trogonai_harness_host::private_state::DurableError::NotWritten(HostFailureError::Other(ref message)))) if message == "import29-before-rename-primary"),
        "C26_ORIGINAL_PRIMARY_REPLACED"
    );
    fixture.heal();
    public_resume_copy46(
        &fixture,
        &expected,
        "C38_AFTER_IMPORT_RETURN_LATE_ERROR",
        fixture.counter29() + 1,
    );
    fixture.recover();
    public_resume_copy29(&fixture, &expected, "C26_LATE_ERROR");
    assert!(fixture.old_controls29() == old, "C26_ERROR_CONTROLS_NOT_RESTORED");
    assert_eq!(fixture.counter29(), 1);
    fixture.assert_settled29();
}
#[test]
fn late_metadata_notwritten_noimage_resumes_publicly() {
    late_error29(false, false);
}
#[test]
fn late_metadata_notwritten_image_resumes_publicly() {
    late_error29(true, false);
}
#[test]
fn late_phase_notwritten_noimage_resumes_publicly() {
    late_error29(false, true);
}
#[test]
fn late_phase_notwritten_image_resumes_publicly() {
    late_error29(true, true);
}

fn release29(image: bool) {
    let fixture = fixture29(image);
    let expected = with_payload29(fixture.source_state29());
    fixture.seen.lock().unwrap().faults = Faults::paused(Cut::RecoverySynced);
    let mut future = Box::pin(fixture.import29());
    pause_once(future.as_mut());
    fixture.heal();
    let session = block_on(future).expect("CONTROL29_RELEASE_MUST_COMPLETE");
    assert!(session.state() == &expected, "CONTROL29_RELEASE_FULL_STATE");
    drop(session);
    fixture.assert_settled29();
    public_resume_copy29(&fixture, &expected, "CONTROL29_RELEASE_PUBLIC");
}
#[test]
fn release_after_late_control_noimage_commits() {
    release29(false);
}
#[test]
fn release_after_late_control_image_commits() {
    release29(true);
}

fn visible_phase29(image: bool, cut: Cut) {
    let fixture = fixture29(image);
    let expected = with_payload29(fixture.source_state29());
    fixture.seen.lock().unwrap().faults = Faults {
        cut,
        pause: false,
        remove: false,
        restore: false,
    };
    let result = block_on(fixture.import29());
    assert!(
        fixture.seen.lock().unwrap().phase_visible,
        "SETUP29_VISIBLE_COMMITTED_REQUIRED"
    );
    match cut {
        Cut::CommittedRename => assert!(
            matches!(result, Err(ConversationStorageError::Durable(trogonai_harness_host::private_state::DurableError::NotWritten(ref error))) if *error == primary()),
            "C26_VISIBLE_RENAME_PRIMARY"
        ),
        Cut::CommittedSynced => assert!(
            matches!(result, Err(ConversationStorageError::Durable(trogonai_harness_host::private_state::DurableError::Indeterminate(ref error))) if *error == primary()),
            "C26_VISIBLE_SYNC_PRIMARY"
        ),
        _ => unreachable!(),
    }
    let phase: serde_json::Value = serde_json::from_slice(&fixture.bytes(INTENT).unwrap()).unwrap();
    assert_eq!(phase["phase"], "committed");
    fixture.heal();
    public_resume_copy46(&fixture, &expected, "C38_PUBLIC_FIRST_COMMITTED", fixture.counter29());
    fixture.recover();
    fixture.assert_settled29();
    public_resume_copy29(&fixture, &expected, "C26_VISIBLE_PHASE_NEW_STATE");
}
#[test]
fn error_after_visible_committed_rename_noimage_selects_new() {
    visible_phase29(false, Cut::CommittedRename);
}
#[test]
fn error_after_visible_committed_rename_image_selects_new() {
    visible_phase29(true, Cut::CommittedRename);
}
#[test]
fn error_after_visible_committed_sync_noimage_selects_new() {
    visible_phase29(false, Cut::CommittedSynced);
}
#[test]
fn error_after_visible_committed_sync_image_selects_new() {
    visible_phase29(true, Cut::CommittedSynced);
}

#[test]
fn direct_public_import_conflicts_have_no_ancillary_mutation29() {
    for name in [
        OLD_BACKUP,
        "session.v3.backup",
        INTENT,
        BACKUP,
        PREIMAGES29[0],
        PREIMAGES29[1],
        "authority.pending.json",
        "commit.pending.json",
        "publication.pending.json",
        "events.v4.tmp",
        WRITE46,
    ] {
        let fixture = fixture29(false);
        let input = block_on(load_schema_v3_read_only(
            fixture.store.handle().as_ref(),
            &SessionId::new(ID).unwrap(),
        ))
        .unwrap();
        let canonical = trogonai_harness_session::migration::build_migration_canonical(
            &input.state,
            trogonai_harness_session::stored_session::SchemaVersion::V2,
            b"{}",
            &FixedEntropy::zeroed(),
        )
        .unwrap();
        let conflict = if name == "authority.pending.json" {
            canonical.intent.as_bytes()
        } else {
            b"{}"
        };
        block_on(fixture.store.replace(&leaf(name), conflict)).unwrap();
        let writable = fixture.locked();
        let before = snapshot(&fixture.scratch.0);
        let result = block_on(import_legacy_snapshot_state(
            writable,
            input.state,
            3,
            input.source_bytes,
            Some(input.generation),
            &fixture.scratch.0,
            &FixedEntropy::zeroed(),
            &Tracer::disabled(),
        ));
        assert!(
            matches!(result, Err(ConversationStorageError::MigrationIncomplete)),
            "C26_PREFLIGHT_DID_NOT_REFUSE name={name}"
        );
        assert_eq!(
            snapshot(&fixture.scratch.0),
            before,
            "C26_PREFLIGHT_ANCILLARY_MUTATION name={name}"
        );
        assert_eq!(fixture.bytes(name).unwrap(), conflict);
        assert!(fixture.bytes(COUNTER29).is_none());
    }
}

fn interrupted29(image: bool, committed: bool) -> (Fixture, State29) {
    let fixture = fixture29(image);
    let expected = if committed {
        with_payload29(fixture.source_state29())
    } else {
        fixture.source_state29()
    };
    fixture.seen.lock().unwrap().faults = Faults::paused(if committed {
        Cut::CommittedSynced
    } else {
        Cut::RecoverySynced
    });
    let mut future = Box::pin(fixture.import29());
    pause_once(future.as_mut());
    drop(future);
    fixture.heal();
    (fixture, expected)
}
fn recancel29(committed: bool) {
    let (control, _) = interrupted29(true, committed);
    control.seen.lock().unwrap().mutations = 0;
    control.recover();
    let total = control.seen.lock().unwrap().mutations;
    assert!(total > 0 && total <= 128, "SETUP29_RECOVERY_MATRIX_BOUND");
    for at in 1..=total {
        let (fixture, expected) = interrupted29(true, committed);
        {
            let mut seen = fixture.seen.lock().unwrap();
            seen.mutations = 0;
            seen.mutation_pause_at = Some(at);
        }
        let writable = fixture.locked();
        let mut future = Box::pin(recover_interrupted_legacy_import(&writable));
        pause_once(future.as_mut());
        let before = snapshot(&fixture.scratch.0);
        drop(future);
        drop(writable);
        assert_eq!(
            snapshot(&fixture.scratch.0),
            before,
            "C26_RECOVERY_DROP_MUTATION at={at}"
        );
        fixture.heal();
        let counter = fixture.counter29() + u64::from(!committed);
        public_resume_copy46(&fixture, &expected, "C38_PUBLIC_FIRST_RECANCEL_PHASE", counter);
        fixture.recover();
        fixture.assert_settled29();
        public_resume_copy29(&fixture, &expected, "C26_RECANCEL_PUBLIC_RESUME");
    }
}
#[test]
fn rollback_recancellation_at_each_namespace_mutation_resumes_publicly29() {
    recancel29(false);
}
#[test]
fn committed_cleanup_recancellation_at_each_namespace_mutation_resumes_publicly29() {
    recancel29(true);
}

#[test]
fn partial_preimage_capture_drop_is_recoverable29() {
    let fixture = fixture29(true);
    let expected = fixture.source_state29();
    let old = fixture.old_controls29();
    fixture.seen.lock().unwrap().faults = Faults::paused(Cut::PreimageRename);
    let mut future = Box::pin(fixture.import29());
    pause_once(future.as_mut());
    let before = snapshot(&fixture.scratch.0);
    drop(future);
    assert_eq!(snapshot(&fixture.scratch.0), before);
    fixture.heal();
    public_resume_copy46(
        &fixture,
        &expected,
        "C38_PUBLIC_FIRST_CAPTURING",
        fixture.counter29() + 1,
    );
    fixture.recover();
    assert_eq!(fixture.old_controls29(), old);
    fixture.assert_settled29();
    public_resume_copy29(&fixture, &expected, "C26_CAPTURE_PUBLIC_RESUME");
}

#[test]
fn capture_actual_late_control29_artifacts() {
    for (image, cut, label) in [
        (false, Cut::RecoveryRename, "late_recovery_rename_noimage"),
        (false, Cut::RecoverySynced, "late_recovery_sync_noimage"),
        (true, Cut::RecoveryRename, "late_recovery_rename_image"),
        (true, Cut::RecoverySynced, "late_recovery_sync_image"),
        (true, Cut::PermissionRename, "late_permission_rename_image"),
        (true, Cut::PermissionSynced, "late_permission_sync_image"),
        (false, Cut::CommittedSynced, "committed_visible_noimage"),
        (true, Cut::CommittedSynced, "committed_visible_image"),
    ] {
        let fixture = fixture29(image);
        fixture.seen.lock().unwrap().faults = Faults::paused(cut);
        let mut future = Box::pin(fixture.import29());
        pause_once(future.as_mut());
        drop(future);
        fixture.heal();
        fixture.export(label);
    }
    for (image, label) in [
        (false, "late_phase_notwritten_noimage"),
        (true, "late_phase_notwritten_image"),
    ] {
        let fixture = fixture29(image);
        fixture.seen.lock().unwrap().fail_phase_notwritten = true;
        let result = block_on(fixture.import29());
        assert!(
            result.is_err() && fixture.seen.lock().unwrap().late_failure_fired,
            "SETUP29_PHASE_NOTWRITTEN"
        );
        fixture.heal();
        fixture.export(label);
    }
}

impl trogonai_harness_session::recover_copy::RecoveredSnapshots for NoImageEffects {
    fn copy(
        &self,
        _: &Path,
        _: &trogonai_harness_types::ImageAttachment,
    ) -> Result<trogonai_harness_types::ImageAttachment, trogonai_harness_images::SnapshotUnavailableError> {
        panic!("C26_UNSETTLED_COPY_ATTEMPTED_SNAPSHOT_EFFECT")
    }
}
#[async_trait]
impl trogonai_harness_session::recover_copy::RecoveredReplay for NoImageEffects {
    async fn reads_through(
        &self,
        _: &mut trogonai_harness_session::child_store::SessionChildCapability,
        _: &trogonai_harness_types::CommandOutputReplayDescriptor,
    ) -> bool {
        panic!("C26_UNSETTLED_COPY_ATTEMPTED_REPLAY_EFFECT")
    }
}

#[test]
fn unsettled_current_reader_recognition_is_separate_from_load_and_copy29() {
    for committed in [false, true] {
        let (fixture, _) = interrupted29(false, committed);
        let protected = snapshot(&fixture.scratch.0);
        let id = SessionId::new(ID).unwrap();
        assert!(
            block_on(trogonai_harness_session::conversation_storage::read_conversation_metadata(&fixture.store))
                .unwrap()
                .is_some(),
            "C26_METADATA_RECOGNITION_LOST"
        );
        assert!(
            matches!(
                block_on(load_conversation_state_if_present(&fixture.store, &id)),
                Err(ConversationStorageError::MigrationIncomplete)
            ),
            "C26_UNSETTLED_AGGREGATE_ADMITTED"
        );
        let scratch = Scratch::new();
        let path = scratch.0.join(ID);
        copy_private_tree(&fixture.scratch.0, &path);
        let (admission_store, admission_seen) = observed_admission_store69(&scratch.0);
        let store = SessionStore::new(
            SessionsRoot::over(admission_store, &scratch.0, OpenMode::Writable),
            WorkspaceRoot::new("/work/repo").unwrap(),
            Arc::new(PublicSettings),
        );
        let fixed = FixedClock::new();
        let clock: Arc<dyn trogonai_harness_host::Clock> = Arc::new(fixed.clone());
        let timer: Arc<dyn trogonai_harness_host::Timer> = Arc::new(FixedTimer::on(fixed));
        let entropy = FixedEntropy::zeroed();
        let cancel = CancelToken::new();
        let tracer = Arc::new(Tracer::disabled());
        let host = trogonai_harness_session::writable::SessionHost {
            clock: &clock,
            timer: timer.as_ref(),
            entropy: &entropy,
            cancel: &cancel,
            tracer: &tracer,
        };
        let wait = trogonai_harness_session::latest_publish::HeldCommitWait {
            within: Duration::from_secs(2),
            clock: clock.clone(),
            timer: timer.clone(),
            cancel: cancel.clone(),
        };
        let mut before = snapshot(&path);
        let list = block_on(trogonai_harness_session::listing::scan(
            &store,
            trogonai_harness_session::discovery::DiscoveryMode::ReadOnlyList,
            &host,
        ));
        assert!(
            list.summaries.iter().any(|summary| summary.id == id),
            "CHARACTERIZATION29_COMPLETE_UNSETTLED_ARCHIVE_IS_LISTABLE"
        );
        assert_snapshot_equal69(&snapshot(&path), &before, "C70_READ_ONLY_LIST_MUTATED");
        assert!(admission_seen.lock().unwrap().permissions69.is_empty());
        assert!(
            block_on(store.load_read_only(
                &id,
                &trogonai_harness_session::store_types::ResumeOptions::default(),
                &host
            ))
            .is_err(),
            "C26_LISTING_MUST_NOT_GRANT_LOADABILITY"
        );
        assert_snapshot_equal69(&snapshot(&path), &before, "C70_READ_ONLY_LOAD_MUTATED");
        assert!(admission_seen.lock().unwrap().permissions69.is_empty());
        assert!(
            block_on(store.recover_session_copy(
                &id,
                &trogonai_harness_session::log::Options::default(),
                &trogonai_harness_session::recover_copy::RecoverySupport {
                    snapshots: &NoImageEffects,
                    replay: &NoImageEffects
                },
                &wait,
                &host
            ))
            .is_err(),
            "C26_UNSETTLED_FULL_COPY_ADMITTED"
        );
        assert_admission_snapshot70(
            &snapshot(&path),
            &mut before,
            &admission_seen,
            "C26_READ_LIST_COPY_MUTATED_UNSETTLED_SOURCE",
        );
        assert_eq!(
            std::fs::read_dir(&scratch.0)
                .unwrap()
                .filter(|entry| entry.as_ref().unwrap().file_type().unwrap().is_dir())
                .count(),
            1,
            "C26_UNSETTLED_COPY_PUBLISHED_DESTINATION"
        );
        assert_eq!(
            snapshot(&fixture.scratch.0),
            protected,
            "C26_CURRENT_READER_CHANGED_PROTECTED_ARTIFACT"
        );
    }
}

#[test]
fn control_preimages_larger_than_intent_budget_are_not_embedded29() {
    let fixture = fixture29(false);
    let expected = fixture.source_state29();
    let bytes = serde_json::to_vec(
        &serde_json::json!({"conversation_seq":0,"checkpoint":null,"legacy_padding":"x".repeat(512 * 1024)}),
    )
    .unwrap();
    block_on(fixture.store.replace(&leaf("recovery.json"), &bytes)).unwrap();
    let old = fixture.old_controls29();
    fixture.seen.lock().unwrap().faults = Faults::paused(Cut::RecoverySynced);
    let mut future = Box::pin(fixture.import29());
    pause_once(future.as_mut());
    assert!(fixture.bytes(INTENT).unwrap().len() <= 397_312);
    drop(future);
    fixture.heal();
    fixture.recover();
    public_resume_copy29(&fixture, &expected, "C26_LARGE_CONTROL_PUBLIC_RESUME");
    assert!(fixture.old_controls29() == old, "C26_LARGE_PREIMAGE_CHANGED");
}

#[test]
fn unrelated_live_control_after_capture_refuses_recovery_without_mutation29() {
    let (fixture, _) = interrupted29(false, false);
    block_on(fixture.store.replace(
        &leaf("recovery.json"),
        b"{\"conversation_seq\":999,\"checkpoint\":null,\"component_generation\":\"instance-2\"}",
    ))
    .unwrap();
    let writable = fixture.locked();
    let before = snapshot(&fixture.scratch.0);
    assert!(
        matches!(
            block_on(recover_interrupted_legacy_import(&writable)),
            Err(ConversationStorageError::MigrationIncomplete)
        ),
        "C26_UNRELATED_CONTROL_OVERWRITTEN"
    );
    assert_eq!(
        snapshot(&fixture.scratch.0),
        before,
        "C26_UNRELATED_CONTROL_RECOVERY_MUTATION"
    );
}

#[test]
fn missing_or_changed_owned_preimage_refuses_recovery_without_mutation29() {
    for missing in [false, true] {
        let (fixture, _) = interrupted29(true, false);
        assert!(
            fixture.bytes(PREIMAGES29[1]).is_some(),
            "SETUP29_NEW_RESOURCE_PROTOCOL_REQUIRED"
        );
        if missing {
            block_on(fixture.store.handle().remove_child(&leaf(PREIMAGES29[1]))).unwrap();
        } else {
            block_on(fixture.store.replace(&leaf(PREIMAGES29[1]), b"{\"unrelated\":true}")).unwrap();
        }
        let writable = fixture.locked();
        let before = snapshot(&fixture.scratch.0);
        assert!(
            matches!(
                block_on(recover_interrupted_legacy_import(&writable)),
                Err(ConversationStorageError::MigrationIncomplete)
            ),
            "C26_PREIMAGE_NOT_VERIFIED"
        );
        assert_eq!(
            snapshot(&fixture.scratch.0),
            before,
            "C26_BAD_PREIMAGE_RECOVERY_MUTATION"
        );
    }
}

#[test]
fn schema3_future_control_still_refuses_before_counter_or_staging29() {
    let fixture = fixture29(false);
    block_on(fixture.store.replace(
        &leaf("recovery.json"),
        b"{\"conversation_seq\":0,\"checkpoint\":null,\"component_generation\":\"instance-1\"}",
    ))
    .unwrap();
    let _held = fixture.locked();
    let before = snapshot(&fixture.scratch.0);
    drop(_held);
    let result = block_on(fixture.import29());
    assert!(
        matches!(result, Err(ConversationStorageError::InvalidMetadata)),
        "C26_AHEAD_CONTROL_REFUSAL_WEAKENED"
    );
    assert_eq!(snapshot(&fixture.scratch.0), before, "C26_AHEAD_CONTROL_MUTATED");
}

fn control_restore_error29(image: bool, control: &'static str) {
    let fixture = fixture29(image);
    let expected = fixture.source_state29();
    let old = fixture.old_controls29();
    {
        let mut seen = fixture.seen.lock().unwrap();
        seen.fail_late_metadata = true;
        seen.fail_control_restore = Some(control);
    }
    let result = block_on(fixture.import29());
    assert!(
        matches!(result, Err(ConversationStorageError::Durable(trogonai_harness_host::private_state::DurableError::NotWritten(HostFailureError::Other(ref message)))) if message == "import29-before-rename-primary"),
        "C26_CONTROL_RESTORE_REPLACED_PRIMARY"
    );
    assert_eq!(fixture.schema(), 7, "C26_METADATA_DOWNGRADED_BEFORE_CONTROL_RESTORE");
    assert_eq!(
        fixture.seen.lock().unwrap().downgrade_attempts,
        0,
        "C26_CONTROL_FAILURE_PERMITTED_DOWNGRADE"
    );
    assert!(
        fixture.bytes(INTENT).is_some() && fixture.bytes("authority.pending.json").is_some(),
        "C26_CONTROL_FAILURE_LOST_FENCE"
    );
    fixture.heal();
    public_resume_copy46(
        &fixture,
        &expected,
        "C38_PUBLIC_FIRST_CONTROL_RESTORE_ERROR",
        fixture.counter29() + 1,
    );
    fixture.recover();
    public_resume_copy29(&fixture, &expected, "C26_CONTROL_RESTORE_RETRY");
    assert!(fixture.old_controls29() == old, "C26_CONTROL_RESTORE_BYTES");
}
#[test]
fn permission_restore_error_noimage_preserves_primary_and_fence29() {
    control_restore_error29(false, "permissions.json");
}
#[test]
fn recovery_restore_error_noimage_preserves_primary_and_fence29() {
    control_restore_error29(false, "recovery.json");
}
#[test]
fn permission_restore_error_image_preserves_primary_and_fence29() {
    control_restore_error29(true, "permissions.json");
}
#[test]
fn recovery_restore_error_image_preserves_primary_and_fence29() {
    control_restore_error29(true, "recovery.json");
}

#[test]
fn capture_actual_late_control_restore_failure29_artifact() {
    let fixture = fixture29(true);
    {
        let mut seen = fixture.seen.lock().unwrap();
        seen.fail_late_metadata = true;
        seen.fail_control_restore = Some("recovery.json");
    }
    let result = block_on(fixture.import29());
    assert!(
        result.is_err() && fixture.schema() == 7 && fixture.bytes(INTENT).is_some(),
        "SETUP29_CONTROL_RESTORE_ARTIFACT_REQUIRED"
    );
    fixture.heal();
    fixture.export("rollback_late_control_restore");
}

#[test]
fn consumed_counter_gap_is_preserved_through_late_rollback29() {
    let fixture = fixture29(false);
    let expected = fixture.source_state29();
    block_on(fixture.store.replace(&leaf(COUNTER29), b"9")).unwrap();
    fixture.seen.lock().unwrap().faults = Faults::paused(Cut::RecoverySynced);
    let mut future = Box::pin(fixture.import29());
    pause_once(future.as_mut());
    drop(future);
    fixture.heal();
    assert_eq!(fixture.counter29(), 10, "SETUP29_GAP_RESERVATION");
    fixture.recover();
    assert_eq!(fixture.counter29(), 10, "C26_ROLLBACK_ERASED_GAP");
    public_resume_copy29(&fixture, &expected, "C26_GAP_PUBLIC_RESUME");
}

const WRITE46: &str = "control.import-v7.write";
#[derive(Clone, Copy, PartialEq, Eq)]
enum FileCut46 {
    Created,
    Partial,
    Full,
    Synced,
}
struct FileFault46 {
    target: &'static str,
    cut: FileCut46,
    fail: bool,
    fail_remove: bool,
    leaf: Option<String>,
    hit: u32,
    delegated: usize,
    intended58: usize,
    forward58: Option<ForwardPoint58>,
}
struct NativeFile46 {
    inner: Box<dyn PrivateFileHandle>,
    seen: Arc<Mutex<Observations>>,
}
impl FaultDir {
    async fn wrap_file46(
        &self,
        base: &str,
        physical: &LeafName,
        file: Box<dyn PrivateFileHandle>,
    ) -> Result<Box<dyn PrivateFileHandle>, HostFailureError> {
        let armed = self
            .seen
            .lock()
            .unwrap()
            .file46
            .as_ref()
            .is_some_and(|fault| fault.hit == 0);
        if !armed {
            return Ok(file);
        }
        let target = if base == WRITE46 {
            let intent = self
                .inner
                .open_child_file(&leaf(INTENT))
                .await?
                .expect("SETUP57_ARMED_FIXED_RESOURCE_REQUIRES_INTENT");
            let value: serde_json::Value = serde_json::from_slice(&intent.read_all(397_312).await?).unwrap();
            match value["resource"]["target"].as_str() {
                Some("metadata_preimage") => "metadata.import-v7.preimage",
                Some("permissions_preimage") => PREIMAGES29[0],
                Some("recovery_preimage") => PREIMAGES29[1],
                Some("permissions") => "permissions.json",
                Some("recovery") => "recovery.json",
                Some("metadata") => MANIFEST_FILE,
                _ => panic!("SETUP46_RESOURCE_TARGET_NOT_RECORDED"),
            }
        } else {
            base
        };
        let forward = {
            let seen = self.seen.lock().unwrap();
            seen.file46.as_ref().and_then(|fault| {
                (fault.target == target && fault.hit == 0)
                    .then_some(fault.forward58)
                    .flatten()
            })
        };
        if let Some(point) = forward {
            let intent = self
                .inner
                .open_child_file(&leaf(INTENT))
                .await?
                .expect("SETUP58_FORWARD_WRITE_REQUIRES_DURABLE_INTENT");
            let value: serde_json::Value = serde_json::from_slice(&intent.read_all(397_312).await?).unwrap();
            if !point.matches(&value) {
                return Ok(file);
            }
        }
        let selected = {
            let mut seen = self.seen.lock().unwrap();
            if let Some(fault) = seen.file46.as_mut() {
                if fault.target == target && fault.hit == 0 {
                    fault.leaf = Some(physical.as_str().to_owned());
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if selected {
            let wrapped = NativeFile46 {
                inner: file,
                seen: self.seen.clone(),
            };
            wrapped.boundary46(FileCut46::Created, 0).await?;
            Ok(Box::new(wrapped))
        } else {
            Ok(file)
        }
    }
}
impl NativeFile46 {
    async fn boundary46(&self, cut: FileCut46, delegated: usize) -> Result<(), HostFailureError> {
        let active = {
            let mut seen = self.seen.lock().unwrap();
            if let Some(fault) = seen.file46.as_mut() {
                if fault.cut == cut && fault.hit == 0 {
                    fault.hit += 1;
                    fault.delegated = delegated;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if active {
            poll_fn(|cx| {
                let mut seen = self.seen.lock().unwrap();
                let Some(fault) = seen.file46.as_ref() else {
                    return Poll::Ready(Ok(()));
                };
                if fault.fail {
                    return Poll::Ready(Err(HostFailureError::Other("capture46-fill-primary".into())));
                }
                seen.waiter = Some(cx.waker().clone());
                Poll::Pending
            })
            .await?;
        }
        Ok(())
    }
}
#[async_trait]
impl PrivateFileHandle for NativeFile46 {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        self.inner.stat().await
    }
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        self.inner.set_permissions(mode).await
    }
    async fn read_all(&self, cap: usize) -> Result<Vec<u8>, HostFailureError> {
        self.inner.read_all(cap).await
    }
    async fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, HostFailureError> {
        self.inner.read_range(offset, len).await
    }
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), HostFailureError> {
        if let Some(fault) = self.seen.lock().unwrap().file46.as_mut() {
            fault.intended58 = bytes.len();
        }
        let partial = self
            .seen
            .lock()
            .unwrap()
            .file46
            .as_ref()
            .is_some_and(|f| f.cut == FileCut46::Partial && f.hit == 0);
        if partial {
            assert!(bytes.len() > 1, "SETUP58_PARTIAL_REQUIRES_NONTRIVIAL_IMAGE");
            let count = (bytes.len() / 2).clamp(1, 8192);
            self.inner.write_all(&bytes[..count]).await?;
            self.boundary46(FileCut46::Partial, count).await?;
        }
        self.inner.write_all(bytes).await?;
        self.boundary46(FileCut46::Full, bytes.len()).await
    }
    async fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), HostFailureError> {
        if let Some(fault) = self.seen.lock().unwrap().file46.as_mut() {
            fault.intended58 = bytes.len();
        }
        let partial = self
            .seen
            .lock()
            .unwrap()
            .file46
            .as_ref()
            .is_some_and(|fault| fault.cut == FileCut46::Partial && fault.hit == 0);
        if partial {
            assert!(bytes.len() > 1, "a partial resource needs nontrivial source bytes");
            let count = (bytes.len() / 2).clamp(1, 8192);
            self.inner.write_at(offset, &bytes[..count]).await?;
            self.boundary46(FileCut46::Partial, count).await?;
        }
        self.inner.write_at(offset, bytes).await?;
        self.boundary46(FileCut46::Full, bytes.len()).await
    }
    async fn set_length(&mut self, len: u64) -> Result<(), HostFailureError> {
        self.inner.set_length(len).await
    }
    async fn sync(&self) -> Result<(), HostFailureError> {
        self.inner.sync().await?;
        self.boundary46(
            FileCut46::Synced,
            usize::try_from(self.inner.stat().await?.size).unwrap(),
        )
        .await
    }
    async fn try_lock(&self) -> Result<bool, HostFailureError> {
        self.inner.try_lock().await
    }
    fn unlock(&self) {
        self.inner.unlock();
    }
}
fn arm_file46(fixture: &Fixture, target: &'static str, cut: FileCut46, fail: bool, fail_remove: bool) {
    fixture.seen.lock().unwrap().file46 = Some(FileFault46 {
        target,
        cut,
        fail,
        fail_remove,
        leaf: None,
        hit: 0,
        delegated: 0,
        intended58: 0,
        forward58: None,
    });
}
fn large_capture46() -> (Fixture, State29) {
    let fixture = fixture29(true);
    let expected = fixture.source_state29();
    let bytes = serde_json::to_vec(
        &serde_json::json!({"conversation_seq":0,"checkpoint":null,"legacy_padding":"x".repeat(512*1024)}),
    )
    .unwrap();
    assert!(
        bytes.len() > 397_312 && bytes.len() < 1024 * 1024,
        "SETUP46_MODEST_RESOURCE_SIZE"
    );
    block_on(fixture.store.replace(&leaf("recovery.json"), &bytes)).unwrap();
    assert!(fixture.source_state29() == expected, "SETUP46_PADDED_SOURCE_STATE");
    (fixture, expected)
}
fn assert_file_hit46(fixture: &Fixture) -> String {
    let seen = fixture.seen.lock().unwrap();
    let fault = seen.file46.as_ref().unwrap();
    assert_eq!(fault.hit, 1, "SETUP46_ACTUAL_NATIVE_FILE_NOT_REACHED");
    assert!(fault.delegated > 0, "SETUP46_NATIVE_WRITE_NOT_DELEGATED");
    let name = fault.leaf.clone().unwrap();
    assert_eq!(
        fixture.bytes(&name).unwrap().len(),
        fault.delegated,
        "SETUP46_PHYSICAL_BYTES_REQUIRED"
    );
    name
}
fn capture_drop46(cut: FileCut46) {
    let (fixture, expected) = large_capture46();
    let old = fixture.old_controls29();
    arm_file46(&fixture, PREIMAGES29[1], cut, false, false);
    let mut future = Box::pin(fixture.import29());
    pause_once(future.as_mut());
    assert_file_hit46(&fixture);
    let before = snapshot(&fixture.scratch.0);
    drop(future);
    assert_eq!(snapshot(&fixture.scratch.0), before, "C38_FILE_DROP_MUTATION");
    assert_eq!(fixture.old_controls29(), old, "C38_CAPTURE_TOUCHED_LIVE_CONTROLS");
    assert_eq!(fixture.counter29(), 0, "C38_CAPTURE_RESERVED_EARLY");
    fixture.heal();
    public_resume_copy46(&fixture, &expected, "C38_CAPTURE_PUBLIC_FIRST", 1);
    fixture.recover();
    assert_eq!(fixture.old_controls29(), old, "C38_CAPTURE_OLD_CONTROLS_CHANGED");
    assert_no_resources_at29(&fixture.scratch.0);
    fixture.recover();
    public_resume_copy29(&fixture, &expected, "C38_CAPTURE_MANUAL_CONTROL");
}
#[test]
fn capture_partial_actual_native_write_public_first46() {
    capture_drop46(FileCut46::Partial);
}
#[test]
fn capture_full_actual_native_write_public_first46() {
    capture_drop46(FileCut46::Full);
}
#[test]
fn capture_actual_native_file_sync_public_first46() {
    capture_drop46(FileCut46::Synced);
}
#[test]
fn capture_fill_primary_and_failed_discard_remain_accounted46() {
    let (fixture, expected) = large_capture46();
    let old = fixture.old_controls29();
    arm_file46(&fixture, PREIMAGES29[1], FileCut46::Partial, true, true);
    let result = block_on(fixture.import29());
    assert!(
        matches!(result, Err(ConversationStorageError::Durable(trogonai_harness_host::private_state::DurableError::NotWritten(HostFailureError::Other(ref m)))) if m == "capture46-fill-primary"),
        "C38_SECONDARY_REPLACED_PRIMARY"
    );
    assert_file_hit46(&fixture);
    assert_eq!(fixture.old_controls29(), old);
    assert!(fixture.bytes(INTENT).is_some(), "C38_FILL_LOST_INTENT");
    let writable = fixture.locked();
    let failed_before = snapshot(&fixture.scratch.0);
    assert!(
        block_on(recover_interrupted_legacy_import(&writable)).is_err(),
        "C38_FAILED_DISCARD_RETIRED_OWNERSHIP"
    );
    assert!(
        fixture.seen.lock().unwrap().remove_hit46 > 0,
        "SETUP46_DISCARD_FAILURE_NOT_REACHED"
    );
    assert!(fixture.bytes(INTENT).is_some(), "C38_FAILED_DISCARD_LOST_INTENT");
    assert_eq!(
        snapshot(&fixture.scratch.0),
        failed_before,
        "C38_FAILED_CLEANUP_MUTATED"
    );
    assert_eq!(fixture.counter29(), 0, "C38_FAILED_CAPTURE_CONSUMED_COUNTER");
    drop(writable);
    fixture.heal();
    public_resume_copy46(&fixture, &expected, "C38_FAILED_DISCARD_PUBLIC_FIRST", 1);
    fixture.recover();
    assert_no_resources_at29(&fixture.scratch.0);
}
#[test]
fn capture_cleanup_recancellation_keeps_accounting46() {
    let (fixture, expected) = large_capture46();
    arm_file46(&fixture, PREIMAGES29[1], FileCut46::Partial, false, false);
    let mut future = Box::pin(fixture.import29());
    pause_once(future.as_mut());
    assert_file_hit46(&fixture);
    drop(future);
    fixture.heal();
    fixture.seen.lock().unwrap().remove_pause46 = true;
    let writable = fixture.locked();
    let mut recovery = Box::pin(recover_interrupted_legacy_import(&writable));
    pause_once(recovery.as_mut());
    assert_eq!(
        fixture.seen.lock().unwrap().remove_hit46,
        1,
        "SETUP46_RESOURCE_REMOVE_CUT"
    );
    let before = snapshot(&fixture.scratch.0);
    drop(recovery);
    drop(writable);
    assert_eq!(snapshot(&fixture.scratch.0), before, "C38_CLEANUP_RECANCEL_MUTATION");
    assert!(fixture.bytes(INTENT).is_some(), "C38_CLEANUP_RETIRED_TOO_EARLY");
    fixture.heal();
    public_resume_copy46(&fixture, &expected, "C38_CLEANUP_PUBLIC_FIRST", 1);
    fixture.recover();
    assert_no_resources_at29(&fixture.scratch.0);
}
fn restoration_drop46(cut: FileCut46) {
    let (fixture, expected) = large_capture46();
    fixture.seen.lock().unwrap().faults = Faults::paused(Cut::RecoverySynced);
    let mut import = Box::pin(fixture.import29());
    pause_once(import.as_mut());
    drop(import);
    fixture.heal();
    arm_file46(&fixture, "recovery.json", cut, false, false);
    let writable = fixture.locked();
    let mut recovery = Box::pin(recover_interrupted_legacy_import(&writable));
    pause_once(recovery.as_mut());
    assert_file_hit46(&fixture);
    let before = snapshot(&fixture.scratch.0);
    drop(recovery);
    drop(writable);
    assert_eq!(snapshot(&fixture.scratch.0), before);
    assert_eq!(fixture.schema(), 7, "C38_PARTIAL_RESTORE_DOWNGRADED_METADATA");
    fixture.heal();
    public_resume_copy46(&fixture, &expected, "C38_PARTIAL_RESTORE_PUBLIC_FIRST", 2);
    fixture.recover();
    assert_no_resources_at29(&fixture.scratch.0);
}
#[test]
fn partial_large_restoration_public_first46() {
    restoration_drop46(FileCut46::Partial);
}
#[test]
fn full_large_restoration_public_first46() {
    restoration_drop46(FileCut46::Full);
}
#[test]
fn synced_large_restoration_public_first46() {
    restoration_drop46(FileCut46::Synced);
}

#[test]
fn changed_and_symlink_capture_resource_refuse_without_mutation46() {
    for symlink in [false, true] {
        let (fixture, _) = large_capture46();
        arm_file46(&fixture, PREIMAGES29[1], FileCut46::Partial, false, false);
        let mut import = Box::pin(fixture.import29());
        pause_once(import.as_mut());
        let name = assert_file_hit46(&fixture);
        drop(import);
        fixture.heal();
        let unrelated = fixture.scratch.0.join("unrelated-control46");
        std::fs::write(&unrelated, b"untouched unrelated content").unwrap();
        if symlink {
            std::fs::remove_file(fixture.scratch.0.join(&name)).unwrap();
            std::os::unix::fs::symlink("unrelated-control46", fixture.scratch.0.join(&name)).unwrap();
        } else {
            block_on(fixture.store.replace(&leaf(&name), b"unrelated changed resource")).unwrap();
        }
        public_refusal_copy46(&fixture);
        let writable = fixture.locked();
        // Snapshot the symlink itself without following it; general snapshot intentionally refuses links.
        let before = snapshot_links46(&fixture.scratch.0);
        assert!(
            block_on(recover_interrupted_legacy_import(&writable)).is_err(),
            "C38_FOREIGN_RESOURCE_ADOPTED"
        );
        assert_eq!(
            snapshot_links46(&fixture.scratch.0),
            before,
            "C38_FOREIGN_RESOURCE_MUTATED"
        );
        assert_eq!(std::fs::read(unrelated).unwrap(), b"untouched unrelated content");
        if symlink {
            assert_eq!(
                std::fs::read_link(fixture.scratch.0.join(&name)).unwrap(),
                PathBuf::from("unrelated-control46")
            );
        }
    }
}
#[test]
fn parked_and_mismatched_direct_import_have_no_effect46() {
    for parked in [false, true] {
        let fixture = fixture29(true);
        let input = block_on(load_schema_v3_read_only(
            fixture.store.handle().as_ref(),
            &SessionId::new(ID).unwrap(),
        ))
        .unwrap();
        let mut writable = fixture.locked();
        let mut state = input.state;
        if parked {
            writable.park();
        } else {
            state.id = SessionId::new("other-session46").unwrap();
        }
        let before = snapshot(&fixture.scratch.0);
        let result = block_on(import_legacy_snapshot_state(
            writable,
            state,
            3,
            input.source_bytes,
            Some(input.generation),
            &fixture.scratch.0,
            &FixedEntropy::zeroed(),
            &Tracer::disabled(),
        ));
        if parked {
            assert!(matches!(result, Err(ConversationStorageError::MigrationIncomplete)));
        } else {
            assert!(matches!(result, Err(ConversationStorageError::InvalidMetadata)));
        }
        assert_eq!(snapshot(&fixture.scratch.0), before, "C38_PREFLIGHT_MUTATED");
        assert!(fixture.bytes(COUNTER29).is_none());
    }
}

fn observed_admission_store69(path: &Path) -> (PrivateStore, Arc<Mutex<Observations>>) {
    let mut observations = Observations::new(quiet29());
    observations.observe_permissions69 = true;
    let seen = Arc::new(Mutex::new(observations));
    let store = PrivateStore::new(Arc::new(FaultDir {
        inner: open_private_dir(path).unwrap(),
        seen: seen.clone(),
    }));
    (store, seen)
}
fn assert_admission_snapshot70(
    actual: &BTreeMap<PathBuf, (Vec<u8>, Stat)>,
    expected: &mut BTreeMap<PathBuf, (Vec<u8>, Stat)>,
    seen: &Arc<Mutex<Observations>>,
    marker: &str,
) {
    let calls = std::mem::take(&mut seen.lock().unwrap().permissions69);
    assert_eq!(calls.len(), 1, "SETUP70_ONE_NATIVE_ADMISSION_MODE_CALL");
    let (mode, before, after) = calls[0];
    assert_eq!(mode, Mode::PRIVATE_DIR);
    assert_eq!(before.mode, Mode::PRIVATE_DIR);
    assert_eq!(before.kind, trogonai_harness_host::private_state::FileKind::Directory);
    let root = &mut expected.get_mut(Path::new(".")).unwrap().1;
    assert_eq!(*root, before, "C70_EFFECT_BEFORE_NATIVE_ADMISSION_CALL");
    let mut normalization_only = before;
    normalization_only.changed_ns = after.changed_ns;
    assert_eq!(after, normalization_only, "C70_UNEXPECTED_NATIVE_MODE_EFFECT");
    *root = after;
    assert_snapshot_equal69(actual, expected, marker);
}
fn assert_snapshot_equal69(
    actual: &BTreeMap<PathBuf, (Vec<u8>, Stat)>,
    expected: &BTreeMap<PathBuf, (Vec<u8>, Stat)>,
    marker: &str,
) {
    if actual != expected {
        for name in actual
            .keys()
            .chain(expected.keys())
            .collect::<std::collections::BTreeSet<_>>()
        {
            if actual.get(name) != expected.get(name) {
                match (actual.get(name), expected.get(name)) {
                    (Some((a, sa)), Some((e, se))) => eprintln!(
                        "SNAPSHOT_DIFF69 path={name:?} bytes_equal={} actual_stat={sa:?} expected_stat={se:?}",
                        a == e,
                    ),
                    _ => eprintln!("SNAPSHOT_DIFF69 entry_presence path={name:?}"),
                }
            }
        }
    }
    assert!(actual == expected, "{marker}");
}

fn public_refusal_copy46(fixture: &Fixture) {
    let protected = snapshot_links46(&fixture.scratch.0);
    let scratch = Scratch::new();
    let path = scratch.0.join(ID);
    copy_tree_links46(&fixture.scratch.0, &path);
    let (admission_store, admission_seen) = observed_admission_store69(&scratch.0);
    let store = SessionStore::new(
        SessionsRoot::over(admission_store, &scratch.0, OpenMode::Writable),
        WorkspaceRoot::new("/work/repo").unwrap(),
        Arc::new(PublicSettings),
    );
    let fixed = FixedClock::new();
    let timer: Arc<dyn trogonai_harness_host::Timer> = Arc::new(FixedTimer::on(fixed.clone()));
    let clock: Arc<dyn trogonai_harness_host::Clock> = Arc::new(fixed);
    let entropy = FixedEntropy::zeroed();
    let cancel = CancelToken::new();
    let tracer = Arc::new(Tracer::disabled());
    let host = trogonai_harness_session::writable::SessionHost {
        clock: &clock,
        timer: timer.as_ref(),
        entropy: &entropy,
        cancel: &cancel,
        tracer: &tracer,
    };
    let wait = trogonai_harness_session::latest_publish::HeldCommitWait {
        within: Duration::from_secs(2),
        clock: clock.clone(),
        timer: timer.clone(),
        cancel: cancel.clone(),
    };
    let mut before = snapshot_links46(&path);
    for _ in 0..2 {
        let result = block_on(store.resume_for_write(
            &SessionId::new(ID).unwrap(),
            &trogonai_harness_session::store_types::ResumeOptions::default(),
            &NoImageEffects,
            &wait,
            &host,
        ));
        assert!(
            matches!(
                result,
                Err(trogonai_harness_session::resume::WritableResumeError::Conversation(
                    ConversationStorageError::MigrationIncomplete
                ))
            ),
            "C38_UNRESOLVED_RESOURCE_ADMITTED"
        );
        assert_admission_snapshot70(
            &snapshot_links46(&path),
            &mut before,
            &admission_seen,
            "C38_UNRESOLVED_PUBLIC_MUTATION",
        );
    }
    assert_eq!(
        snapshot_links46(&fixture.scratch.0),
        protected,
        "C26_PROTECTED_ARTIFACT_CHANGED"
    );
}

struct IntentFault46 {
    label: &'static str,
    hit: u32,
}
#[test]
fn visible_nonterminal_intent_errors_preserve_primary_and_public_recovery46() {
    for label in ["capturing", "preparing", "write-witness"] {
        let fixture = fixture29(true);
        let expected = fixture.source_state29();
        fixture.seen.lock().unwrap().intent_fault46 = Some(IntentFault46 { label, hit: 0 });
        let result = block_on(fixture.import29());
        assert_eq!(
            fixture.seen.lock().unwrap().intent_fault46.as_ref().unwrap().hit,
            1,
            "SETUP46_VISIBLE_INTENT_NOT_REACHED"
        );
        assert!(
            matches!(result, Err(ConversationStorageError::Durable(trogonai_harness_host::private_state::DurableError::NotWritten(HostFailureError::Other(ref m)))) if m == "capture46-visible-intent-primary"),
            "C38_VISIBLE_INTENT_PRIMARY_REPLACED"
        );
        fixture.heal();
        public_resume_copy46(
            &fixture,
            &expected,
            "C38_AFTER_IMPORT_RETURN_VISIBLE_NONTERMINAL",
            fixture.counter29() + 1,
        );
        fixture.recover();
        public_resume_copy29(&fixture, &expected, "C38_VISIBLE_NONTERMINAL_MANUAL_CONTROL");
    }
    let (fixture, expected) = interrupted29(true, false);
    fixture.seen.lock().unwrap().intent_fault46 = Some(IntentFault46 {
        label: "restored",
        hit: 0,
    });
    let writable = fixture.locked();
    let result = block_on(recover_interrupted_legacy_import(&writable));
    drop(writable);
    assert_eq!(
        fixture.seen.lock().unwrap().intent_fault46.as_ref().unwrap().hit,
        1,
        "SETUP46_VISIBLE_RESTORED_NOT_REACHED"
    );
    assert!(
        matches!(result, Err(ConversationStorageError::Durable(trogonai_harness_host::private_state::DurableError::NotWritten(HostFailureError::Other(ref m)))) if m == "capture46-visible-intent-primary"),
        "C38_RESTORED_PRIMARY_REPLACED"
    );
    let phase: serde_json::Value = serde_json::from_slice(&fixture.bytes(INTENT).unwrap()).unwrap();
    assert_eq!(phase["phase"], "restored", "SETUP46_RESTORED_MUST_BE_VISIBLE");
    fixture.heal();
    public_resume_copy46(&fixture, &expected, "C38_PUBLIC_FIRST_VISIBLE_RESTORED", 2);
    fixture.recover();
    fixture.assert_settled29();
}
#[test]
fn unreserved_fixed_resource_and_prior_protocol_are_refused46() {
    let fixture = fixture29(false);
    block_on(fixture.store.replace(&leaf(WRITE46), b"unrelated fixed resource")).unwrap();
    let writable = fixture.locked();
    let before = snapshot(&fixture.scratch.0);
    assert!(matches!(
        block_on(recover_interrupted_legacy_import(&writable)),
        Err(ConversationStorageError::MigrationIncomplete)
    ));
    assert_eq!(snapshot(&fixture.scratch.0), before, "C38_ORPHAN_ADOPTED");
    drop(writable);
    for protocol in [
        "canonical_checkpoint_import_controls_v2",
        "canonical_checkpoint_import_v1",
    ] {
        let (fixture, _) = interrupted29(true, false);
        let mut intent: serde_json::Value = serde_json::from_slice(&fixture.bytes(INTENT).unwrap()).unwrap();
        intent["protocol"] = protocol.into();
        block_on(
            fixture
                .store
                .replace(&leaf(INTENT), &serde_json::to_vec(&intent).unwrap()),
        )
        .unwrap();
        let writable = fixture.locked();
        let before = snapshot(&fixture.scratch.0);
        assert!(
            matches!(
                block_on(recover_interrupted_legacy_import(&writable)),
                Err(ConversationStorageError::MigrationIncomplete)
            ),
            "C38_PRIOR_INERT_PROTOCOL_ADOPTED"
        );
        assert_eq!(snapshot(&fixture.scratch.0), before);
    }
}

fn snapshot_links46(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, Stat)> {
    fn visit(root: &Path, relative: &Path, result: &mut BTreeMap<PathBuf, (Vec<u8>, Stat)>) {
        let dir = open_private_dir(&root.join(relative)).unwrap();
        result.insert(relative.join("."), (Vec::new(), block_on(dir.stat()).unwrap()));
        for name in block_on(dir.children()).unwrap() {
            let path = relative.join(name.as_str());
            let stat = block_on(dir.stat_child(&name)).unwrap().unwrap();
            if stat.kind == trogonai_harness_host::private_state::FileKind::Directory {
                visit(root, &path, result);
            } else {
                let bytes = if stat.kind == trogonai_harness_host::private_state::FileKind::Other {
                    std::fs::read_link(root.join(&path))
                        .unwrap()
                        .as_os_str()
                        .as_encoded_bytes()
                        .to_vec()
                } else {
                    let file = block_on(dir.open_child_file(&name)).unwrap().unwrap();
                    block_on(file.read_all(4 * 1024 * 1024)).unwrap()
                };
                result.insert(path, (bytes, stat));
            }
        }
    }
    let mut result = BTreeMap::new();
    visit(root, Path::new(""), &mut result);
    result
}

fn copy_tree_links46(source: &Path, destination: &Path) {
    std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
    std::fs::DirBuilder::new().mode(0o700).create(destination).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        let target = destination.join(entry.file_name());
        if kind.is_dir() {
            copy_tree_links46(&entry.path(), &target);
        } else if kind.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(entry.path()).unwrap(), target).unwrap();
        } else {
            assert!(kind.is_file());
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn public_unsettled_returned_error57(image: bool, write_witness: bool) {
    let fixture = fixture29(image);
    let expected = fixture.source_state29();
    {
        let mut seen = fixture.seen.lock().unwrap();
        seen.fail_recovery_sync57 = true;
        if write_witness {
            seen.intent_fault46 = Some(IntentFault46 {
                label: "write-witness",
                hit: 0,
            });
        } else {
            seen.fail_late_metadata = true;
        }
    }
    let result = block_on(fixture.import29());
    let expected_primary = if write_witness {
        "capture46-visible-intent-primary"
    } else {
        "import29-before-rename-primary"
    };
    assert!(
        matches!(result, Err(ConversationStorageError::Durable(trogonai_harness_host::private_state::DurableError::NotWritten(HostFailureError::Other(ref message)))) if message == expected_primary),
        "C52C_RETURNED_ERROR_PRIMARY_PRESERVED"
    );
    {
        let seen = fixture.seen.lock().unwrap();
        assert_eq!(seen.recovery_sync_hits57, 1, "SETUP57_AUTOMATIC_RECOVERY_BARRIER");
        if write_witness {
            assert_eq!(seen.intent_fault46.as_ref().unwrap().hit, 1);
        } else {
            assert!(seen.late_failure_fired);
        }
    }
    let intent: serde_json::Value =
        serde_json::from_slice(&fixture.bytes(INTENT).expect("C52C_UNSETTLED_INTENT_BEFORE_COPY")).unwrap();
    assert!(
        matches!(intent["phase"].as_str(), Some("preparing" | "rollback")),
        "C52C_UNSETTLED_PHASE_BEFORE_COPY"
    );
    assert!(
        fixture.bytes("authority.pending.json").is_some(),
        "C52C_READER_FENCE_BEFORE_COPY"
    );
    let counter = fixture.counter29();
    let before = snapshot(&fixture.scratch.0);
    fixture.heal();
    assert_eq!(snapshot(&fixture.scratch.0), before, "C52C_HEAL_HAS_NO_EFFECT");
    assert!(fixture.bytes(INTENT).is_some());
    public_resume_copy46(
        &fixture,
        &expected,
        "C52C_PUBLIC_FIRST_RETURNED_ERROR_UNSETTLED",
        counter + 1,
    );
    assert_eq!(snapshot(&fixture.scratch.0), before, "C52C_SOURCE_EXPORT_UNCHANGED");
    fixture.recover();
    public_resume_copy29(&fixture, &expected, "C52C_EXPLICIT_RECOVERY_CONTROL");
}
#[test]
fn late_metadata_error_with_unsettled_public_first_noimage57() {
    public_unsettled_returned_error57(false, false);
}
#[test]
fn late_metadata_error_with_unsettled_public_first_image57() {
    public_unsettled_returned_error57(true, false);
}
#[test]
fn visible_staged_witness_error_with_unsettled_public_first_noimage57() {
    public_unsettled_returned_error57(false, true);
}
#[test]
fn visible_staged_witness_error_with_unsettled_public_first_image57() {
    public_unsettled_returned_error57(true, true);
}

#[derive(Clone, Copy)]
enum ForwardPoint58 {
    StagingPermissions,
    RequirementMetadata,
    LivePermissions,
    LiveRecovery,
    LiveMetadata,
}
impl ForwardPoint58 {
    fn control(self) -> &'static str {
        match self {
            Self::StagingPermissions | Self::LivePermissions => "permissions.json",
            Self::LiveRecovery => "recovery.json",
            Self::RequirementMetadata | Self::LiveMetadata => MANIFEST_FILE,
        }
    }
    fn slot(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::StagingPermissions => ("preparing", "permissions", "staging"),
            Self::RequirementMetadata => ("rollback", "metadata", "staging"),
            Self::LivePermissions => ("rollback", "permissions", "live"),
            Self::LiveRecovery => ("rollback", "recovery", "live"),
            Self::LiveMetadata => ("rollback", "metadata", "live"),
        }
    }
    fn matches(self, value: &serde_json::Value) -> bool {
        let (phase, control, slot) = self.slot();
        value["phase"] == phase && !value[control][slot].is_null()
    }
}
struct ForwardResidue58 {
    name: String,
    bytes: Vec<u8>,
}
fn assert_forward_residue58(root: &Path, residue: &ForwardResidue58) {
    assert!(
        [".permissions.json.tmp.", ".recovery.json.tmp.", ".session.json.tmp."]
            .iter()
            .any(|prefix| residue.name.starts_with(prefix)),
        "SETUP58_ONLY_EXACT_NATIVE_FORWARD_TEMP_ALLOWED"
    );
    let entries = snapshot(root);
    let (bytes, stat) = entries
        .get(Path::new(&residue.name))
        .expect("C58_GENERIC_FORWARD_TEMP_LIMITATION_MUST_REMAIN_VISIBLE");
    assert_eq!(bytes, &residue.bytes, "C58_GENERIC_FORWARD_TEMP_BYTES_CHANGED");
    assert!(stat.is_private_file(), "C58_GENERIC_FORWARD_TEMP_UNSAFE");
    assert_eq!(stat.size, residue.bytes.len() as u64);
    for entry in std::fs::read_dir(root).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        if name == residue.name {
            continue;
        }
        assert!(
            !name.starts_with(".permissions.import-v7.preimage.tmp.")
                && !name.starts_with(".recovery.import-v7.preimage.tmp.")
                && !name.starts_with(".permissions.json.tmp.")
                && !name.starts_with(".recovery.json.tmp.")
                && !name.starts_with(".session.json.tmp."),
            "C58_UNEXPECTED_ADDITIONAL_TEMP name={name}"
        );
    }
    for name in [
        WRITE46,
        INTENT,
        BACKUP,
        OLD_BACKUP,
        "session.v3.backup",
        "authority.pending.json",
        "events.v4.tmp",
        PREIMAGES29[0],
        PREIMAGES29[1],
    ] {
        assert!(
            !root.join(name).exists(),
            "C58_FIXED_IMPORT_RESOURCE_REMAINS name={name}"
        );
    }
}
fn forward_fixture58(image: bool) -> (Fixture, State29) {
    let fixture = fixture29(image);
    let expected = fixture.source_state29();
    let mut permissions =
        trogonai_harness_session::durable_state_codec::encode_permission_state(&expected.permission_state)
            .unwrap()
            .into_bytes();
    permissions.extend_from_slice(b"\n ");
    block_on(fixture.store.replace(&leaf("permissions.json"), &permissions)).unwrap();
    assert!(
        fixture.source_state29() == expected,
        "SETUP58_WHITESPACE_PRESERVES_STATE"
    );
    block_on(fixture.store.replace(&leaf(COUNTER29), b"9")).unwrap();
    (fixture, expected)
}
fn arm_forward58(fixture: &Fixture, point: ForwardPoint58, cut: FileCut46, fail: bool) {
    arm_file46(fixture, point.control(), cut, fail, fail);
    fixture.seen.lock().unwrap().file46.as_mut().unwrap().forward58 = Some(point);
}
fn assert_forward_cut58(fixture: &Fixture, point: ForwardPoint58, cut: FileCut46) -> Option<ForwardResidue58> {
    let seen = fixture.seen.lock().unwrap();
    let fault = seen.file46.as_ref().unwrap();
    assert_eq!(fault.hit, 1, "SETUP58_ACTUAL_NATIVE_FORWARD_CUT_REQUIRED");
    let name = fault.leaf.clone().expect("SETUP58_ACTUAL_RETURNED_FILE_REQUIRED");
    let bytes = fixture.bytes(&name).expect("SETUP58_PHYSICAL_FORWARD_FILE_REQUIRED");
    if cut == FileCut46::Created {
        assert_eq!(fault.delegated, 0, "SETUP58_CREATED_HAS_NO_WRITE");
        assert!(bytes.is_empty(), "SETUP58_CREATED_FILE_MUST_BE_EMPTY");
    } else {
        assert!(fault.delegated > 0, "SETUP46_NATIVE_WRITE_NOT_DELEGATED");
        assert_eq!(bytes.len(), fault.delegated, "SETUP46_PHYSICAL_BYTES_REQUIRED");
        if cut == FileCut46::Partial {
            assert!(
                fault.delegated < fault.intended58,
                "SETUP58_GENUINE_PARTIAL_WRITE_REQUIRED"
            );
        } else {
            assert_eq!(fault.delegated, fault.intended58, "SETUP58_COMPLETE_WRITE_REQUIRED");
        }
    }
    let intent: serde_json::Value = serde_json::from_slice(&fixture.bytes(INTENT).unwrap()).unwrap();
    assert!(point.matches(&intent), "SETUP58_WRONG_FORWARD_STAGE");
    let (_, control, slot) = point.slot();
    let next = &intent[control][slot];
    assert!(next["Present"]["bytes"].as_u64().unwrap() > 0);
    assert_ne!(
        next, &intent[control]["original"],
        "SETUP58_FORWARD_MUST_DIFFER_FROM_ORIGINAL"
    );
    assert!(
        fixture.bytes("authority.pending.json").is_some(),
        "SETUP58_UNSETTLED_FENCE_REQUIRED"
    );
    assert_eq!(fixture.counter29(), 10, "SETUP58_EXACT_CONSUMED_GAP_REQUIRED");
    if name == WRITE46 {
        assert!(!intent["resource"].is_null(), "SETUP58_FIXED_RESOURCE_MUST_BE_RESERVED");
        assert_eq!(&intent["resource"]["expected"], &next["Present"]);
        None
    } else {
        assert!(
            name.starts_with(&format!(".{}.tmp.", point.control())),
            "SETUP58_UNEXPECTED_FORWARD_TEMP"
        );
        assert!(
            intent["resource"].is_null(),
            "C58_FORWARD_ROUTED_THROUGH_ORIGINAL_RESOURCE"
        );
        Some(ForwardResidue58 { name, bytes })
    }
}
fn forward_drop58(image: bool, point: ForwardPoint58, cut: FileCut46) {
    let (fixture, expected) = forward_fixture58(image);
    let old = fixture.old_controls29();
    let old_archive = fixture.bytes(EVENTS_FILE).unwrap();
    arm_forward58(&fixture, point, cut, false);
    let mut import = Box::pin(fixture.import29());
    pause_once(import.as_mut());
    let residue = assert_forward_cut58(&fixture, point, cut);
    let before = snapshot(&fixture.scratch.0);
    drop(import);
    assert_eq!(snapshot(&fixture.scratch.0), before, "C58_FORWARD_DROP_HAS_NO_EFFECT");
    fixture.heal();
    assert_eq!(snapshot(&fixture.scratch.0), before, "C58_FORWARD_HEAL_HAS_NO_EFFECT");
    public_resume_copy_inner58(
        &fixture,
        &expected,
        "C52A_FORWARD_CONTINUATION_REQUIRED58",
        11,
        residue.as_ref(),
    );
    assert_eq!(snapshot(&fixture.scratch.0), before, "C58_FORWARD_EXPORT_UNCHANGED");
    fixture.recover();
    assert_eq!(fixture.counter29(), 10, "C58_MANUAL_RECOVERY_MUST_RETAIN_GAP");
    assert_eq!(fixture.old_controls29(), old, "C58_ORIGINAL_CONTROLS_NOT_RESTORED");
    assert_eq!(
        fixture.bytes(EVENTS_FILE).unwrap(),
        old_archive,
        "C58_MANUAL_OLD_ARCHIVE_NOT_RESTORED"
    );
    public_resume_copy_inner58(
        &fixture,
        &expected,
        "C58_FORWARD_MANUAL_RECOVERY_CONTROL",
        11,
        residue.as_ref(),
    );
    let stable = snapshot(&fixture.scratch.0);
    fixture.recover();
    assert_eq!(
        snapshot(&fixture.scratch.0),
        stable,
        "C58_FORWARD_REPEAT_RECOVERY_CHANGED"
    );
}
fn forward_returned_error58(image: bool, point: ForwardPoint58) {
    let (fixture, expected) = forward_fixture58(image);
    let old = fixture.old_controls29();
    fixture.seen.lock().unwrap().fail_recovery_sync57 = true;
    arm_forward58(&fixture, point, FileCut46::Partial, true);
    let result = block_on(fixture.import29());
    assert!(
        matches!(result, Err(ConversationStorageError::Durable(trogonai_harness_host::private_state::DurableError::NotWritten(HostFailureError::Other(ref message)))) if message == "capture46-fill-primary"),
        "C58_FORWARD_PRIMARY_REPLACED"
    );
    let residue = assert_forward_cut58(&fixture, point, FileCut46::Partial);
    {
        let seen = fixture.seen.lock().unwrap();
        assert_eq!(
            seen.recovery_sync_hits57, 1,
            "SETUP58_FIRST_RECOVERY_SYNC_BARRIER_REQUIRED"
        );
        assert_eq!(seen.remove_hit46, 1, "SETUP58_FAILED_GENERIC_DISCARD_REQUIRED");
    }
    let before = snapshot(&fixture.scratch.0);
    fixture.heal();
    assert_eq!(snapshot(&fixture.scratch.0), before, "C58_ERROR_HEAL_HAS_NO_EFFECT");
    public_resume_copy_inner58(
        &fixture,
        &expected,
        "C58_RETURNED_PRIMARY_UNSETTLED_PUBLIC_FIRST",
        11,
        residue.as_ref(),
    );
    assert_eq!(snapshot(&fixture.scratch.0), before, "C58_ERROR_SOURCE_EXPORT_CHANGED");
    fixture.recover();
    assert_eq!(fixture.old_controls29(), old, "C58_ERROR_ORIGINAL_CONTROLS_CHANGED");
    assert_eq!(fixture.counter29(), 10);
    public_resume_copy_inner58(
        &fixture,
        &expected,
        "C58_RETURNED_PRIMARY_MANUAL_CONTROL",
        11,
        residue.as_ref(),
    );
}

#[test]
fn forward_staging_permissions_created_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::StagingPermissions, FileCut46::Created);
}

#[test]
fn forward_staging_permissions_partial_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::StagingPermissions, FileCut46::Partial);
}

#[test]
fn forward_staging_permissions_full_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::StagingPermissions, FileCut46::Full);
}

#[test]
fn forward_staging_permissions_synced_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::StagingPermissions, FileCut46::Synced);
}

#[test]
fn forward_staging_permissions_returned_primary_noimage_retries_publicly58() {
    forward_returned_error58(false, ForwardPoint58::StagingPermissions);
}

#[test]
fn forward_requirement_metadata_created_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::RequirementMetadata, FileCut46::Created);
}

#[test]
fn forward_requirement_metadata_partial_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::RequirementMetadata, FileCut46::Partial);
}

#[test]
fn forward_requirement_metadata_full_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::RequirementMetadata, FileCut46::Full);
}

#[test]
fn forward_requirement_metadata_synced_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::RequirementMetadata, FileCut46::Synced);
}

#[test]
fn forward_requirement_metadata_returned_primary_noimage_retries_publicly58() {
    forward_returned_error58(false, ForwardPoint58::RequirementMetadata);
}

#[test]
fn forward_live_permissions_created_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::LivePermissions, FileCut46::Created);
}

#[test]
fn forward_live_permissions_partial_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::LivePermissions, FileCut46::Partial);
}

#[test]
fn forward_live_permissions_full_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::LivePermissions, FileCut46::Full);
}

#[test]
fn forward_live_permissions_synced_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::LivePermissions, FileCut46::Synced);
}

#[test]
fn forward_live_permissions_returned_primary_noimage_retries_publicly58() {
    forward_returned_error58(false, ForwardPoint58::LivePermissions);
}

#[test]
fn forward_live_recovery_created_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::LiveRecovery, FileCut46::Created);
}

#[test]
fn forward_live_recovery_partial_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::LiveRecovery, FileCut46::Partial);
}

#[test]
fn forward_live_recovery_full_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::LiveRecovery, FileCut46::Full);
}

#[test]
fn forward_live_recovery_synced_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::LiveRecovery, FileCut46::Synced);
}

#[test]
fn forward_live_recovery_returned_primary_noimage_retries_publicly58() {
    forward_returned_error58(false, ForwardPoint58::LiveRecovery);
}

#[test]
fn forward_live_metadata_created_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::LiveMetadata, FileCut46::Created);
}

#[test]
fn forward_live_metadata_partial_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::LiveMetadata, FileCut46::Partial);
}

#[test]
fn forward_live_metadata_full_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::LiveMetadata, FileCut46::Full);
}

#[test]
fn forward_live_metadata_synced_noimage_retries_publicly58() {
    forward_drop58(false, ForwardPoint58::LiveMetadata, FileCut46::Synced);
}

#[test]
fn forward_live_metadata_returned_primary_noimage_retries_publicly58() {
    forward_returned_error58(false, ForwardPoint58::LiveMetadata);
}

#[test]
fn forward_staging_permissions_created_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::StagingPermissions, FileCut46::Created);
}

#[test]
fn forward_staging_permissions_partial_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::StagingPermissions, FileCut46::Partial);
}

#[test]
fn forward_staging_permissions_full_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::StagingPermissions, FileCut46::Full);
}

#[test]
fn forward_staging_permissions_synced_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::StagingPermissions, FileCut46::Synced);
}

#[test]
fn forward_staging_permissions_returned_primary_image_retries_publicly58() {
    forward_returned_error58(true, ForwardPoint58::StagingPermissions);
}

#[test]
fn forward_requirement_metadata_created_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::RequirementMetadata, FileCut46::Created);
}

#[test]
fn forward_requirement_metadata_partial_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::RequirementMetadata, FileCut46::Partial);
}

#[test]
fn forward_requirement_metadata_full_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::RequirementMetadata, FileCut46::Full);
}

#[test]
fn forward_requirement_metadata_synced_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::RequirementMetadata, FileCut46::Synced);
}

#[test]
fn forward_requirement_metadata_returned_primary_image_retries_publicly58() {
    forward_returned_error58(true, ForwardPoint58::RequirementMetadata);
}

#[test]
fn forward_live_permissions_created_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::LivePermissions, FileCut46::Created);
}

#[test]
fn forward_live_permissions_partial_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::LivePermissions, FileCut46::Partial);
}

#[test]
fn forward_live_permissions_full_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::LivePermissions, FileCut46::Full);
}

#[test]
fn forward_live_permissions_synced_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::LivePermissions, FileCut46::Synced);
}

#[test]
fn forward_live_permissions_returned_primary_image_retries_publicly58() {
    forward_returned_error58(true, ForwardPoint58::LivePermissions);
}

#[test]
fn forward_live_recovery_created_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::LiveRecovery, FileCut46::Created);
}

#[test]
fn forward_live_recovery_partial_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::LiveRecovery, FileCut46::Partial);
}

#[test]
fn forward_live_recovery_full_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::LiveRecovery, FileCut46::Full);
}

#[test]
fn forward_live_recovery_synced_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::LiveRecovery, FileCut46::Synced);
}

#[test]
fn forward_live_recovery_returned_primary_image_retries_publicly58() {
    forward_returned_error58(true, ForwardPoint58::LiveRecovery);
}

#[test]
fn forward_live_metadata_created_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::LiveMetadata, FileCut46::Created);
}

#[test]
fn forward_live_metadata_partial_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::LiveMetadata, FileCut46::Partial);
}

#[test]
fn forward_live_metadata_full_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::LiveMetadata, FileCut46::Full);
}

#[test]
fn forward_live_metadata_synced_image_retries_publicly58() {
    forward_drop58(true, ForwardPoint58::LiveMetadata, FileCut46::Synced);
}

#[test]
fn forward_live_metadata_returned_primary_image_retries_publicly58() {
    forward_returned_error58(true, ForwardPoint58::LiveMetadata);
}

fn assert_created_original58(fixture: &Fixture) {
    let seen = fixture.seen.lock().unwrap();
    let fault = seen.file46.as_ref().unwrap();
    assert_eq!(fault.hit, 1, "SETUP58_CREATED_ORIGINAL_CUT_REQUIRED");
    assert_eq!(fault.delegated, 0);
    assert!(
        fixture.bytes(fault.leaf.as_ref().unwrap()).unwrap().is_empty(),
        "SETUP58_CREATED_ORIGINAL_MUST_BE_EMPTY"
    );
}
#[test]
fn capture_zero_byte_created_original_public_first58() {
    let (fixture, expected) = large_capture46();
    let old = fixture.old_controls29();
    arm_file46(&fixture, PREIMAGES29[1], FileCut46::Created, false, false);
    let mut import = Box::pin(fixture.import29());
    pause_once(import.as_mut());
    assert_created_original58(&fixture);
    let before = snapshot(&fixture.scratch.0);
    drop(import);
    fixture.heal();
    assert_eq!(
        snapshot(&fixture.scratch.0),
        before,
        "C58_CREATED_CAPTURE_DROP_OR_HEAL_MUTATED"
    );
    assert_eq!(fixture.old_controls29(), old);
    assert_eq!(fixture.counter29(), 0);
    public_resume_copy46(&fixture, &expected, "C58_CREATED_CAPTURE_PUBLIC_FIRST", 1);
    fixture.recover();
    assert_eq!(fixture.old_controls29(), old);
    assert_no_resources_at29(&fixture.scratch.0);
}
#[test]
fn restoration_zero_byte_created_original_public_first58() {
    let (fixture, expected) = large_capture46();
    let old = fixture.old_controls29();
    fixture.seen.lock().unwrap().faults = Faults::paused(Cut::RecoverySynced);
    let mut import = Box::pin(fixture.import29());
    pause_once(import.as_mut());
    drop(import);
    fixture.heal();
    arm_file46(&fixture, "recovery.json", FileCut46::Created, false, false);
    let writable = fixture.locked();
    let mut recovery = Box::pin(recover_interrupted_legacy_import(&writable));
    pause_once(recovery.as_mut());
    assert_created_original58(&fixture);
    assert_eq!(fixture.schema(), 7, "C58_CREATED_RESTORE_DOWNGRADED_METADATA");
    assert!(fixture.bytes(INTENT).is_some() && fixture.bytes("authority.pending.json").is_some());
    let before = snapshot(&fixture.scratch.0);
    drop(recovery);
    drop(writable);
    fixture.heal();
    assert_eq!(
        snapshot(&fixture.scratch.0),
        before,
        "C58_CREATED_RESTORE_DROP_OR_HEAL_MUTATED"
    );
    public_resume_copy46(&fixture, &expected, "C58_CREATED_RESTORE_PUBLIC_FIRST", 2);
    fixture.recover();
    assert_eq!(fixture.old_controls29(), old);
    assert_no_resources_at29(&fixture.scratch.0);
}
#[test]
fn original_resource_unknown_or_nonoriginal_witness_refuses58() {
    for case in ["unknown-target", "nonoriginal-full", "nonoriginal-absent"] {
        let (fixture, _) = interrupted29(true, false);
        let bytes = b"different forward image58";
        let mut intent: serde_json::Value = serde_json::from_slice(&fixture.bytes(INTENT).unwrap()).unwrap();
        assert_eq!(intent["phase"], "rollback", "SETUP58_VALID_ROLLBACK_REQUIRED");
        assert!(
            fixture.bytes(PREIMAGES29[0]).is_some() && fixture.bytes(PREIMAGES29[1]).is_some(),
            "SETUP58_COMPLETE_PREIMAGES_REQUIRED"
        );
        intent["resource"] = serde_json::json!({
            "target": if case == "unknown-target" { "arbitrary_resource58" } else { "recovery" },
            "expected": {
                "bytes": bytes.len(),
                "checksum": trogonai_harness_types::ContentHash::of(bytes),
            },
        });
        intent["recovery"]["staging"] = serde_json::json!({
            "Present": intent["resource"]["expected"].clone(),
        });
        if case != "nonoriginal-absent" {
            block_on(fixture.store.replace(&leaf(WRITE46), bytes)).unwrap();
        }
        block_on(
            fixture
                .store
                .replace(&leaf(INTENT), &serde_json::to_vec(&intent).unwrap()),
        )
        .unwrap();
        public_refusal_copy46(&fixture);
        let writable = fixture.locked();
        let before = snapshot(&fixture.scratch.0);
        assert!(
            matches!(
                block_on(recover_interrupted_legacy_import(&writable)),
                Err(ConversationStorageError::MigrationIncomplete)
            ),
            "C58_NONORIGINAL_RESOURCE_ACCEPTED"
        );
        assert_eq!(snapshot(&fixture.scratch.0), before, "C58_INVALID_RESOURCE_MUTATED");
    }
}

fn forward_recovery_recancel58(image: bool) {
    let (fixture, expected) = forward_fixture58(image);
    let old = fixture.old_controls29();
    let point = ForwardPoint58::LiveRecovery;
    arm_forward58(&fixture, point, FileCut46::Partial, false);
    let mut import = Box::pin(fixture.import29());
    pause_once(import.as_mut());
    let residue = assert_forward_cut58(&fixture, point, FileCut46::Partial);
    drop(import);
    fixture.heal();
    public_resume_copy_inner58(
        &fixture,
        &expected,
        "C52A_FORWARD_CONTINUATION_REQUIRED58",
        11,
        residue.as_ref(),
    );
    {
        let mut seen = fixture.seen.lock().unwrap();
        seen.mutations = 0;
        seen.mutation_pause_at = Some(1);
    }
    let writable = fixture.locked();
    let mut recovery = Box::pin(recover_interrupted_legacy_import(&writable));
    pause_once(recovery.as_mut());
    assert_eq!(
        fixture.seen.lock().unwrap().mutations,
        1,
        "SETUP58_ACTUAL_RECOVERY_RECANCEL_REQUIRED"
    );
    let intent: serde_json::Value = serde_json::from_slice(&fixture.bytes(INTENT).unwrap()).unwrap();
    assert_eq!(intent["phase"], "rollback", "SETUP58_RECANCEL_UNSETTLED_PHASE");
    assert!(
        fixture.bytes("authority.pending.json").is_some(),
        "SETUP58_RECANCEL_FENCE_REQUIRED"
    );
    let before = snapshot(&fixture.scratch.0);
    drop(recovery);
    drop(writable);
    fixture.heal();
    assert_eq!(
        snapshot(&fixture.scratch.0),
        before,
        "C58_RECANCEL_DROP_OR_HEAL_MUTATED"
    );
    public_resume_copy_inner58(
        &fixture,
        &expected,
        "C58_FORWARD_RECANCEL_PUBLIC_FIRST",
        11,
        residue.as_ref(),
    );
    assert_eq!(snapshot(&fixture.scratch.0), before, "C58_RECANCEL_EXPORT_CHANGED");
    fixture.recover();
    assert_eq!(fixture.old_controls29(), old);
    assert_eq!(fixture.counter29(), 10);
    public_resume_copy_inner58(
        &fixture,
        &expected,
        "C58_FORWARD_RECANCEL_MANUAL_CONTROL",
        11,
        residue.as_ref(),
    );
}
#[test]
fn forward_live_recovery_recancel_image_retries_publicly58() {
    forward_recovery_recancel58(true);
}
#[test]
fn forward_live_recovery_recancel_noimage_retries_publicly58() {
    forward_recovery_recancel58(false);
}

fn forward_setup58(image: bool) {
    let (fixture, expected) = forward_fixture58(image);
    let expected = with_payload29(expected);
    let session = block_on(fixture.import29()).expect("SETUP58_FORWARD_FIXTURE_MUST_IMPORT");
    assert!(session.state() == &expected, "SETUP58_FORWARD_FIXTURE_FULL_STATE");
    drop(session);
    assert_eq!(fixture.counter29(), 10, "SETUP58_FORWARD_FIXTURE_EXACT_COUNTER");
    public_resume_copy46(&fixture, &expected, "SETUP58_FORWARD_FIXTURE_PUBLIC", 10);
}
#[test]
fn setup_forward_whitespace_gap_image58() {
    forward_setup58(true);
}
#[test]
fn setup_forward_whitespace_gap_noimage58() {
    forward_setup58(false);
}

struct SourceFile130 {
    inner: Box<dyn PrivateFileHandle>,
    dir: Arc<dyn PrivateDirHandle>,
    seen: Arc<Mutex<Observations>>,
}

#[async_trait]
impl PrivateFileHandle for SourceFile130 {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        self.inner.stat().await
    }
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        self.inner.set_permissions(mode).await
    }
    async fn read_all(&self, cap: usize) -> Result<Vec<u8>, HostFailureError> {
        self.inner.read_all(cap).await
    }
    async fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, HostFailureError> {
        let bytes = self.inner.read_range(offset, len).await?;
        let armed = {
            let seen = self.seen.lock().unwrap();
            seen.source_swap130 && seen.source_swap_hit130 == 0
        };
        if armed {
            let intent = self.dir.open_child_file(&leaf(INTENT)).await?.unwrap();
            let value: serde_json::Value = serde_json::from_slice(&intent.read_all(397_312).await?).unwrap();
            if value["resource"]["target"] == "metadata" {
                self.seen.lock().unwrap().source_swap_hit130 += 1;
                let original = self.inner.read_all(64 * 1024).await?;
                let before = self.inner.stat().await?;
                PrivateStore::new(self.dir.clone())
                    .replace(&leaf("metadata.import-v7.preimage"), &original)
                    .await
                    .map_err(|error| HostFailureError::Other(error.to_string()))?;
                assert_eq!(
                    self.inner.stat().await?,
                    before,
                    "held Memory handle preserves its full Stat"
                );
                let named = self
                    .dir
                    .stat_child(&leaf("metadata.import-v7.preimage"))
                    .await?
                    .unwrap();
                assert_ne!((named.device, named.inode), (before.device, before.inode));
            }
        }
        Ok(bytes)
    }
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), HostFailureError> {
        self.inner.write_all(bytes).await
    }
    async fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), HostFailureError> {
        self.inner.write_at(offset, bytes).await
    }
    async fn set_length(&mut self, len: u64) -> Result<(), HostFailureError> {
        self.inner.set_length(len).await
    }
    async fn sync(&self) -> Result<(), HostFailureError> {
        self.inner.sync().await
    }
    async fn try_lock(&self) -> Result<bool, HostFailureError> {
        self.inner.try_lock().await
    }
    fn unlock(&self) {
        self.inner.unlock();
    }
}

#[test]
fn metadata_restore_source_name_substitution_retains_owned_retry130() {
    let memory = trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    for (name, text) in FIXTURE_FILES {
        memory.put_file(name, text.as_bytes().to_vec(), Mode::PRIVATE_FILE);
    }
    let seen = Arc::new(Mutex::new(Observations::new(Faults::rollback(false, false))));
    seen.lock().unwrap().source_swap130 = true;
    let fixture = Fixture {
        store: PrivateStore::new(Arc::new(FaultDir {
            inner: memory,
            seen: seen.clone(),
        })),
        seen,
        scratch: Scratch::new(),
    };
    let expected = block_on(load_schema_v3_read_only(
        fixture.store.handle().as_ref(),
        &SessionId::new(ID).unwrap(),
    ))
    .unwrap()
    .state;
    let result = block_on(fixture.import());
    assert!(
        matches!(result, Err(ConversationStorageError::Marker(MarkerError::Host(error))) if error == primary()),
        "source-conflict cleanup must preserve the original observed error"
    );
    assert_eq!(
        fixture.seen.lock().unwrap().source_swap_hit130,
        1,
        "the actual restoration source name changed"
    );
    assert!(
        fixture.bytes(INTENT).is_some(),
        "a source-name substitution must not finish the interrupted restoration"
    );
    assert!(
        fixture.bytes(WRITE46).is_some(),
        "the reserved original restoration resource remains owned"
    );
    let intent: serde_json::Value = serde_json::from_slice(&fixture.bytes(INTENT).unwrap()).unwrap();
    assert_eq!(intent["phase"], "rollback");
    assert_eq!(intent["resource"]["target"], "metadata");
    fixture.heal();
    fixture.recover();
    fixture.assert_old();
    let old = block_on(load_schema_v3_read_only(
        fixture.store.handle().as_ref(),
        &SessionId::new(ID).unwrap(),
    ))
    .unwrap()
    .state;
    assert_eq!(old, expected);
}

fn metadata_capture130() -> Fixture {
    let fixture = Fixture::new(Faults::paused(Cut::PreimageRename));
    let mut future = Box::pin(fixture.import());
    pause_once(future.as_mut());
    assert_eq!(
        fixture.bytes("metadata.import-v7.preimage").as_deref(),
        Some(OLD_METADATA.as_bytes())
    );
    let value: serde_json::Value = serde_json::from_slice(&fixture.bytes(INTENT).unwrap()).unwrap();
    assert_eq!(value["protocol"], "canonical_checkpoint_import_controls_resources_v4");
    assert_eq!(value["phase"], "capturing");
    assert_eq!(value["original_metadata"]["kind"], "external");
    assert_eq!(
        value["original_metadata"]["witness"],
        value["metadata"]["original"]["Present"]
    );
    assert!(value.get("previous_metadata").is_none());
    assert_eq!(value["resource"]["target"], "metadata_preimage");
    drop(future);
    fixture.heal();
    fixture
}

#[test]
fn v4_metadata_rename_before_descriptor_clear_recovers130() {
    let fixture = metadata_capture130();
    fixture.recover();
    fixture.assert_old();
    assert!(fixture.bytes("metadata.import-v7.preimage").is_none());
    assert!(fixture.bytes(WRITE46).is_none());
    drop(block_on(fixture.import()).unwrap());
    fixture.assert_new();
}

#[test]
fn v4_required_wire_and_owned_preimage_refusals_preserve_every_file130() {
    for case in 0..9 {
        let fixture = metadata_capture130();
        let original = fixture.bytes(INTENT).unwrap();
        let mut value: serde_json::Value = serde_json::from_slice(&original).unwrap();
        let bytes = match case {
            0 => {
                value.as_object_mut().unwrap().remove("original_metadata");
                serde_json::to_vec(&value).unwrap()
            }
            1 => {
                value["original_metadata"] = serde_json::Value::Null;
                serde_json::to_vec(&value).unwrap()
            }
            2 => {
                value["previous_metadata"] = serde_json::Value::String(OLD_METADATA.into());
                serde_json::to_vec(&value).unwrap()
            }
            3 => {
                value["original_metadata"]["kind"] = serde_json::Value::String("absent".into());
                serde_json::to_vec(&value).unwrap()
            }
            4 => {
                value["protocol"] =
                    serde_json::Value::String("canonical_checkpoint_import_controls_resources_v3".into());
                serde_json::to_vec(&value).unwrap()
            }
            5 => {
                value["unexpected"] = serde_json::Value::Bool(true);
                serde_json::to_vec(&value).unwrap()
            }
            6 => {
                let text = String::from_utf8(original.clone()).unwrap();
                text.replacen(
                    '{',
                    "{\"proto\\u0063ol\":\"canonical_checkpoint_import_controls_resources_v4\",",
                    1,
                )
                .into_bytes()
            }
            7 => {
                block_on(fixture.store.replace(&leaf("metadata.import-v7.preimage"), b"foreign")).unwrap();
                original
            }
            8 => {
                std::fs::set_permissions(
                    fixture.scratch.0.join("metadata.import-v7.preimage"),
                    std::fs::Permissions::from_mode(0o644),
                )
                .unwrap();
                original
            }
            _ => unreachable!(),
        };
        block_on(fixture.store.replace(&leaf(INTENT), &bytes)).unwrap();
        let writable = fixture.locked();
        let before = snapshot(&fixture.scratch.0);
        assert!(
            block_on(recover_interrupted_legacy_import(&writable)).is_err(),
            "malformed/contradictory V4 case {case} must refuse"
        );
        assert_eq!(
            snapshot(&fixture.scratch.0),
            before,
            "V4 refusal case {case} changes no bytes, names, modes or Stat"
        );
    }
}

#[test]
fn genuine_v3_capturing_artifact_still_recovers_without_v4_adoption130() {
    let fixture = Fixture::new(Faults {
        cut: Cut::None,
        pause: false,
        remove: false,
        restore: false,
    });
    let captured = include_bytes!("fixtures/import_v3_capturing112.json");
    let value: serde_json::Value = serde_json::from_slice(captured).unwrap();
    assert_eq!(value["protocol"], "canonical_checkpoint_import_controls_resources_v3");
    assert_eq!(value["previous_metadata"].as_str(), Some(OLD_METADATA));
    assert!(value.get("original_metadata").is_none());
    block_on(fixture.store.replace(&leaf(INTENT), captured)).unwrap();
    fixture.recover();
    fixture.assert_old();
    assert!(fixture.bytes("metadata.import-v7.preimage").is_none());
}

#[test]
fn metadata_original_partial_capture_drop_and_host_failure_recover130() {
    for fail in [false, true] {
        let fixture = Fixture::new(Faults {
            cut: Cut::None,
            pause: false,
            remove: false,
            restore: false,
        });
        let expected = block_on(load_schema_v3_read_only(
            fixture.store.handle().as_ref(),
            &SessionId::new(ID).unwrap(),
        ))
        .unwrap()
        .state;
        assert_eq!(expected.history.turns().len(), 2);
        assert_eq!(expected.total_input_tokens, 120);
        let mut original = include_str!("fixtures/legacy_snapshot_v1.json").to_owned();
        original.push_str(&" ".repeat(65_537 - original.len()));
        for (name, _) in FIXTURE_FILES {
            block_on(fixture.store.handle().remove_child(&leaf(name))).unwrap();
        }
        block_on(
            PrivateStore::new(open_private_dir(&fixture.scratch.0).unwrap())
                .replace(&leaf(MANIFEST_FILE), original.as_bytes()),
        )
        .unwrap();
        arm_file46(&fixture, "metadata.import-v7.preimage", FileCut46::Partial, fail, false);
        let entropy = FixedEntropy::zeroed();
        let tracer = Tracer::disabled();
        let import = import_legacy_snapshot_state(
            fixture.locked(),
            expected.clone(),
            1,
            original.len() as u64,
            None,
            &fixture.scratch.0,
            &entropy,
            &tracer,
        );
        let mut future = Box::pin(import);
        if fail {
            assert!(matches!(block_on(future), Err(ConversationStorageError::Durable(
                trogonai_harness_host::private_state::DurableError::NotWritten(HostFailureError::Other(ref m)))) if m == "capture46-fill-primary"));
        } else {
            pause_once(future.as_mut());
            drop(future);
        }
        assert_file_hit46(&fixture);
        let resource = fixture.bytes(WRITE46).unwrap();
        assert!(!resource.is_empty() && resource.len() < original.len());
        assert!(original.as_bytes().starts_with(&resource));
        assert_eq!(fixture.bytes(MANIFEST_FILE).as_deref(), Some(original.as_bytes()));
        assert!(fixture.bytes("component-publication-instance.json").is_none());
        assert!(fixture.bytes("metadata.import-v7.preimage").is_none());
        fixture.heal();
        fixture.recover();
        assert_eq!(fixture.bytes(MANIFEST_FILE).as_deref(), Some(original.as_bytes()));
        assert!(fixture.bytes(INTENT).is_none());
        assert!(fixture.bytes(WRITE46).is_none());
        let session = block_on(import_legacy_snapshot_state(
            fixture.locked(),
            expected.clone(),
            1,
            original.len() as u64,
            None,
            &fixture.scratch.0,
            &FixedEntropy::zeroed(),
            &Tracer::disabled(),
        ))
        .unwrap();
        assert_eq!(session.state(), &expected);
        drop(session);
        fixture.assert_new();
    }
}

#[test]
fn metadata_original_partial_restoration_preserves_primary_and_retries130() {
    let fixture = Fixture::new(Faults::paused(Cut::Rename));
    let mut future = Box::pin(fixture.import());
    pause_once(future.as_mut());
    arm_file46(&fixture, MANIFEST_FILE, FileCut46::Partial, true, false);
    fixture.seen.lock().unwrap().faults.pause = false;
    assert!(
        matches!(block_on(future), Err(ConversationStorageError::Marker(MarkerError::Host(error))) if error == primary())
    );
    assert_file_hit46(&fixture);
    let resource = fixture.bytes(WRITE46).unwrap();
    assert!(!resource.is_empty() && resource.len() < OLD_METADATA.len());
    assert!(OLD_METADATA.as_bytes().starts_with(&resource));
    assert_eq!(
        fixture.bytes("metadata.import-v7.preimage").as_deref(),
        Some(OLD_METADATA.as_bytes())
    );
    assert!(fixture.bytes(INTENT).is_some());
    fixture.heal();
    fixture.recover();
    fixture.assert_old();
    assert!(fixture.bytes(WRITE46).is_none());
    assert!(fixture.bytes("metadata.import-v7.preimage").is_none());
}

#[derive(Clone, Copy)]
enum FirstEffectTarget128 {
    FirstPublication,
    RefreshedFence,
    IntentRemoved,
    FenceRemoved,
    CommittedFenceRemoved,
}

#[derive(Clone, Copy)]
enum FirstEffectOutcome128 {
    Drop,
    ReturnError,
}

struct FirstEffectCut128 {
    outcome: FirstEffectOutcome128,
    hits: u32,
    target: FirstEffectTarget128,
    refreshed: bool,
}

impl FaultDir {
    async fn first_effect_rename128(&self, to: &LeafName) -> Result<(), HostFailureError> {
        if to.as_str() != "authority.pending.json"
            || self.seen.lock().unwrap().first_effect128.as_ref().is_none_or(|cut| {
                matches!(
                    cut.target,
                    FirstEffectTarget128::FirstPublication | FirstEffectTarget128::CommittedFenceRemoved
                )
            })
        {
            return Ok(());
        }
        let Some(file) = self.inner.open_child_file(&leaf(INTENT)).await? else {
            return Ok(());
        };
        let intent: serde_json::Value = serde_json::from_slice(&file.read_all(397_312).await?).unwrap();
        if intent["phase"] == "restored" {
            self.seen.lock().unwrap().first_effect128.as_mut().unwrap().refreshed = true;
        }
        Ok(())
    }

    async fn first_effect_boundary128(&self) -> Result<(), HostFailureError> {
        let (target, refreshed) = {
            let seen = self.seen.lock().unwrap();
            let Some(cut) = &seen.first_effect128 else {
                return Ok(());
            };
            if cut.hits != 0 {
                return Ok(());
            }
            (cut.target, cut.refreshed)
        };
        if !matches!(target, FirstEffectTarget128::FirstPublication) {
            let phase = match self.inner.open_child_file(&leaf(INTENT)).await? {
                Some(file) => Some(
                    serde_json::from_slice::<serde_json::Value>(&file.read_all(397_312).await?).unwrap()["phase"]
                        .clone(),
                ),
                None => None,
            };
            let fenced = self
                .inner
                .open_child_file(&leaf("authority.pending.json"))
                .await?
                .is_some();
            let selected = match target {
                FirstEffectTarget128::RefreshedFence => {
                    refreshed && phase.as_ref().is_some_and(|phase| phase == "restored") && fenced
                }
                FirstEffectTarget128::IntentRemoved => refreshed && phase.is_none() && fenced,
                FirstEffectTarget128::FenceRemoved => refreshed && phase.is_none() && !fenced,
                FirstEffectTarget128::CommittedFenceRemoved => {
                    phase.as_ref().is_some_and(|phase| phase == "committed") && !fenced
                }
                FirstEffectTarget128::FirstPublication => unreachable!(),
            };
            if !selected {
                return Ok(());
            }
        }
        let outcome = {
            let mut seen = self.seen.lock().unwrap();
            let cut = seen.first_effect128.as_mut().unwrap();
            cut.hits += 1;
            cut.outcome
        };
        if matches!(outcome, FirstEffectOutcome128::ReturnError) {
            return Err(HostFailureError::Other("first128-after-real-directory-sync".into()));
        }
        poll_fn(|cx| {
            let mut seen = self.seen.lock().unwrap();
            if seen.first_effect128.is_none() {
                return Poll::Ready(Ok(()));
            }
            seen.waiter = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }
}

fn source_fixture128(faults: Faults) -> Fixture {
    let fixture = Fixture::new(faults);
    drop(fixture.locked());
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let commit = block_on(fixture.store.lock(
        &leaf("commit.lock"),
        Duration::ZERO,
        &clock,
        &timer,
        &CancelToken::new(),
    ))
    .unwrap();
    drop(commit);
    fixture
}

fn first_effect_orphan128(outcome: FirstEffectOutcome128) -> (Fixture, State29) {
    let fixture = source_fixture128(quiet29());
    let expected = fixture.source_state29();
    let before = snapshot(&fixture.scratch.0);
    fixture.seen.lock().unwrap().first_effect128 = Some(FirstEffectCut128 {
        outcome,
        hits: 0,
        target: FirstEffectTarget128::FirstPublication,
        refreshed: false,
    });
    if matches!(outcome, FirstEffectOutcome128::Drop) {
        let mut future = Box::pin(fixture.import());
        pause_once(future.as_mut());
        drop(future);
    } else {
        let result = block_on(fixture.import());
        assert!(
            matches!(result, Err(ConversationStorageError::Durable(trogonai_harness_host::private_state::DurableError::Indeterminate(HostFailureError::Other(ref text)))) if text == "first128-after-real-directory-sync")
        );
    }
    assert_eq!(fixture.seen.lock().unwrap().first_effect128.as_ref().unwrap().hits, 1);
    let captured = snapshot(&fixture.scratch.0);
    fixture.heal();
    assert_eq!(snapshot(&fixture.scratch.0), captured, "FIRST128_HEAL_CHANGED_DISK");
    assert!(
        fixture.bytes(INTENT).is_none(),
        "FIRST128_INTENT_PRECEDED_REFUSAL_FENCE"
    );
    let bytes = fixture
        .bytes("authority.pending.json")
        .expect("FIRST128_FIRST_DURABLE_EFFECT_MUST_FENCE_OLD_READERS");
    assert!(bytes.len() <= 32 * 1024);
    let fence: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(fence["schema_version"], 2);
    assert_eq!(fence["storage_format"], "conversation_import_v7_first_effect_v1");
    assert_eq!(fence["phase"], "initializing");
    assert_eq!(fence["session_id"], ID);
    let witness = |name: &str| match before.get(Path::new(name)) {
        Some((bytes, _)) => {
            serde_json::json!({"Present":{"bytes":bytes.len(),"checksum":trogonai_harness_types::ContentHash::of(bytes)}})
        }
        None => serde_json::json!("Absent"),
    };
    for (field, name) in [
        ("old_archive", EVENTS_FILE),
        ("metadata", MANIFEST_FILE),
        ("permissions", "permissions.json"),
        ("recovery", "recovery.json"),
        ("authority", "authority.json"),
        ("publication_counter", COUNTER29),
    ] {
        assert_eq!(
            fence[field],
            witness(name),
            "FIRST128_WRONG_ORIGINAL_WITNESS field={field}"
        );
    }
    for (name, entry) in &before {
        if name != Path::new(".") {
            assert_eq!(
                captured.get(name),
                Some(entry),
                "FIRST128_CHANGED_ORIGINAL name={name:?}"
            );
        }
    }
    assert_eq!(captured.len(), before.len() + 1, "FIRST128_UNOWNED_EARLY_RESOURCE");
    assert!(!fixture.scratch.0.join(BACKUP).exists());
    assert!(!fixture.scratch.0.join(CONVERSATION_MIGRATION_TEMP_FILE).exists());
    assert!(!fixture.scratch.0.join(COUNTER29).exists());
    (fixture, expected)
}

#[derive(Clone, Copy)]
enum FirstRecovery128 {
    Reopen,
    BootstrapDrop,
    BootstrapError,
    RefuseBeforeAdmission,
    RefuseAfterAdmission,
    LegacyTransition,
    Retirement {
        target: FirstEffectTarget128,
        outcome: FirstEffectOutcome128,
    },
}

fn public_first_effect128(fixture: &Fixture, expected: &State29, operation: FirstRecovery128) {
    let protected = snapshot(&fixture.scratch.0);
    let scratch = Scratch::new();
    let path = scratch.0.join(ID);
    copy_private_tree(&fixture.scratch.0, &path);
    let (private, seen) = observed_admission_store69(&scratch.0);
    let store = SessionStore::new(
        SessionsRoot::over(private, &scratch.0, OpenMode::Writable),
        WorkspaceRoot::new("/work/repo").unwrap(),
        Arc::new(PublicSettings),
    );
    let fixed = FixedClock::new();
    let clock: Arc<dyn trogonai_harness_host::Clock> = Arc::new(fixed.clone());
    let timer: Arc<dyn trogonai_harness_host::Timer> = Arc::new(FixedTimer::on(fixed));
    let cancel = CancelToken::new();
    let entropy = FixedEntropy::zeroed();
    let tracer = Arc::new(Tracer::disabled());
    let host = trogonai_harness_session::writable::SessionHost {
        clock: &clock,
        timer: timer.as_ref(),
        entropy: &entropy,
        cancel: &cancel,
        tracer: &tracer,
    };
    let wait = trogonai_harness_session::latest_publish::HeldCommitWait {
        within: Duration::from_secs(2),
        clock: clock.clone(),
        timer: timer.clone(),
        cancel: cancel.clone(),
    };
    let id = SessionId::new(ID).unwrap();
    let options = trogonai_harness_session::store_types::ResumeOptions::default();
    if matches!(
        operation,
        FirstRecovery128::BootstrapDrop | FirstRecovery128::BootstrapError | FirstRecovery128::Retirement { .. }
    ) {
        let (outcome, target) = match operation {
            FirstRecovery128::BootstrapDrop => (FirstEffectOutcome128::Drop, FirstEffectTarget128::FirstPublication),
            FirstRecovery128::BootstrapError => (
                FirstEffectOutcome128::ReturnError,
                FirstEffectTarget128::FirstPublication,
            ),
            FirstRecovery128::Retirement { target, outcome } => (outcome, target),
            _ => unreachable!(),
        };
        let counter_before = std::fs::read(path.join(COUNTER29)).ok();
        seen.lock().unwrap().first_effect128 = Some(FirstEffectCut128 {
            outcome,
            hits: 0,
            target,
            refreshed: false,
        });
        if matches!(outcome, FirstEffectOutcome128::Drop) {
            let mut future = Box::pin(store.resume_for_write(&id, &options, &NoImageEffects, &wait, &host));
            pause_once(future.as_mut());
            let paused = snapshot(&path);
            drop(future);
            assert_eq!(snapshot(&path), paused, "FIRST128_DROP_CHANGED_DURABLE_CUT");
        } else {
            let result = block_on(store.resume_for_write(&id, &options, &NoImageEffects, &wait, &host));
            match result {
                Err(trogonai_harness_session::resume::WritableResumeError::Conversation(
                    ConversationStorageError::Durable(
                        trogonai_harness_host::private_state::DurableError::Indeterminate(HostFailureError::Other(
                            text,
                        )),
                    ),
                )) if matches!(
                    target,
                    FirstEffectTarget128::FirstPublication | FirstEffectTarget128::RefreshedFence
                ) =>
                {
                    assert_eq!(text, "first128-after-real-directory-sync")
                }
                Err(trogonai_harness_session::resume::WritableResumeError::Conversation(
                    ConversationStorageError::Marker(MarkerError::Host(HostFailureError::Other(text))),
                )) if matches!(
                    target,
                    FirstEffectTarget128::IntentRemoved | FirstEffectTarget128::FenceRemoved
                ) =>
                {
                    assert_eq!(text, "first128-after-real-directory-sync")
                }
                other => panic!("FIRST128_PRIMARY_ERROR_CHANGED result={other:?}"),
            }
        }
        assert_eq!(seen.lock().unwrap().first_effect128.as_ref().unwrap().hits, 1);
        seen.lock().unwrap().first_effect128 = None;
        match target {
            FirstEffectTarget128::FirstPublication => {
                let intent: serde_json::Value = serde_json::from_slice(
                    &std::fs::read(path.join(INTENT))
                        .expect("FIRST128_BOOTSTRAP_MUST_PERSIST_CAPTURING_BEFORE_CLEANUP"),
                )
                .unwrap();
                assert_eq!(intent["phase"], "capturing");
                assert_eq!(intent["protocol"], "canonical_checkpoint_import_controls_resources_v4");
                assert!(intent.get("previous_metadata").is_none());
                assert_eq!(intent["original_metadata"]["kind"], "external");
                assert_eq!(
                    intent["original_metadata"]["witness"],
                    intent["metadata"]["original"]["Present"]
                );
                assert_eq!(
                    std::fs::read(path.join("authority.pending.json")).unwrap(),
                    fixture.bytes("authority.pending.json").unwrap()
                );
                assert_eq!(
                    std::fs::read(path.join(MANIFEST_FILE)).unwrap(),
                    fixture.bytes(MANIFEST_FILE).unwrap()
                );
                assert_eq!(
                    std::fs::read(path.join(EVENTS_FILE)).unwrap(),
                    fixture.bytes(EVENTS_FILE).unwrap()
                );
            }
            FirstEffectTarget128::RefreshedFence
            | FirstEffectTarget128::IntentRemoved
            | FirstEffectTarget128::FenceRemoved => {
                assert_eq!(
                    std::fs::read(path.join(MANIFEST_FILE)).unwrap(),
                    OLD_METADATA.as_bytes()
                );
                assert_eq!(std::fs::read(path.join(EVENTS_FILE)).unwrap(), OLD_EVENTS.as_bytes());
                assert_eq!(std::fs::read(path.join(COUNTER29)).ok(), counter_before);
                if matches!(target, FirstEffectTarget128::RefreshedFence) {
                    let intent: serde_json::Value =
                        serde_json::from_slice(&std::fs::read(path.join(INTENT)).unwrap()).unwrap();
                    assert_eq!(intent["phase"], "restored");
                } else {
                    assert!(!path.join(INTENT).exists());
                }
                if matches!(target, FirstEffectTarget128::FenceRemoved) {
                    assert!(!path.join("authority.pending.json").exists());
                } else {
                    let fence: serde_json::Value =
                        serde_json::from_slice(&std::fs::read(path.join("authority.pending.json")).unwrap()).unwrap();
                    let bytes = counter_before.as_ref().expect("FIRST128_COUNTER_GAP_MUST_EXIST");
                    assert_eq!(
                        fence["publication_counter"],
                        serde_json::json!({"Present":{"bytes":bytes.len(),"checksum":trogonai_harness_types::ContentHash::of(bytes)}})
                    );
                }
            }
            FirstEffectTarget128::CommittedFenceRemoved => unreachable!(),
        }
        seen.lock().unwrap().permissions69.clear();
    }
    let mut before = snapshot(&path);
    let result = block_on(store.resume_for_write(&id, &options, &NoImageEffects, &wait, &host));
    eprintln!("FIRST_EFFECT128_PUBLIC result={result:?}");
    match operation {
        FirstRecovery128::RefuseBeforeAdmission
        | FirstRecovery128::RefuseAfterAdmission
        | FirstRecovery128::LegacyTransition => {
            if matches!(operation, FirstRecovery128::LegacyTransition) {
                assert!(
                    matches!(
                        result,
                        Err(trogonai_harness_session::resume::WritableResumeError::AuthorityBoundaryUnavailable)
                    ),
                    "FIRST128_GENUINE_SCHEMA1_ROUTING_CHANGED"
                );
            } else {
                assert!(
                    matches!(
                        result,
                        Err(trogonai_harness_session::resume::WritableResumeError::Conversation(
                            ConversationStorageError::MigrationIncomplete
                        ))
                    ),
                    "FIRST128_UNKNOWN_OR_FOREIGN_FENCE_ADMITTED"
                );
            }
            if matches!(operation, FirstRecovery128::RefuseBeforeAdmission) {
                assert!(seen.lock().unwrap().permissions69.is_empty());
                assert_snapshot_equal69(&snapshot(&path), &before, "FIRST128_EARLY_REFUSAL_MUTATED");
            } else {
                assert_admission_snapshot70(
                    &snapshot(&path),
                    &mut before,
                    &seen,
                    "FIRST128_OWNERSHIP_REFUSAL_MUTATED",
                );
            }
        }
        _ => {
            let loaded = result.expect("FIRST128_ORPHAN_MUST_RECOVER_PUBLICLY");
            assert!(loaded.state() == expected, "FIRST128_RECOVERED_STATE_CHANGED");
            drop(loaded);
            assert_no_resources_at29(&path);
            let loaded = block_on(store.resume_for_write(&id, &options, &NoImageEffects, &wait, &host))
                .expect("FIRST128_REPEAT_PUBLIC_RETRY");
            assert!(loaded.state() == expected);
            drop(loaded);
            let read = block_on(store.load_read_only(&id, &options, &host)).unwrap();
            assert!(read == *expected, "FIRST128_PUBLIC_READ_STATE_CHANGED");
            assert_no_resources_at29(&path);
        }
    }
    assert_eq!(
        snapshot(&fixture.scratch.0),
        protected,
        "FIRST128_ORIGINAL_ARTIFACT_CHANGED"
    );
}

#[test]
fn first_durable_effect_drop_has_old_reader_fence_and_public_orphan_retry128() {
    let (fixture, expected) = first_effect_orphan128(FirstEffectOutcome128::Drop);
    fixture.export("first-effect-drop128");
    public_first_effect128(&fixture, &expected, FirstRecovery128::Reopen);
}

#[test]
fn first_durable_effect_returned_error_has_old_reader_fence_and_public_orphan_retry128() {
    let (fixture, expected) = first_effect_orphan128(FirstEffectOutcome128::ReturnError);
    fixture.export("first-effect-error128");
    public_first_effect128(&fixture, &expected, FirstRecovery128::Reopen);
}

#[test]
fn orphan_bootstrap_capturing_drop_recovers_publicly128() {
    let (fixture, expected) = first_effect_orphan128(FirstEffectOutcome128::Drop);
    public_first_effect128(&fixture, &expected, FirstRecovery128::BootstrapDrop);
}

#[test]
fn orphan_bootstrap_capturing_returned_error_recovers_publicly128() {
    let (fixture, expected) = first_effect_orphan128(FirstEffectOutcome128::ReturnError);
    public_first_effect128(&fixture, &expected, FirstRecovery128::BootstrapError);
}

#[test]
fn malformed_initial_fences_are_refused_before_native_admission128() {
    for case in [
        "unknown_field",
        "duplicate_phase",
        "wrong_schema",
        "wrong_phase",
        "wrong_format",
        "missing_control",
        "oversized",
    ] {
        let (fixture, expected) = first_effect_orphan128(FirstEffectOutcome128::Drop);
        let original = fixture.bytes("authority.pending.json").unwrap();
        let mut value: serde_json::Value = serde_json::from_slice(&original).unwrap();
        let bytes = match case {
            "unknown_field" => {
                value["future"] = true.into();
                serde_json::to_vec(&value).unwrap()
            }
            "duplicate_phase" => {
                let mut bytes = original;
                bytes.pop();
                bytes.extend_from_slice(b",\"phase\":\"initializing\"}");
                bytes
            }
            "wrong_schema" => {
                value["schema_version"] = 3.into();
                serde_json::to_vec(&value).unwrap()
            }
            "wrong_phase" => {
                value["phase"] = "preparing".into();
                serde_json::to_vec(&value).unwrap()
            }
            "wrong_format" => {
                value["storage_format"] = "unrecognized".into();
                serde_json::to_vec(&value).unwrap()
            }
            "missing_control" => {
                value.as_object_mut().unwrap().remove("recovery");
                serde_json::to_vec(&value).unwrap()
            }
            "oversized" => {
                let mut bytes = original;
                bytes.resize(32 * 1024 + 1, b' ');
                bytes
            }
            _ => unreachable!(),
        };
        block_on(fixture.store.replace(&leaf("authority.pending.json"), &bytes)).unwrap();
        public_first_effect128(&fixture, &expected, FirstRecovery128::RefuseBeforeAdmission);
        eprintln!("FIRST_EFFECT128_MALFORMED case={case} refused_before_admission=true");
    }
}

#[test]
fn changed_originals_or_later_resources_prevent_orphan_bootstrap128() {
    for case in [
        "wrong_session",
        "metadata",
        "permissions",
        "recovery",
        "authority",
        "archive",
        "counter",
        "backup",
        "permissions_preimage",
        "recovery_preimage",
        "write_resource",
        "archive_temp",
        "old_sentinel",
        "publication",
    ] {
        let (fixture, expected) = first_effect_orphan128(FirstEffectOutcome128::Drop);
        match case {
            "wrong_session" => {
                let mut value: serde_json::Value =
                    serde_json::from_slice(&fixture.bytes("authority.pending.json").unwrap()).unwrap();
                value["session_id"] = "another-session128".into();
                block_on(
                    fixture
                        .store
                        .replace(&leaf("authority.pending.json"), &serde_json::to_vec(&value).unwrap()),
                )
                .unwrap();
            }
            "metadata" | "authority" | "archive" => {
                let name = match case {
                    "metadata" => MANIFEST_FILE,
                    "authority" => "authority.json",
                    _ => EVENTS_FILE,
                };
                let mut bytes = fixture.bytes(name).unwrap();
                bytes.push(b'\n');
                block_on(fixture.store.replace(&leaf(name), &bytes)).unwrap();
            }
            _ => {
                let name = match case {
                    "counter" => COUNTER29,
                    "permissions" => "permissions.json",
                    "recovery" => "recovery.json",
                    "backup" => BACKUP,
                    "permissions_preimage" => "permissions.import-v7.preimage",
                    "recovery_preimage" => "recovery.import-v7.preimage",
                    "write_resource" => WRITE46,
                    "archive_temp" => CONVERSATION_MIGRATION_TEMP_FILE,
                    "old_sentinel" => OLD_BACKUP,
                    "publication" => "publication.pending.json",
                    _ => unreachable!(),
                };
                let payload = match case {
                    "permissions" => trogonai_harness_session::durable_state_codec::encode_permission_state(
                        &expected.permission_state,
                    )
                    .unwrap()
                    .into_bytes(),
                    "recovery" => b"{\"conversation_seq\":0,\"checkpoint\":null}\n".to_vec(),
                    "counter" => b"7".to_vec(),
                    _ => b"foreign-owned128".to_vec(),
                };
                block_on(fixture.store.replace(&leaf(name), &payload)).unwrap();
            }
        }
        public_first_effect128(&fixture, &expected, FirstRecovery128::RefuseAfterAdmission);
        eprintln!("FIRST_EFFECT128_FOREIGN case={case} refused_after_witnessed_admission=true");
    }
}
fn rollback_retirement128(target: FirstEffectTarget128, outcome: FirstEffectOutcome128) {
    let fixture = source_fixture128(Faults::paused(Cut::Rename));
    let expected = fixture.source_state29();
    let mut future = Box::pin(fixture.import());
    pause_once(future.as_mut());
    drop(future);
    fixture.heal();
    assert_eq!(fixture.schema(), 7);
    let counter: u64 = serde_json::from_slice(&fixture.bytes(COUNTER29).unwrap()).unwrap();
    assert_eq!(counter, 1, "FIRST128_REAL_RESERVATION_REQUIRED");
    public_first_effect128(&fixture, &expected, FirstRecovery128::Retirement { target, outcome });
}

#[test]
fn restored_refreshed_fence_drop_retries_publicly128() {
    rollback_retirement128(FirstEffectTarget128::RefreshedFence, FirstEffectOutcome128::Drop);
}

#[test]
fn restored_refreshed_fence_error_retries_publicly128() {
    rollback_retirement128(FirstEffectTarget128::RefreshedFence, FirstEffectOutcome128::ReturnError);
}

#[test]
fn restored_intent_removed_drop_retries_publicly128() {
    rollback_retirement128(FirstEffectTarget128::IntentRemoved, FirstEffectOutcome128::Drop);
}

#[test]
fn restored_intent_removed_error_retries_publicly128() {
    rollback_retirement128(FirstEffectTarget128::IntentRemoved, FirstEffectOutcome128::ReturnError);
}

#[test]
fn restored_fence_removed_drop_retries_publicly128() {
    rollback_retirement128(FirstEffectTarget128::FenceRemoved, FirstEffectOutcome128::Drop);
}

#[test]
fn restored_fence_removed_error_retries_publicly128() {
    rollback_retirement128(FirstEffectTarget128::FenceRemoved, FirstEffectOutcome128::ReturnError);
}

fn committed_fence_removed128(outcome: FirstEffectOutcome128, label: &str) {
    let fixture = source_fixture128(quiet29());
    let expected = fixture.source_state29();
    fixture.seen.lock().unwrap().first_effect128 = Some(FirstEffectCut128 {
        outcome,
        hits: 0,
        target: FirstEffectTarget128::CommittedFenceRemoved,
        refreshed: false,
    });
    if matches!(outcome, FirstEffectOutcome128::Drop) {
        let mut future = Box::pin(fixture.import());
        pause_once(future.as_mut());
        let paused = snapshot(&fixture.scratch.0);
        drop(future);
        assert_eq!(snapshot(&fixture.scratch.0), paused);
    } else {
        let result = block_on(fixture.import());
        assert!(
            matches!(result, Err(ConversationStorageError::Marker(MarkerError::Host(HostFailureError::Other(ref text)))) if text == "first128-after-real-directory-sync")
        );
    }
    assert_eq!(fixture.seen.lock().unwrap().first_effect128.as_ref().unwrap().hits, 1);
    fixture.heal();
    assert_eq!(fixture.schema(), 7);
    assert!(!fixture.scratch.0.join("authority.pending.json").exists());
    assert!(!fixture.scratch.0.join("authority.json").exists());
    let intent: serde_json::Value = serde_json::from_slice(&fixture.bytes(INTENT).unwrap()).unwrap();
    assert_eq!(intent["phase"], "committed");
    fixture.export(label);
    public_first_effect128(&fixture, &expected, FirstRecovery128::Reopen);
}

#[test]
fn committed_schema7_fence_removed_drop_recovers_currently128() {
    committed_fence_removed128(FirstEffectOutcome128::Drop, "committed-fence-removed-drop128");
}

#[test]
fn committed_schema7_fence_removed_error_recovers_currently128() {
    committed_fence_removed128(FirstEffectOutcome128::ReturnError, "committed-fence-removed-error128");
}
fn genuine_schema1_transition128() -> Vec<u8> {
    let entropy = FixedEntropy::zeroed();
    AuthorityIntent {
        session_id: SessionId::new(ID).unwrap(),
        operation_id: EventIdentifier::generate(&entropy),
        kind: AuthorityKind::SessionCreate,
        authority_id: EventIdentifier::generate(&entropy),
        prior: None,
        proposed: CommitPosition {
            log_generation: EventIdentifier::generate(&entropy),
            through_seq: NonZeroU64::MIN,
            through_event_id: EventIdentifier::generate(&entropy),
            through_event_log_bytes: NonZeroU64::MIN,
        },
    }
    .encode()
    .unwrap()
    .into_bytes()
}

#[test]
fn genuine_schema1_transition_keeps_existing_public_routing128() {
    let fixture = source_fixture128(quiet29());
    let expected = fixture.source_state29();
    let bytes = genuine_schema1_transition128();
    trogonai_harness_session::authority::parse_authority_transition(&bytes).unwrap();
    block_on(fixture.store.replace(&leaf("authority.pending.json"), &bytes)).unwrap();
    let before = snapshot(&fixture.scratch.0);
    assert!(
        !block_on(trogonai_harness_session::conversation_storage::legacy_import_recovery_needed(&fixture.store))
            .unwrap()
    );
    assert_eq!(snapshot(&fixture.scratch.0), before);
    public_first_effect128(&fixture, &expected, FirstRecovery128::LegacyTransition);
}

#[test]
fn escaped_duplicate_new_and_schema1_discriminators_refuse_before_effects128() {
    let fixture = source_fixture128(quiet29());
    let expected = fixture.source_state29();
    let original = String::from_utf8(genuine_schema1_transition128()).unwrap();
    let bytes = original.replacen(
        "\"schema_version\":1",
        "\"schema_version\":2,\"schema\\u005fversion\":1",
        1,
    );
    assert_ne!(bytes, original, "FIRST128_DUPLICATE_FIXTURE_REPLACEMENT_REQUIRED");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&bytes).unwrap()["schema_version"],
        1
    );
    block_on(fixture.store.replace(&leaf("authority.pending.json"), bytes.as_bytes())).unwrap();
    public_first_effect128(&fixture, &expected, FirstRecovery128::RefuseBeforeAdmission);
}

fn large_first_effect_orphan135(outcome: FirstEffectOutcome128) -> (Fixture, State29) {
    let fixture = source_fixture128(quiet29());
    let expected = fixture.source_state29();
    let mut metadata = OLD_METADATA.as_bytes().to_vec();
    metadata.resize(65_537, b' ');
    std::fs::write(fixture.scratch.0.join(MANIFEST_FILE), &metadata).unwrap();
    assert!(fixture.source_state29() == expected, "FIRST135_LARGE_SOURCE_MUST_READ");
    let before = snapshot(&fixture.scratch.0);
    pause_large_first_effect135(&fixture, outcome);
    let captured = snapshot(&fixture.scratch.0);
    let bytes = fixture
        .bytes("authority.pending.json")
        .expect("FIRST135_FENCE_REQUIRED");
    assert!(bytes.len() <= 32 * 1024);
    let fence: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(fence["schema_version"], 2);
    assert_eq!(fence["storage_format"], "conversation_import_v7_first_effect_v1");
    assert_eq!(fence["phase"], "initializing");
    assert_eq!(fence["session_id"], ID);
    assert_eq!(
        fence["metadata"],
        serde_json::json!({"Present":{"bytes":metadata.len(),"checksum":trogonai_harness_types::ContentHash::of(&metadata)}})
    );
    for (name, entry) in &before {
        if name != Path::new(".") {
            assert_eq!(
                captured.get(name),
                Some(entry),
                "FIRST135_ORIGINAL_CHANGED name={name:?}"
            );
        }
    }
    assert_eq!(captured.len(), before.len() + 1, "FIRST135_UNOWNED_EARLY_RESOURCE");
    (fixture, expected)
}

fn pause_large_first_effect135(fixture: &Fixture, outcome: FirstEffectOutcome128) {
    fixture.seen.lock().unwrap().first_effect128 = Some(FirstEffectCut128 {
        outcome,
        hits: 0,
        target: FirstEffectTarget128::FirstPublication,
        refreshed: false,
    });
    if matches!(outcome, FirstEffectOutcome128::Drop) {
        let mut future = Box::pin(fixture.import());
        pause_once(future.as_mut());
        drop(future);
    } else {
        assert!(matches!(
            block_on(fixture.import()),
            Err(ConversationStorageError::Durable(
                trogonai_harness_host::private_state::DurableError::Indeterminate(
                    HostFailureError::Other(ref text)
                )
            )) if text == "first128-after-real-directory-sync"
        ));
    }
    assert_eq!(fixture.seen.lock().unwrap().first_effect128.as_ref().unwrap().hits, 1);
    let captured = snapshot(&fixture.scratch.0);
    fixture.heal();
    assert_eq!(snapshot(&fixture.scratch.0), captured, "FIRST135_HEAL_CHANGED_DISK");
    assert!(fixture.bytes(INTENT).is_none(), "FIRST135_INTENT_PRECEDED_FENCE");
    assert!(!fixture.scratch.0.join("metadata.import-v7.preimage").exists());
    assert!(!fixture.scratch.0.join(WRITE46).exists());
    assert!(!fixture.scratch.0.join(COUNTER29).exists());
}

#[test]
fn large_v4_first_effect_drop_recovers_publicly135() {
    let (fixture, expected) = large_first_effect_orphan135(FirstEffectOutcome128::Drop);
    public_first_effect128(&fixture, &expected, FirstRecovery128::Reopen);
}

#[test]
fn large_v4_first_effect_error_recovers_publicly135() {
    let (fixture, expected) = large_first_effect_orphan135(FirstEffectOutcome128::ReturnError);
    public_first_effect128(&fixture, &expected, FirstRecovery128::Reopen);
}

#[test]
fn large_v4_orphan_bootstrap_drop_recovers_publicly135() {
    let (fixture, expected) = large_first_effect_orphan135(FirstEffectOutcome128::Drop);
    public_first_effect128(&fixture, &expected, FirstRecovery128::BootstrapDrop);
}

#[test]
fn large_v4_orphan_bootstrap_error_recovers_publicly135() {
    let (fixture, expected) = large_first_effect_orphan135(FirstEffectOutcome128::Drop);
    public_first_effect128(&fixture, &expected, FirstRecovery128::BootstrapError);
}

#[test]
fn v4_orphan_foreign_metadata_preimage_is_refused135() {
    let (fixture, expected) = first_effect_orphan128(FirstEffectOutcome128::Drop);
    block_on(
        fixture
            .store
            .replace(&leaf("metadata.import-v7.preimage"), OLD_METADATA.as_bytes()),
    )
    .unwrap();
    public_first_effect128(&fixture, &expected, FirstRecovery128::RefuseAfterAdmission);
}
