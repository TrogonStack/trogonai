use futures_executor::block_on;
use trogonai_harness_host::Mode;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::counting::CountingPrivateDir;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_permissions::session_state::{
    ConfirmedDecision, DisplayIdentity, RuleId, RuleIdentity, RuleKey, RuleKind, SessionPermissions, SessionRule,
};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::{ModelId, Profile, UserTurn};

use crate::durable_state::DurableSessionPreferences;
use crate::event_log_session::write_event_log_session;
use crate::log_markers::OpenMode;
use crate::migration::MigrationSettings;
use crate::root::SessionsRoot;

use super::*;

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
        model: ModelId::new("rust/test1").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
    }
}

fn state(id: &str, updated_at: i64, turns: &[(&str, &str)]) -> DurableSessionState {
    let mut state = DurableSessionState::new(
        SessionId::new(id).expect("a session id"),
        WorkspaceRoot::new("/projects/trogonai").expect("an absolute root"),
        UnixMillis::new(100),
        preferences(),
    );
    state.updated_at = UnixMillis::new(updated_at);
    state.history = DurableHistory::new(
        turns
            .iter()
            .map(|(user, assistant)| HistoryTurn::from(AssistantHistoryTurn::new(UserTurn::new(*user), *assistant)))
            .collect(),
    );
    state
}

fn encoded(state: &DurableSessionState) -> Vec<u8> {
    encode_loaded(state).expect("state encodes").value
}

fn adapter() -> NativeEmbedSessionStore {
    adapter_with_home().0
}

fn adapter_with_home() -> (NativeEmbedSessionStore, Arc<MemoryPrivateDir>) {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
    (adapter_over(home.as_ref()), home)
}

fn adapter_over(home: &dyn trogonai_harness_host::PrivateDirHandle) -> NativeEmbedSessionStore {
    let root =
        block_on(SessionsRoot::from_home(home, "/home/ada", OpenMode::Writable)).expect("a writable sessions root");
    let store = SessionStore::new(
        root,
        WorkspaceRoot::new("/projects/trogonai").expect("an absolute root"),
        Arc::new(Settings),
    );
    let clock = FixedClock::new();
    NativeEmbedSessionStore::new(
        store,
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock)),
        CancelToken::new(),
        Arc::new(Tracer::disabled()),
    )
}

#[test]
fn compatibility_totals_only_replacements_change_revision_and_reject_stale_cas() {
    let adapter = adapter();
    let mut first = state("compatibility-totals-cas", 200, &[]);
    first.total_input_tokens = 17;
    first.total_output_tokens = 5;
    let revision = block_on(adapter.commit_encoded(&encoded(&first), None)).unwrap();
    let loaded = block_on(adapter.load_encoded(&first.id)).unwrap().unwrap();
    let restored = decode_state(std::str::from_utf8(&loaded.value).unwrap(), DecodeLimits::default()).unwrap();
    assert_eq!((restored.total_input_tokens, restored.total_output_tokens), (17, 5));
    assert!(restored.reply_usage.is_empty());
    assert_eq!(loaded.revision, revision);
    let mut next = restored.clone();
    next.total_input_tokens = 31;
    next.total_output_tokens = 9;
    let next_revision = block_on(adapter.commit_encoded(&encoded(&next), Some(&revision))).unwrap();
    assert_ne!(next_revision, revision);
    let mut stale = next.clone();
    stale.total_input_tokens = 50;
    assert_eq!(
        block_on(adapter.commit_encoded(&encoded(&stale), Some(&revision))),
        Err(NativeEmbedSessionStoreError::RevisionConflict)
    );
    let loaded = block_on(adapter.load_encoded(&first.id)).unwrap().unwrap();
    assert_eq!(loaded.revision, next_revision);
    let restored = decode_state(std::str::from_utf8(&loaded.value).unwrap(), DecodeLimits::default()).unwrap();
    assert_eq!((restored.total_input_tokens, restored.total_output_tokens), (31, 9));
    assert!(restored.reply_usage.is_empty());
}

#[test]
fn component_images_survive_native_appends_and_preferences() {
    let (adapter, _home) = adapter_with_home();
    let mut first = state("native-control-image", 200, &[]);
    let bytes = trogonai_harness_text::base64::decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==",
    )
    .unwrap();
    let digest = ContentHash::of(&bytes).to_string();
    let mut user = UserTurn::new("inspect");
    user.images.push(trogonai_harness_types::ImageAttachment {
        id: 1,
        path: "never-opened.png".into(),
        media_type: "image/png".into(),
        snapshot_path: Some(format!("images/image-1-{}.bin", &digest[..16])),
        snapshot_sha256: Some(digest.clone()),
    });
    first.history = DurableHistory::new(vec![HistoryTurn::from(AssistantHistoryTurn::new(user, "answer"))]);
    let images = std::collections::BTreeMap::from([(digest, bytes)]);
    let dropped = ContentHash::of(b"explicitly dropped image").to_string();
    first.history.turns_mut()[0]
        .user_mut()
        .unwrap()
        .images
        .push(trogonai_harness_types::ImageAttachment {
            id: 2,
            path: "dropped.png".into(),
            media_type: "image/png".into(),
            snapshot_path: Some(format!("images/image-2-{}.bin", &dropped[..16])),
            snapshot_sha256: Some(dropped.clone()),
        });
    {
        let generation = |value| std::num::NonZeroU64::new(value).unwrap();
        first.permission_state = SessionPermissions::from_rules(
            generation(3),
            vec![SessionRule::new(
                RuleId::new(generation(1)),
                RuleKey::new(RuleKind::Command, RuleIdentity::new("git status").unwrap()),
                DisplayIdentity::new("git status").unwrap(),
                ConfirmedDecision::Allow,
                generation(2),
            )],
        )
        .unwrap();
    }
    let envelope = crate::session_envelope::encode_session_envelope(
        std::str::from_utf8(&encoded(&first)).unwrap(),
        &images,
        std::slice::from_ref(&dropped),
    );
    let revision = block_on(adapter.commit_component(envelope.as_bytes(), None)).unwrap();
    {
        let mut native = block_on(adapter.store.resume_for_write(
            &first.id,
            &ResumeOptions::default(),
            &NoImageRepair,
            &adapter.wait(),
            &adapter.host(),
        ))
        .unwrap();
        block_on(native.append_event(
            crate::loaded_writable::SessionUpdate::PreferencesChanged(crate::event_log::PreferencesChanged {
                provider: None,
                model: Some(ModelId::new("test/new-model").unwrap()),
                effort: None,
                fast_mode: None,
                service_tier: None,
            }),
            300,
            &Tracer::disabled(),
        ))
        .unwrap();
    }
    let permissions = trogonai_harness_permissions::session_state::SessionPermissions::from_rules(
        std::num::NonZeroU64::new(5).unwrap(),
        Vec::new(),
    )
    .unwrap();
    {
        let mut native = block_on(adapter.store.resume_for_write(
            &first.id,
            &ResumeOptions::default(),
            &NoImageRepair,
            &adapter.wait(),
            &adapter.host(),
        ))
        .unwrap();
        block_on(native.replace_permission_state(permissions.clone(), 301)).unwrap();
        block_on(native.rename_conversation("renamed after preference edit")).unwrap();
    }
    let loaded = block_on(adapter.load_component(&first.id)).unwrap().unwrap();
    let (text, restored, notices) =
        crate::session_envelope::decode_session_envelope(std::str::from_utf8(&loaded.value).unwrap());
    let current = decode_state(&text, DecodeLimits::default()).unwrap();
    assert_eq!(current.preferences.model.as_str(), "test/new-model");
    assert_eq!(current.permission_state, permissions);
    assert_eq!(
        block_on(adapter.commit_component(envelope.as_bytes(), Some(&revision))),
        Err(NativeEmbedSessionStoreError::RevisionConflict)
    );
    assert_ne!(loaded.revision, revision);
    assert_eq!(restored, images);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].sha256_hex, dropped);
    {
        let mut native = block_on(adapter.store.resume_for_write(
            &first.id,
            &ResumeOptions::default(),
            &NoImageRepair,
            &adapter.wait(),
            &adapter.host(),
        ))
        .unwrap();
        block_on(native.append_event(
            crate::loaded_writable::SessionUpdate::HistoryTurnCommitted(crate::event_log::HistoryTurnCommitted {
                conversation_language: native.state().conversation_language.clone(),
                total_input_tokens: 0,
                total_output_tokens: 0,
                work_id: None,
                turn: HistoryTurn::from(AssistantHistoryTurn::new(
                    UserTurn::new("native question"),
                    "native answer",
                )),
            }),
            400,
            &Tracer::disabled(),
        ))
        .unwrap();
    }
    let loaded = block_on(adapter.load_component(&first.id)).unwrap().unwrap();
    let (text, restored, notices) =
        crate::session_envelope::decode_session_envelope(std::str::from_utf8(&loaded.value).unwrap());
    let current = decode_state(&text, DecodeLimits::default()).unwrap();
    assert_eq!(current.history.len(), 2);
    assert_eq!(restored, images);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].sha256_hex, dropped);
}

#[test]
fn component_replacement_survives_post_rename_directory_faults() {
    for (directory_fault, fault) in [true, false]
        .into_iter()
        .flat_map(|kind| (1..=10).map(move |fault| (kind, fault)))
    {
        let (adapter, home) = adapter_with_home();
        let mut first = state("image-publication-failure", 200, &[]);
        let bytes = trogonai_harness_text::base64::decode(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==",
        )
        .unwrap();
        let digest = ContentHash::of(&bytes).to_string();
        let mut user = UserTurn::new("inspect");
        user.images.push(trogonai_harness_types::ImageAttachment {
            id: 1,
            path: "never-opened.png".into(),
            media_type: "image/png".into(),
            snapshot_path: Some(format!("images/image-1-{}.bin", &digest[..16])),
            snapshot_sha256: Some(digest.clone()),
        });
        first.history = DurableHistory::new(vec![HistoryTurn::from(AssistantHistoryTurn::new(user, "answer"))]);
        let images = std::collections::BTreeMap::from([(digest, bytes)]);
        let envelope = crate::session_envelope::encode_session_envelope(
            std::str::from_utf8(&encoded(&first)).unwrap(),
            &images,
            &[],
        );
        let _initial_revision = block_on(adapter.commit_component(envelope.as_bytes(), None)).unwrap();
        let mut old = first.clone();
        for _ in 0..3 {
            old.history.push(HistoryTurn::from(AssistantHistoryTurn::new(
                UserTurn::new("old question"),
                "old answer",
            )));
        }
        old.recovery_checkpoint = Some(crate::durable_state::RecoveryCheckpoint {
            disposition: crate::durable_state::RecoveryCheckpointDisposition::Continuable,
            turn_id: std::num::NonZeroU64::new(250).unwrap(),
            user: UserTurn::new("pending"),
            assistant_source: crate::durable::DurableBytes::new("partial"),
            execution: Default::default(),
            cause: trogonai_harness_types::ModelRecoveryCause::NetworkInterrupted,
            action: trogonai_harness_types::ModelRecoveryAction::ContinuingResponse,
            tool_state: crate::durable_state::RecoveryToolState::Uncertain,
            authority: crate::turn_authority::TurnAuthority::new(
                trogonai_harness_types::ProviderId::Gateway,
                old.preferences.model.clone(),
            ),
            requested_fast_mode: false,
            fast_mode: false,
            attempts: crate::durable_state::ProviderAttempts::new(std::num::NonZeroUsize::new(3).unwrap()),
        });
        {
            let mut native = block_on(adapter.store.resume_for_write(
                &first.id,
                &ResumeOptions::default(),
                &NoImageRepair,
                &adapter.wait(),
                &adapter.host(),
            ))
            .unwrap();
            for turn in old.history.turns().iter().skip(1) {
                block_on(native.append_event(
                    crate::loaded_writable::SessionUpdate::HistoryTurnCommitted(
                        crate::event_log::HistoryTurnCommitted {
                            conversation_language: native.state().conversation_language.clone(),
                            total_input_tokens: 0,
                            total_output_tokens: 0,
                            work_id: None,
                            turn: turn.clone(),
                        },
                    ),
                    300,
                    &Tracer::disabled(),
                ))
                .unwrap();
            }
            old.permission_state = trogonai_harness_permissions::session_state::SessionPermissions::from_rules(
                std::num::NonZeroU64::new(5).unwrap(),
                Vec::new(),
            )
            .unwrap();
            block_on(native.replace_permission_state(old.permission_state.clone(), 301)).unwrap();
            block_on(native.append_event(
                crate::loaded_writable::SessionUpdate::RecoveryCheckpointSet(crate::event_log::RecoveryCheckpointSet {
                    checkpoint: old.recovery_checkpoint.clone().unwrap(),
                }),
                301,
                &Tracer::disabled(),
            ))
            .unwrap();
        }
        let revision = block_on(adapter.load_component(&first.id)).unwrap().unwrap().revision;
        let replacement = envelope.clone();
        if directory_fault {
            home.faults().fail_dir_sync_at(fault);
        } else {
            home.faults().fail_file_sync_at(fault);
        }
        let result = block_on(adapter.commit_component(replacement.as_bytes(), Some(&revision)));
        home.faults().fail_dir_sync_at(u32::MAX);
        home.faults().fail_file_sync_at(u32::MAX);
        {
            let mut native = block_on(adapter.store.resume_for_write(
                &first.id,
                &ResumeOptions::default(),
                &NoImageRepair,
                &adapter.wait(),
                &adapter.host(),
            ))
            .unwrap();
            block_on(native.rename_conversation("renamed after interrupted publication")).unwrap();
        }
        let loaded = block_on(adapter.load_component(&first.id))
            .unwrap_or_else(|e| panic!("fault {fault}, commit {result:?}: {e:?}"))
            .unwrap();
        let (text, restored, _) =
            crate::session_envelope::decode_session_envelope(std::str::from_utf8(&loaded.value).unwrap());
        let current = decode_state(&text, DecodeLimits::default()).unwrap();
        assert_eq!(restored, images);
        if current.history.len() == 1 {
            assert_eq!(current.permission_state, first.permission_state);
            assert_eq!(current.preferences.model.as_str(), "rust/test1", "fault {fault}");
            assert!(current.recovery_checkpoint.is_none(), "fault {fault}");
        } else {
            assert_eq!(current.permission_state, old.permission_state);
            assert_eq!(current.history.len(), 4, "fault {fault}");
            assert_eq!(current.preferences.model.as_str(), "rust/test1", "fault {fault}");
            assert!(current.recovery_checkpoint.is_some(), "fault {fault}");
        }
    }
}

struct Snapshots;
impl crate::recover_copy::RecoveredSnapshots for Snapshots {
    fn copy(
        &self,
        images: &std::path::Path,
        image: &trogonai_harness_types::ImageAttachment,
    ) -> Result<trogonai_harness_types::ImageAttachment, trogonai_harness_images::SnapshotUnavailableError> {
        let mut copied = image.clone();
        copied.snapshot_path = Some(
            images
                .join(crate::SnapshotLeaf::of(image).unwrap().as_str())
                .to_string_lossy()
                .into_owned(),
        );
        Ok(copied)
    }
}
struct Replay;
#[async_trait::async_trait]
impl crate::recover_copy::RecoveredReplay for Replay {
    async fn reads_through(
        &self,
        _: &mut crate::child_store::SessionChildCapability,
        _: &trogonai_harness_types::CommandOutputReplayDescriptor,
    ) -> bool {
        false
    }
}

struct Counting(std::sync::atomic::AtomicU8);
impl Entropy for Counting {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    }
}

/// Leaves the end of a session's event log half-written, as a run that died mid-append does.
fn tear_events_tail(home: &Arc<MemoryPrivateDir>, id: &SessionId) {
    let dir = home
        .dir(Profile::DIR_NAME)
        .unwrap()
        .dir(Profile::SESSIONS_DIR)
        .unwrap()
        .dir(id.as_str())
        .unwrap();
    let mut file = block_on(trogonai_harness_host::PrivateDirHandle::open_existing_child_file(
        dir.as_ref(),
        &trogonai_harness_host::LeafName::new(crate::log_markers::EVENTS_FILE).unwrap(),
    ))
    .unwrap()
    .unwrap();
    let offset = block_on(file.stat()).unwrap().size;
    block_on(file.write_at(offset, b"{\"schema_version\":")).unwrap();
    home.faults().fail_file_sync_at(1);
    assert!(block_on(file.sync()).is_err());
    home.faults().fail_file_sync_at(u32::MAX);
}

#[test]
fn recovery_copy_classifies_torn_current_journal_before_publication_scan() {
    for image_bearing in [false, true] {
        let (adapter, home) = adapter_with_home();
        let mut first = state("torn-recovery", 200, &[("safe prefix", "answer")]);
        if image_bearing {
            let bytes = trogonai_harness_text::base64::decode(
                "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==",
            )
            .unwrap();
            let digest = ContentHash::of(&bytes).to_string();
            first.history.turns_mut()[0]
                .user_mut()
                .unwrap()
                .images
                .push(trogonai_harness_types::ImageAttachment {
                    id: 1,
                    path: "original.png".into(),
                    media_type: "image/png".into(),
                    snapshot_path: Some(format!("images/image-1-{}.bin", &digest[..16])),
                    snapshot_sha256: Some(digest.clone()),
                });
            first.component_images.insert(digest, Some(bytes));
        }
        let images = first
            .component_images
            .iter()
            .filter_map(|(digest, bytes)| bytes.clone().map(|bytes| (digest.clone(), bytes)))
            .collect();
        let envelope = crate::session_envelope::encode_session_envelope(
            std::str::from_utf8(&encoded(&first)).unwrap(),
            &images,
            &[],
        );
        block_on(adapter.commit_component(envelope.as_bytes(), None)).unwrap();
        tear_events_tail(&home, &first.id);
        let support = crate::recover_copy::RecoverySupport {
            snapshots: &Snapshots,
            replay: &Replay,
        };
        let entropy = Counting(std::sync::atomic::AtomicU8::new(1));
        let mut host = adapter.host();
        host.entropy = &entropy;
        let tracer = Arc::new(
            Tracer::new(adapter.clock.clone()).with_sink(Arc::new(trogonai_harness_host::trace::StderrTraceSink)),
        );
        host.tracer = &tracer;
        let recovered = block_on(adapter.store.recover_session_copy(
            &first.id,
            &Options::default(),
            &support,
            &adapter.wait(),
            &host,
        ));
        assert!(recovered.is_ok(), "image_bearing={image_bearing}: {recovered:?}");
        let recovered = recovered.unwrap();
        assert_ne!(
            recovered.status,
            crate::store_types::SessionRecoveryStatus::Indeterminate
        );
        assert_eq!(recovered.history_len, 1);
        let restored = block_on(adapter.load_encoded(&recovered.recovered_session_id))
            .unwrap()
            .unwrap();
        let restored = decode_state(std::str::from_utf8(&restored.value).unwrap(), DecodeLimits::default()).unwrap();
        assert_eq!(restored.history.len(), 1);
        assert_eq!(restored.history.turns()[0].user().unwrap().text, "safe prefix");
    }
}

/// Stops a run at one named point.
struct StopsAt(crate::log::Boundary);

impl crate::log::CrashPoints for StopsAt {
    fn at(&self, point: crate::log::Boundary) -> Result<(), crate::log::InterruptedError> {
        if point == self.0 {
            return Err(crate::log::InterruptedError(point));
        }
        Ok(())
    }
}

/// What a session directory holds, name by name, so a run that must not touch it can be shown not to have.
fn contents_of(home: &Arc<MemoryPrivateDir>, id: &SessionId) -> Vec<(String, Option<Vec<u8>>)> {
    let dir = home
        .dir(Profile::DIR_NAME)
        .unwrap()
        .dir(Profile::SESSIONS_DIR)
        .unwrap()
        .dir(id.as_str())
        .unwrap();
    dir.names()
        .into_iter()
        .map(|name| {
            let bytes = dir.read(&name);
            (name, bytes)
        })
        .collect()
}

#[test]
fn a_recovery_stopped_before_publishing_its_latest_pointer_leaves_a_whole_session_the_next_run_points_at() {
    let (adapter, home) = adapter_with_home();
    let first = state("torn-recovery", 200, &[("safe prefix", "answer")]);
    let envelope = crate::session_envelope::encode_session_envelope(
        std::str::from_utf8(&encoded(&first)).unwrap(),
        &std::collections::BTreeMap::new(),
        &[],
    );
    block_on(adapter.commit_component(envelope.as_bytes(), None)).unwrap();
    tear_events_tail(&home, &first.id);
    let project = WorkspaceRoot::new("/projects/trogonai").unwrap();
    let support = crate::recover_copy::RecoverySupport {
        snapshots: &Snapshots,
        replay: &Replay,
    };
    let entropy = Counting(std::sync::atomic::AtomicU8::new(1));
    let mut host = adapter.host();
    host.entropy = &entropy;
    let source_before = contents_of(&home, &first.id);

    let stopping = Options {
        crash_points: Arc::new(StopsAt(crate::log::Boundary::BeforeRecoveryLatestPublication)),
        ..Options::default()
    };
    let stopped = block_on(
        adapter
            .store
            .recover_session_copy(&first.id, &stopping, &support, &adapter.wait(), &host),
    );

    assert!(
        matches!(stopped, Err(crate::recover_copy::SessionRecoveryError::Indeterminate)),
        "a run stopped there cannot say what it left: {stopped:?}"
    );
    assert_eq!(
        contents_of(&home, &first.id),
        source_before,
        "the session being recovered is left as it was found"
    );
    let left = block_on(adapter.list()).unwrap();
    assert_eq!(
        left.len(),
        1,
        "the recovered session was published before the stop: {left:?}"
    );
    let orphan = left[0].id.clone();
    assert_ne!(orphan, first.id);
    let restored = block_on(adapter.load_encoded(&orphan)).unwrap().unwrap();
    let restored = decode_state(std::str::from_utf8(&restored.value).unwrap(), DecodeLimits::default()).unwrap();
    assert_eq!(
        restored.history.len(),
        1,
        "it is a whole session, not a half-written one"
    );
    assert_eq!(restored.history.turns()[0].user().unwrap().text, "safe prefix");
    assert_eq!(
        block_on(adapter.store.latest_pointer(&project)).unwrap(),
        None,
        "the stop came before the pointer was written"
    );
    assert_eq!(
        block_on(adapter.store.pending_latest_session_id(&project)).unwrap(),
        None
    );

    let next =
        block_on(
            adapter
                .store
                .recover_session_copy(&first.id, &Options::default(), &support, &adapter.wait(), &host),
        )
        .expect("the next run recovers the session again");
    assert_eq!(next.status, crate::store_types::SessionRecoveryStatus::Recovered);
    assert_eq!(
        next.recovered_session_id, orphan,
        "the next run takes up the copy the stopped run left"
    );
    assert_eq!(block_on(adapter.list()).unwrap().len(), 1);
    assert_eq!(
        block_on(adapter.store.latest_pointer(&project))
            .unwrap()
            .map(|pointer| pointer.session_id),
        Some(next.recovered_session_id.clone()),
        "the next run publishes the pointer"
    );
    let resumed = block_on(adapter.store.resume_target_for_write(
        &crate::store_types::ResumeTarget::Last,
        &ResumeOptions::default(),
        &NoImageRepair,
        &adapter.wait(),
        &host,
    ))
    .expect("the project's last session opens");
    assert_eq!(resumed.state().id, next.recovered_session_id);
}

/// A session torn after its safe prefix, and what recovering it needs.
fn torn_source(adapter: &NativeEmbedSessionStore, home: &Arc<MemoryPrivateDir>, id: &str) -> DurableSessionState {
    let first = state(id, 200, &[("safe prefix", "answer")]);
    let envelope = crate::session_envelope::encode_session_envelope(
        std::str::from_utf8(&encoded(&first)).unwrap(),
        &std::collections::BTreeMap::new(),
        &[],
    );
    block_on(adapter.commit_component(envelope.as_bytes(), None)).unwrap();
    tear_events_tail(home, &first.id);
    first
}

fn stopping_before_latest() -> Options {
    Options {
        crash_points: Arc::new(StopsAt(crate::log::Boundary::BeforeRecoveryLatestPublication)),
        ..Options::default()
    }
}

#[test]
fn two_stopped_recoveries_and_one_that_finishes_leave_one_recovered_session() {
    let (adapter, home) = adapter_with_home();
    let first = torn_source(&adapter, &home, "torn-twice");
    let project = WorkspaceRoot::new("/projects/trogonai").unwrap();
    let support = crate::recover_copy::RecoverySupport {
        snapshots: &Snapshots,
        replay: &Replay,
    };
    let entropy = Counting(std::sync::atomic::AtomicU8::new(1));
    let mut host = adapter.host();
    host.entropy = &entropy;
    let source_before = contents_of(&home, &first.id);

    for run in 0..2 {
        let stopped = block_on(adapter.store.recover_session_copy(
            &first.id,
            &stopping_before_latest(),
            &support,
            &adapter.wait(),
            &host,
        ));
        assert!(
            matches!(stopped, Err(crate::recover_copy::SessionRecoveryError::Indeterminate)),
            "run {run}: {stopped:?}"
        );
        let left = block_on(adapter.list()).unwrap();
        assert_eq!(left.len(), 1, "run {run} left one copy, not one more: {left:?}");
    }
    let copy = block_on(adapter.list()).unwrap()[0].id.clone();

    let finished =
        block_on(
            adapter
                .store
                .recover_session_copy(&first.id, &Options::default(), &support, &adapter.wait(), &host),
        )
        .expect("the third run finishes");

    assert_eq!(finished.status, crate::store_types::SessionRecoveryStatus::Recovered);
    assert_eq!(finished.recovered_session_id, copy);
    let left = block_on(adapter.list()).unwrap();
    assert_eq!(left.len(), 1, "one recovered session, not three: {left:?}");
    let restored = block_on(adapter.load_encoded(&copy)).unwrap().unwrap();
    let restored = decode_state(std::str::from_utf8(&restored.value).unwrap(), DecodeLimits::default()).unwrap();
    assert_eq!(
        restored.history.len(),
        1,
        "the copy holds the safe prefix and nothing else"
    );
    assert_eq!(restored.history.turns()[0].user().unwrap().text, "safe prefix");
    assert_eq!(
        block_on(adapter.store.latest_pointer(&project))
            .unwrap()
            .map(|pointer| pointer.session_id),
        Some(copy)
    );
    assert_eq!(contents_of(&home, &first.id), source_before);
}

#[test]
fn a_recovered_copy_written_to_after_a_stopped_run_is_kept_and_the_next_run_names_another() {
    let (adapter, home) = adapter_with_home();
    let first = torn_source(&adapter, &home, "torn-then-continued");
    let project = WorkspaceRoot::new("/projects/trogonai").unwrap();
    let support = crate::recover_copy::RecoverySupport {
        snapshots: &Snapshots,
        replay: &Replay,
    };
    let entropy = Counting(std::sync::atomic::AtomicU8::new(1));
    let mut host = adapter.host();
    host.entropy = &entropy;
    let stopped = block_on(adapter.store.recover_session_copy(
        &first.id,
        &stopping_before_latest(),
        &support,
        &adapter.wait(),
        &host,
    ));
    assert!(matches!(
        stopped,
        Err(crate::recover_copy::SessionRecoveryError::Indeterminate)
    ));
    let copy = block_on(adapter.list()).unwrap()[0].id.clone();
    let loaded = block_on(adapter.load_encoded(&copy)).unwrap().unwrap();
    let mut continued = decode_state(std::str::from_utf8(&loaded.value).unwrap(), DecodeLimits::default()).unwrap();
    continued.history = DurableHistory::new(
        continued
            .history
            .turns()
            .iter()
            .cloned()
            .chain([HistoryTurn::from(AssistantHistoryTurn::new(
                UserTurn::new("written after the stop"),
                "kept",
            ))])
            .collect(),
    );
    block_on(adapter.commit_encoded(&encoded(&continued), Some(&loaded.revision))).unwrap();
    let written = contents_of(&home, &copy);

    let finished =
        block_on(
            adapter
                .store
                .recover_session_copy(&first.id, &Options::default(), &support, &adapter.wait(), &host),
        )
        .expect("the next run recovers the session again");

    assert_eq!(finished.status, crate::store_types::SessionRecoveryStatus::Recovered);
    assert_ne!(
        finished.recovered_session_id, copy,
        "a copy somebody wrote to is theirs, not this recovery's"
    );
    assert_eq!(contents_of(&home, &copy), written, "the written copy is left as it was");
    assert_eq!(block_on(adapter.list()).unwrap().len(), 2);
    assert_eq!(
        block_on(adapter.store.latest_pointer(&project))
            .unwrap()
            .map(|pointer| pointer.session_id),
        Some(copy),
        "the latest pointer stays on the session somebody wrote to"
    );
}

#[test]
fn the_last_session_after_a_recovery_stopped_before_its_latest_pointer_is_the_recovered_copy() {
    let (adapter, home) = adapter_with_home();
    // Named to sort after any minted id, so a tie on `updated_at` would go the source's way.
    let first = state("zz-torn-source", 200, &[("safe prefix", "answer")]);
    let envelope = crate::session_envelope::encode_session_envelope(
        std::str::from_utf8(&encoded(&first)).unwrap(),
        &std::collections::BTreeMap::new(),
        &[],
    );
    block_on(adapter.commit_component(envelope.as_bytes(), None)).unwrap();
    tear_events_tail(&home, &first.id);
    let project = WorkspaceRoot::new("/projects/trogonai").unwrap();
    let support = crate::recover_copy::RecoverySupport {
        snapshots: &Snapshots,
        replay: &Replay,
    };
    let entropy = Counting(std::sync::atomic::AtomicU8::new(1));
    let mut host = adapter.host();
    host.entropy = &entropy;
    let source_before = contents_of(&home, &first.id);
    let stopping = Options {
        crash_points: Arc::new(StopsAt(crate::log::Boundary::BeforeRecoveryLatestPublication)),
        ..Options::default()
    };
    let stopped = block_on(
        adapter
            .store
            .recover_session_copy(&first.id, &stopping, &support, &adapter.wait(), &host),
    );
    assert!(matches!(
        stopped,
        Err(crate::recover_copy::SessionRecoveryError::Indeterminate)
    ));
    let left = block_on(adapter.list()).unwrap();
    assert_eq!(left.len(), 1, "{left:?}");
    let copy = left[0].id.clone();
    assert!(
        copy.as_str() < first.id.as_str(),
        "the source must sort later for this to test the tie"
    );
    assert_eq!(block_on(adapter.store.latest_pointer(&project)).unwrap(), None);

    let resumed = block_on(adapter.store.resume_target_for_write(
        &crate::store_types::ResumeTarget::Last,
        &ResumeOptions::default(),
        &NoImageRepair,
        &adapter.wait(),
        &host,
    ))
    .expect("the project's last session opens");

    assert_eq!(
        resumed.state().id,
        copy,
        "the copy was written after the session it was read from, so it is the later one"
    );
    assert_eq!(resumed.state().history.turns()[0].user().unwrap().text, "safe prefix");
    drop(resumed);
    assert_eq!(
        contents_of(&home, &first.id),
        source_before,
        "the damaged session is still left as it was found"
    );
}

#[test]
fn failed_component_publication_leaves_no_authoritative_session() {
    let (adapter, home) = adapter_with_home();
    let mut first = state("image-publication-failure", 200, &[]);
    let bytes = trogonai_harness_text::base64::decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==",
    )
    .unwrap();
    let digest = ContentHash::of(&bytes).to_string();
    let mut user = UserTurn::new("inspect");
    user.images.push(trogonai_harness_types::ImageAttachment {
        id: 1,
        path: "never-opened.png".into(),
        media_type: "image/png".into(),
        snapshot_path: Some(format!("images/image-1-{}.bin", &digest[..16])),
        snapshot_sha256: Some(digest.clone()),
    });
    first.history = DurableHistory::new(vec![HistoryTurn::from(AssistantHistoryTurn::new(user, "answer"))]);
    let images = std::collections::BTreeMap::from([(digest, bytes)]);
    let envelope =
        crate::session_envelope::encode_session_envelope(std::str::from_utf8(&encoded(&first)).unwrap(), &images, &[]);
    home.faults().fail_rename();
    assert!(block_on(adapter.commit_component(envelope.as_bytes(), None)).is_err());
    assert!(block_on(adapter.load_component(&first.id)).unwrap().is_none());
    assert!(block_on(adapter.list()).unwrap().is_empty());
}

#[test]
fn create_load_update_stale_list_and_remove_share_native_storage() {
    let adapter = adapter();
    block_on(async {
        let id = SessionId::new("embed-session").expect("a session id");
        let first = state("embed-session", 200, &[("first", "answer")]);

        assert!(adapter.load_encoded(&id).await.expect("load").is_none());
        let first_revision = adapter.commit_encoded(&encoded(&first), None).await.expect("create");
        let loaded = adapter.load_encoded(&id).await.expect("load").expect("stored session");
        assert_eq!(loaded.revision, first_revision);
        let decoded = decode_state(
            std::str::from_utf8(&loaded.value).expect("utf-8"),
            DecodeLimits::default(),
        )
        .expect("durable state");
        assert_eq!(decoded.id, first.id);
        assert_eq!(decoded.updated_at, first.updated_at);
        assert_eq!(decoded.history, first.history);

        let second = state("embed-session", 300, &[("second", "new answer")]);
        let second_revision = adapter
            .commit_encoded(&encoded(&second), Some(&first_revision))
            .await
            .expect("update");
        assert_ne!(second_revision, first_revision);
        assert_eq!(
            adapter
                .commit_encoded(
                    &encoded(&state("embed-session", 400, &[("stale", "write")])),
                    Some(&first_revision),
                )
                .await,
            Err(NativeEmbedSessionStoreError::RevisionConflict)
        );

        let listed = adapter.list().await.expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, id);
        assert_eq!(listed[0].updated_at, UnixMillis::new(300));

        adapter.remove(&id).await.expect("remove");
        assert!(adapter.load_encoded(&id).await.expect("load").is_none());
        adapter.remove(&id).await.expect("idempotent remove");
    });
}

#[test]
fn whole_state_update_replaces_conversation_history_instead_of_appending() {
    let adapter = adapter();
    block_on(async {
        let id = SessionId::new("history-rewrite").expect("a session id");
        let original = state(
            "history-rewrite",
            200,
            &[("old one", "answer one"), ("old two", "answer two")],
        );
        let revision = adapter.commit_encoded(&encoded(&original), None).await.expect("create");
        let replacement = state("history-rewrite", 300, &[("replacement", "only answer")]);
        adapter
            .commit_encoded(&encoded(&replacement), Some(&revision))
            .await
            .expect("replace");

        let loaded = adapter.load_encoded(&id).await.expect("load").expect("stored session");
        let decoded = decode_state(
            std::str::from_utf8(&loaded.value).expect("utf-8"),
            DecodeLimits::default(),
        )
        .expect("durable state");
        assert_eq!(decoded.history.turns(), replacement.history.turns());
        assert_eq!(decoded.history.turns().len(), 1);
    });
}

#[test]
fn expected_revision_for_missing_id_leaves_no_directory_or_lock() {
    let adapter = adapter();
    block_on(async {
        let missing = state("missing-target", 200, &[("never", "written")]);
        let expected = ContentHash::of(b"an older revision");

        assert_eq!(
            adapter.commit_encoded(&encoded(&missing), Some(&expected)).await,
            Err(NativeEmbedSessionStoreError::RevisionConflict)
        );

        let sessions = adapter.store.root().sessions().expect("a sessions directory");
        assert!(
            sessions
                .handle()
                .children()
                .await
                .expect("directory listing")
                .is_empty(),
            "a failed CAS must not create the state-derived target or its lock"
        );
    });
}

#[test]
fn event_log_session_is_migrated_and_whole_state_history_is_replaced() {
    let adapter = adapter();
    block_on(async {
        let id = SessionId::new("event-log-shared").expect("a session id");
        let original = state(
            id.as_str(),
            200,
            &[("old one", "answer one"), ("old two", "answer two")],
        );
        let directory = adapter
            .store
            .root()
            .require_writable()
            .expect("a writable root")
            .child(&LeafName::from_static("event-log-shared"))
            .await
            .expect("a session directory");
        write_event_log_session(&directory, &original, adapter.host().entropy).await;
        let revision = adapter
            .load_encoded(&id)
            .await
            .expect("load")
            .expect("event-log session")
            .revision;

        let replacement = state(id.as_str(), 300, &[("replacement", "only answer")]);
        adapter
            .commit_encoded(&encoded(&replacement), Some(&revision))
            .await
            .expect("migrate and replace");

        let loaded = adapter
            .load_encoded(&id)
            .await
            .expect("load")
            .expect("migrated session");
        let decoded = decode_state(
            std::str::from_utf8(&loaded.value).expect("utf-8"),
            DecodeLimits::default(),
        )
        .expect("durable state");
        assert_eq!(decoded.id, id);
        assert_eq!(decoded.history.turns(), replacement.history.turns());
        assert_eq!(decoded.history.turns().len(), 1);
        let dir = adapter.store.open_session_dir(&id).await.expect("session dir");
        assert!(
            has_conversation_metadata(&PrivateStore::new(dir))
                .await
                .expect("metadata"),
            "the native resume path migrates schema-v3 before replacement"
        );
    });
}

#[test]
fn commit_target_is_the_id_encoded_in_state() {
    let adapter = adapter();
    block_on(async {
        let derived = state("state-derived-id", 200, &[]);
        adapter.commit_encoded(&encoded(&derived), None).await.expect("create");

        assert!(
            adapter
                .load_encoded(&SessionId::new("state-derived-id").expect("a session id"))
                .await
                .expect("load")
                .is_some()
        );
    });
}

/// A child is opened again right after it is made. When it was written in an
/// older format, that first open imports it, writing the import intent and the
/// staged log many times over; a child made in the current format opens as it is.
#[test]
fn new_child_opens_without_a_conversation_import() {
    let (_, home) = adapter_with_home();
    let counted = CountingPrivateDir::wrap(home);
    let opened = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sink = opened.clone();
    counted.on_open(move |path| sink.lock().unwrap().push(path.as_str().to_owned()));
    let adapter = adapter_over(counted.as_ref());
    let child = state("child-2690", 200, &[]);

    drop(block_on(adapter.start_component_child(child.clone())).unwrap());
    opened.lock().unwrap().clear();
    drop(
        block_on(adapter.store.resume_for_write(
            &child.id,
            &ResumeOptions::default(),
            &NoImageRepair,
            &adapter.wait(),
            &adapter.host(),
        ))
        .unwrap(),
    );

    let opened = opened.lock().unwrap();
    let intent_opens = opened
        .iter()
        .filter(|path| path.ends_with(crate::constants::INTENT))
        .count();
    assert!(
        intent_opens <= 1,
        "only the recovery check may look for an import intent, got {intent_opens} opens"
    );
    assert!(
        !opened.iter().any(|path| path.ends_with("events.v4.tmp")),
        "opening a new child staged an imported log"
    );
}
