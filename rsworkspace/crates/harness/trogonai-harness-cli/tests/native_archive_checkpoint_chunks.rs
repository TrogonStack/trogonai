//! Public native checkpoint publication journeys.
#![cfg(unix)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[expect(
    dead_code,
    reason = "The shared fixture also covers replacement sync and Drop journeys."
)]
#[path = "support/archive_replacement_boundary.rs"]
mod support;
use futures_executor::block_on;
use futures_util::task::noop_waker_ref;
use std::future::Future;
use std::num::NonZeroU64;
use std::task::Context;
use support::Fixture;
use trogonai_harness_host::{HostFailureError, LeafName, Tracer};
use trogonai_harness_session::conversation_storage::{ConversationStorageError, load_conversation_state_if_present};
use trogonai_harness_session::conversation_writer::ConversationWriterError;
use trogonai_harness_session::durable::DurableBytes;
use trogonai_harness_session::durable_state::{DurableSessionState, RecoveryCheckpoint};
use trogonai_harness_session::event_log::RecoveryCheckpointSet;
use trogonai_harness_session::loaded_writable::{LoadedWritableError, LoadedWritableSession, SessionUpdate};
use trogonai_harness_session::log::MarkerError;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};

fn pending_checkpoint(
    session: &trogonai_harness_session::loaded_writable::LoadedWritableSession,
) -> trogonai_harness_session::durable_state::RecoveryCheckpoint {
    RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(7).unwrap(),
        user: trogonai_harness_types::UserTurn::new("pending checkpoint-only request"),
        assistant_source: DurableBytes::new("partial checkpoint-only response"),
        execution: Default::default(),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::RetryingRequest,
        tool_state: RecoveryToolState::None,
        authority: TurnAuthority::new(ProviderId::Gateway, session.state().preferences.model.clone()),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::new(NonZeroUsize::new(3).unwrap()),
    }
}

fn empty_history_session(fixture: &Fixture) -> trogonai_harness_session::loaded_writable::LoadedWritableSession {
    let name = SessionId::new("archive-platform").unwrap();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let lock = block_on(fixture.store.lock(
        &LeafName::new("writer.lock").unwrap(),
        Duration::ZERO,
        &clock,
        &timer,
        &CancelToken::new(),
    ))
    .unwrap();
    let writable = WritableSessionDir::new(fixture.store.clone(), name.clone(), Some(lock));
    let initial = DurableSessionState::new(
        name,
        WorkspaceRoot::new("/workspace").unwrap(),
        UnixMillis::new(0),
        DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap()),
    );
    block_on(create_conversation_session(writable, initial, &FixedEntropy::zeroed())).unwrap()
}

fn set(session: &mut LoadedWritableSession, checkpoint: &RecoveryCheckpoint) {
    block_on(session.append_event(
        SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet {
            checkpoint: checkpoint.clone(),
        }),
        2,
        &Tracer::disabled(),
    ))
    .unwrap();
}

fn archive_bytes(fixture: &Fixture) -> Vec<u8> {
    block_on(fixture.archive().read_all(160 * 1024 * 1024)).unwrap()
}

fn values(fixture: &Fixture) -> Vec<serde_json::Value> {
    let bytes = archive_bytes(fixture);
    std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn seq(fixture: &Fixture) -> u64 {
    values(fixture).last().map_or(0, |value| value["seq"].as_u64().unwrap())
}

fn exact_state(fixture: &Fixture, expected: &DurableSessionState) {
    let reopened = fixture.reopen();
    assert_eq!(reopened.state(), &fixture.load());
    assert_eq!(reopened.state().history, expected.history);
    assert_eq!(reopened.state().recovery_checkpoint, expected.recovery_checkpoint);
    assert_eq!(reopened.state().reply_usage, expected.reply_usage);
    assert_eq!(reopened.state().permission_state, expected.permission_state);
    assert_eq!(reopened.state().component_images, expected.component_images);
    assert_eq!(reopened.state().preferences, expected.preferences);
    assert_eq!(
        (
            reopened.state().total_input_tokens,
            reopened.state().total_output_tokens
        ),
        (expected.total_input_tokens, expected.total_output_tokens)
    );
}

#[derive(Clone, Copy)]
enum Boundary {
    Success,
    SyncFault,
    Drop,
    Release,
}

fn publish(fixture: &Fixture, mut session: LoadedWritableSession, state: DurableSessionState, mode: Boundary) {
    let old = fixture.archive();
    let prior = session.state().clone();
    match mode {
        Boundary::Success => {
            block_on(session.commit_durable_state_replacement(state, 12)).unwrap();
            block_on(session.confirm_writer()).unwrap();
        }
        Boundary::SyncFault => {
            let failure = HostFailureError::Other("checkpoint chunks native directory sync injected".to_owned());
            fixture.boundary.arm(Some(failure.clone()));
            assert_eq!(
                block_on(session.commit_durable_state_replacement(state, 12)),
                Err(LoadedWritableError::Storage(ConversationStorageError::Marker(
                    MarkerError::Host(failure)
                )))
            );
            assert_eq!(fixture.boundary.observed(), (1, 1));
            fixture.boundary.heal();
            assert_eq!(session.state(), &prior);
            assert_eq!(
                block_on(session.confirm_writer()),
                Err(LoadedWritableError::Writer(
                    ConversationWriterError::SessionCommitFailed
                ))
            );
        }
        Boundary::Drop | Boundary::Release => {
            fixture.boundary.arm(None);
            let mut pending = Box::pin(session.commit_durable_state_replacement(state, 12));
            let mut cx = Context::from_waker(noop_waker_ref());
            assert!(pending.as_mut().poll(&mut cx).is_pending());
            assert_eq!(fixture.boundary.observed(), (1, 1));
            let before = large_visible(fixture.store.handle().as_ref(), &[]);
            if matches!(mode, Boundary::Drop) {
                drop(pending);
                assert_eq!(large_visible(fixture.store.handle().as_ref(), &[]), before);
                fixture.boundary.heal();
                assert_eq!(large_visible(fixture.store.handle().as_ref(), &[]), before);
                assert_eq!(session.state(), &prior);
                assert_eq!(
                    block_on(session.confirm_writer()),
                    Err(LoadedWritableError::Writer(
                        ConversationWriterError::SessionCommitFailed
                    ))
                );
                assert_eq!(large_visible(fixture.store.handle().as_ref(), &[]), before);
            } else {
                fixture.boundary.heal();
                block_on(pending).unwrap();
                block_on(session.confirm_writer()).unwrap();
            }
        }
    }
    let old_stat = block_on(old.stat()).unwrap();
    let new_stat = block_on(fixture.archive().stat()).unwrap();
    assert_ne!(old_stat.inode, 0);
    assert_eq!(old_stat.device, new_stat.device);
    assert_ne!(old_stat.inode, new_stat.inode);
    drop(session);
}

fn large_visible(
    dir: &dyn trogonai_harness_host::PrivateDirHandle,
    prefix: &[LeafName],
) -> Vec<(Vec<LeafName>, trogonai_harness_host::Stat, Vec<u8>)> {
    let mut names = block_on(dir.children()).unwrap();
    names.sort();
    let mut entries = Vec::new();
    for name in names {
        let stat = block_on(dir.stat_child(&name)).unwrap().unwrap();
        let mut path = prefix.to_vec();
        path.push(name.clone());
        match stat.kind {
            trogonai_harness_host::private_state::FileKind::File => {
                let file = block_on(dir.open_child_file(&name)).unwrap().unwrap();
                entries.push((path, stat, block_on(file.read_all(160 * 1024 * 1024)).unwrap()));
            }
            trogonai_harness_host::private_state::FileKind::Directory => {
                let child = block_on(dir.open_child_dir(&name)).unwrap().unwrap();
                entries.push((path.clone(), stat, Vec::new()));
                entries.extend(large_visible(child.as_ref(), &path));
            }
            other => panic!("unexpected native entry {other:?}"),
        }
    }
    entries
}

fn large_draft(mode: Boundary) {
    let fixture = Fixture::new();
    let mut session = fixture.seed();
    let mut checkpoint = pending_checkpoint(&session);
    checkpoint.assistant_source = DurableBytes::new(vec![b'a'; 9 * 1024 * 1024]);
    set(&mut session, &checkpoint);
    drop(session);
    let session = fixture.reopen();
    assert_eq!(
        session.state().recovery_checkpoint,
        Some(checkpoint.clone()),
        "public reopen seed control"
    );
    let expected = fixture.replacement(&session);
    assert!(expected.component_images.is_empty());
    publish(&fixture, session, expected.clone(), mode);
    exact_state(&fixture, &expected);
}
#[test]
fn nine_mib_draft_success_control() {
    large_draft(Boundary::Success);
}
#[test]
fn nine_mib_draft_sync_fault_preserves_exact_checkpoint() {
    large_draft(Boundary::SyncFault);
}
#[test]
fn nine_mib_draft_drop_preserves_exact_checkpoint() {
    large_draft(Boundary::Drop);
}
#[test]
fn nine_mib_draft_release_control() {
    large_draft(Boundary::Release);
}

fn aggregate_history(mode: Boundary) {
    let fixture = Fixture::new();
    let mut session = fixture.seed();
    let checkpoint = pending_checkpoint(&session);
    set(&mut session, &checkpoint);
    let mut expected = fixture.replacement(&session);
    for index in 0..10 {
        expected.history.push(HistoryTurn::from(AssistantHistoryTurn::new(
            trogonai_harness_types::UserTurn::new(format!("small frame {index}")),
            "h".repeat(1024 * 1024),
        )));
    }
    expected.validate().unwrap();
    publish(&fixture, session, expected.clone(), mode);
    let bytes = archive_bytes(&fixture);
    assert!(bytes.len() > 8 * 1024 * 1024);
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        assert!(line.len() <= 8 * 1024 * 1024);
    }
    exact_state(&fixture, &expected);
}
#[test]
fn aggregate_history_over_one_frame_success() {
    aggregate_history(Boundary::Success);
}
#[test]
fn aggregate_history_over_one_frame_drop() {
    aggregate_history(Boundary::Drop);
}

fn zero_history(mode: Boundary, pending: bool) {
    let fixture = Fixture::new();
    let mut session = empty_history_session(&fixture);
    if pending {
        let checkpoint = pending_checkpoint(&session);
        set(&mut session, &checkpoint);
    }
    let expected = session.state().clone();
    assert!(expected.history.is_empty());
    assert!(expected.reply_usage.is_empty());
    assert_eq!((expected.total_input_tokens, expected.total_output_tokens), (0, 0));
    publish(&fixture, session, expected.clone(), mode);
    exact_state(&fixture, &expected);
}
#[test]
fn zero_history_pending_drop() {
    zero_history(Boundary::Drop, true);
}
#[test]
fn zero_history_pending_release() {
    zero_history(Boundary::Release, true);
}
#[test]
fn zero_history_absence_success() {
    zero_history(Boundary::Success, false);
}
#[test]
fn zero_history_absence_drop() {
    zero_history(Boundary::Drop, false);
}

fn same_sequence(mode: Boundary) {
    let fixture = Fixture::new();
    let mut session = fixture.seed();
    let checkpoint = pending_checkpoint(&session);
    set(&mut session, &checkpoint);
    let first = fixture.replacement(&session);
    publish(&fixture, session, first.clone(), Boundary::Success);
    exact_state(&fixture, &first);
    let prior_seq = seq(&fixture);
    let session = fixture.reopen();
    let mut next = session.state().clone();
    next.recovery_checkpoint.as_mut().unwrap().turn_id = NonZeroU64::new(8).unwrap();
    next.recovery_checkpoint.as_mut().unwrap().assistant_source = DurableBytes::new("distinct checkpoint eight");
    next.recovery_checkpoint.as_mut().unwrap().authority.model =
        trogonai_harness_types::ModelId::new("fixture/route").unwrap();
    next.recovery_checkpoint.as_mut().unwrap().attempts =
        trogonai_harness_session::durable_state::ProviderAttempts::restored(
            std::num::NonZeroUsize::new(3).unwrap(),
            1,
            false,
        )
        .unwrap();

    publish(&fixture, session, next.clone(), mode);
    assert_eq!(
        seq(&fixture),
        prior_seq,
        "equal sequence must not identify the publication"
    );
    exact_state(&fixture, &next);
}
#[test]
fn same_sequence_changed_checkpoint_drop() {
    same_sequence(Boundary::Drop);
}
#[test]
fn same_sequence_changed_checkpoint_release() {
    same_sequence(Boundary::Release);
}

#[test]
fn explicit_clear_overrides_current_canonical_pending_without_journal_progress() {
    let fixture = Fixture::new();
    let mut session = fixture.seed();
    let checkpoint = pending_checkpoint(&session);
    set(&mut session, &checkpoint);
    let state = fixture.replacement(&session);
    publish(&fixture, session, state, Boundary::Success);
    let mut session = fixture.reopen();
    let before = archive_bytes(&fixture);
    block_on(session.append_event(SessionUpdate::RecoveryCheckpointCleared, 13, &Tracer::disabled())).unwrap();
    assert_eq!(archive_bytes(&fixture), before);
    let expected = session.state().clone();
    drop(session);
    assert!(expected.recovery_checkpoint.is_none());
    exact_state(&fixture, &expected);
}

fn put(fixture: &Fixture, name: &str, bytes: &[u8]) {
    block_on(fixture.store.replace(&LeafName::new(name).unwrap(), bytes)).unwrap();
}
fn read(fixture: &Fixture, name: &str) -> Vec<u8> {
    let file = block_on(fixture.store.handle().open_child_file(&LeafName::new(name).unwrap()))
        .unwrap()
        .unwrap();
    block_on(file.read_all(160 * 1024 * 1024)).unwrap()
}
fn load_result(fixture: &Fixture) -> Result<Option<DurableSessionState>, ConversationStorageError> {
    block_on(load_conversation_state_if_present(
        &fixture.store,
        &trogonai_harness_types::SessionId::new("archive-platform").unwrap(),
    ))
}
#[test]
fn ahead_binding_in_current_generation_still_refuses() {
    let fixture = Fixture::new();
    let mut session = fixture.seed();
    let checkpoint = pending_checkpoint(&session);
    set(&mut session, &checkpoint);
    let state = fixture.replacement(&session);
    publish(&fixture, session, state, Boundary::Success);
    let mut recovery: serde_json::Value = serde_json::from_slice(&read(&fixture, "recovery.json")).unwrap();
    recovery["conversation_seq"] = (seq(&fixture) + 1).into();
    put(&fixture, "recovery.json", &serde_json::to_vec(&recovery).unwrap());
    assert_eq!(load_result(&fixture), Err(ConversationStorageError::InvalidMetadata));
}

fn canonical_seed() -> Fixture {
    let fixture = Fixture::new();
    let mut session = fixture.seed();
    let checkpoint = pending_checkpoint(&session);
    set(&mut session, &checkpoint);
    let state = fixture.replacement(&session);
    publish(&fixture, session, state, Boundary::Success);
    fixture
}
fn write_values(fixture: &Fixture, frames: &[serde_json::Value]) {
    let mut bytes = Vec::new();
    for frame in frames {
        bytes.extend(serde_json::to_vec(frame).unwrap());
        bytes.push(b'\n');
    }
    put(fixture, "events.jsonl", &bytes);
}
#[test]
fn malformed_chunk_sets_refuse_through_public_loader_and_metadata_stays_classifiable() {
    for corruption in [
        "missing",
        "duplicate",
        "wrong_order",
        "checksum",
        "length",
        "over_cap",
        "missing_descriptor",
        "duplicate_descriptor",
        "identity",
        "torn",
    ] {
        let fixture = canonical_seed();
        let mut frames = values(&fixture);
        let chunk = frames
            .iter()
            .position(|frame| frame["canonical_checkpoint"]["kind"] == "chunk")
            .expect("new grammar required");
        let descriptor = frames
            .iter()
            .position(|frame| frame["canonical_checkpoint"]["kind"] == "descriptor")
            .unwrap();
        match corruption {
            "missing" => {
                frames.remove(chunk);
            }
            "duplicate" => {
                let copy = frames[chunk].clone();
                frames.insert(chunk, copy);
            }
            "wrong_order" => {
                frames[chunk]["canonical_checkpoint"]["index"] = 1.into();
            }
            "checksum" => {
                let byte = frames[chunk]["canonical_checkpoint"]["checksum"][0].as_u64().unwrap();
                frames[chunk]["canonical_checkpoint"]["checksum"][0] = (byte ^ 1).into();
            }
            "length" => {
                frames[chunk]["canonical_checkpoint"]["data"] = "00".into();
            }
            "over_cap" => {
                frames[chunk]["canonical_checkpoint"]["total_bytes"] = (64 * 1024 * 1024 + 1).into();
            }
            "missing_descriptor" => {
                frames.remove(descriptor);
            }
            "duplicate_descriptor" => {
                let copy = frames[descriptor].clone();
                frames.push(copy);
            }
            "identity" => {
                frames[descriptor]["canonical_checkpoint"]["instance"] = 999.into();
            }
            "torn" => {}
            _ => unreachable!(),
        }
        for (index, frame) in frames.iter_mut().enumerate() {
            frame["seq"] = (index as u64 + 1).into();
        }
        write_values(&fixture, &frames);
        if corruption == "torn" {
            let mut bytes = archive_bytes(&fixture);
            bytes.truncate(bytes.len() - 10);
            put(&fixture, "events.jsonl", &bytes);
        }
        assert!(load_result(&fixture).is_err(), "corruption {corruption}");
        assert!(
            block_on(trogonai_harness_session::conversation_storage::read_conversation_metadata(&fixture.store))
                .unwrap()
                .is_some()
        );
    }
}
#[test]
fn publication_counter_missing_stale_zero_malformed_and_overflow_refuse_before_rename() {
    for value in [None, Some("0"), Some("\"bad\"")] {
        let fixture = canonical_seed();
        let mut session = fixture.reopen();
        if let Some(value) = value {
            put(&fixture, "component-publication-instance.json", value.as_bytes());
        } else {
            block_on(
                fixture
                    .store
                    .handle()
                    .remove_child(&LeafName::new("component-publication-instance.json").unwrap()),
            )
            .unwrap();
        }
        let case = match value {
            None => "missing",
            Some("0") => "zero",
            Some("\"bad\"") => "malformed",
            Some("18446744073709551615") => "exhausted_max",
            _ => unreachable!(),
        };
        let result = load_result(&fixture);
        eprintln!(
            "ARCHIVE53_COUNTER case={case} admitted={} error={:?}",
            matches!(&result, Ok(Some(_))),
            result.as_ref().err()
        );
        assert!(
            result == Err(ConversationStorageError::InvalidMetadata),
            "ARCHIVE53_COUNTER_ADMISSION case={case}"
        );
        let before = archive_bytes(&fixture);
        let state = session.state().clone();
        assert!(block_on(session.commit_durable_state_replacement(state, 13)).is_err());
        assert_eq!(archive_bytes(&fixture), before);
    }
    let fixture = canonical_seed();
    let session = fixture.reopen();
    let expected = session.state().clone();
    put(&fixture, "component-publication-instance.json", b"18446744073709551615");
    drop(session);
    assert!(
        load_result(&fixture) == Ok(Some(expected.clone())),
        "ARCHIVE53_EXHAUSTED_COUNTER_READS_EXACT_STATE"
    );
    let mut session = fixture.reopen();
    assert!(
        session.state() == &expected,
        "ARCHIVE53_EXHAUSTED_COUNTER_WRITABLE_ADMISSION"
    );
    let before = large_visible(fixture.store.handle().as_ref(), &[]);
    assert_eq!(
        block_on(session.commit_durable_state_replacement(expected, 13)),
        Err(LoadedWritableError::Storage(ConversationStorageError::InvalidMetadata)),
        "ARCHIVE53_EXHAUSTED_COUNTER_REFUSES_RESERVATION"
    );
    assert!(
        large_visible(fixture.store.handle().as_ref(), &[]) == before,
        "ARCHIVE53_EXHAUSTED_COUNTER_ZERO_EFFECTS"
    );
    drop(session);
    let fixture = canonical_seed();
    let mut session = fixture.reopen();
    let next = session.state().clone();
    block_on(session.commit_durable_state_replacement(next, 13)).unwrap();
    drop(session);
    let mut session = fixture.reopen();
    put(&fixture, "component-publication-instance.json", b"1");
    assert_eq!(load_result(&fixture), Err(ConversationStorageError::InvalidMetadata));
    let before = archive_bytes(&fixture);
    let state = session.state().clone();
    assert!(block_on(session.commit_durable_state_replacement(state, 14)).is_err());
    assert_eq!(archive_bytes(&fixture), before);
}
#[test]
fn new_metadata_and_physical_frame_versions_are_explicit() {
    let fixture = canonical_seed();
    let metadata: serde_json::Value = serde_json::from_slice(&read(&fixture, "session.json")).unwrap();
    assert_eq!(metadata["schema_version"], 7);
    let frames = values(&fixture);
    for (index, frame) in frames.iter().enumerate() {
        assert_eq!(frame["seq"].as_u64(), Some(index as u64 + 1));
        if frame.get("canonical_checkpoint").is_some() {
            assert_eq!(frame["schema_version"], 4);
        }
    }
    assert_eq!(
        frames
            .iter()
            .filter(|frame| frame["canonical_checkpoint"]["kind"] == "descriptor")
            .count(),
        1
    );
}

use async_trait::async_trait;
use std::any::Any;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::{Mode, Opened, PrivateDirHandle, PrivateFileHandle, Stat};
use trogonai_harness_session::durable_state::DurableSessionPreferences;
use trogonai_harness_session::durable_state::RecoveryCheckpointDisposition;
use trogonai_harness_session::durable_state::{ProviderAttempts, RecoveryToolState};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::loaded_writable::create_conversation_session;
use trogonai_harness_session::log::WritableSessionDir;
use trogonai_harness_session::session_metadata::SessionMetadataError;
use trogonai_harness_session::turn_authority::TurnAuthority;
use trogonai_harness_types::{CredentialAccountId, CredentialAuthority, CredentialSource};
use trogonai_harness_types::{ModelId, SessionId, UnixMillis};
use trogonai_harness_types::{ModelRecoveryAction, ModelRecoveryCause, ProviderId};
struct RecoveryClearDir {
    inner: Arc<dyn PrivateDirHandle>,
    refusals: Arc<std::sync::atomic::AtomicU64>,
    armed: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait]
impl PrivateDirHandle for RecoveryClearDir {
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
        if to.as_str() == "recovery.json" && self.armed.load(Ordering::SeqCst) {
            self.refusals.fetch_add(1, Ordering::SeqCst);
            return Err(HostFailureError::Other(
                "recovery clear injected before rename".to_owned(),
            ));
        }
        self.inner.rename_child(from, to).await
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

fn open_store(store: trogonai_harness_host::PrivateStore) -> LoadedWritableSession {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let lock = block_on(store.lock(
        &LeafName::new("writer.lock").unwrap(),
        Duration::ZERO,
        &clock,
        &timer,
        &CancelToken::new(),
    ))
    .unwrap();
    let writable = trogonai_harness_session::log::WritableSessionDir::new(
        store,
        trogonai_harness_types::SessionId::new("archive-platform").unwrap(),
        Some(lock),
    );
    block_on(
        trogonai_harness_session::loaded_writable::open_conversation_writable_session(
            writable,
            20,
            &FixedEntropy::zeroed(),
            &Tracer::disabled(),
        ),
    )
    .unwrap()
}

#[test]
fn acknowledged_progress_expires_pending_even_when_clear_rename_fails() {
    let fixture = Fixture::new();
    let session = fixture.seed_nonempty();
    let state = fixture.nonempty_replacement(&session);
    publish(&fixture, session, state, Boundary::Drop);
    let refusals = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let store = trogonai_harness_host::PrivateStore::new(Arc::new(RecoveryClearDir {
        inner: fixture.store.handle().clone(),
        refusals: refusals.clone(),
        armed: armed.clone(),
    }));
    let mut session = open_store(store);
    assert_eq!(session.state().recovery_checkpoint.as_ref().unwrap().turn_id.get(), 8);
    let prior_checkpoint = read(&fixture, "recovery.json");
    let before_seq = seq(&fixture);
    armed.store(true, Ordering::SeqCst);
    block_on(session.append_event(support::followup(), 21, &Tracer::disabled())).unwrap();
    assert_eq!(
        refusals.load(Ordering::SeqCst),
        1,
        "must hit actual best-effort cleanup"
    );
    assert_eq!(read(&fixture, "recovery.json"), prior_checkpoint);
    assert_eq!(seq(&fixture), before_seq + 3);
    assert!(session.state().recovery_checkpoint.is_none());
    drop(session);
    armed.store(false, Ordering::SeqCst);
    let reopened = fixture.reopen();
    assert!(
        reopened.state().recovery_checkpoint.is_none(),
        "acknowledged history cannot resurrect pending work"
    );
    assert_eq!(reopened.state().history.turns().len(), 3);
    assert_eq!(
        (
            reopened.state().total_input_tokens,
            reopened.state().total_output_tokens
        ),
        (50, 12)
    );
}

#[test]
fn receipt_only_progress_expires_fallback_and_a_new_exact_checkpoint_still_wins() {
    let fixture = Fixture::new();
    let session = fixture.seed_nonempty();
    let state = fixture.nonempty_replacement(&session);
    publish(&fixture, session, state, Boundary::Drop);
    let mut session = fixture.reopen();
    let before = seq(&fixture);
    let reply = trogonai_harness_session::reply_usage::ReplyUsage {
        id: trogonai_harness_session::event_log::EventIdentifier::from_bytes([91; 16]),
        usage: trogonai_harness_types::ProviderUsage {
            input_tokens: Some(0),
            output_tokens: Some(0),
            ..Default::default()
        },
    };
    block_on(session.append_event(
        SessionUpdate::ReplyUsageRecorded(reply.clone()),
        22,
        &Tracer::disabled(),
    ))
    .unwrap();
    assert_eq!(seq(&fixture), before + 1);
    drop(session);
    let mut reopened = fixture.reopen();
    assert!(reopened.state().recovery_checkpoint.is_none());
    assert_eq!(reopened.state().reply_usage.receipts(), &[reply]);
    let checkpoint = pending_checkpoint(&reopened);
    set(&mut reopened, &checkpoint);
    drop(reopened);
    assert_eq!(fixture.reopen().state().recovery_checkpoint, Some(checkpoint));
}

#[test]
fn oversized_replacement_refuses_both_dispositions_before_rename_but_ordinary_set_retains_old() {
    for disposition in [
        RecoveryCheckpointDisposition::Continuable,
        RecoveryCheckpointDisposition::HistoryOnly,
    ] {
        let fixture = Fixture::new();
        let mut session = fixture.seed();
        let checkpoint = pending_checkpoint(&session);
        set(&mut session, &checkpoint);
        let old_archive = archive_bytes(&fixture);
        let old_recovery = read(&fixture, "recovery.json");
        let old_permission = read(&fixture, "permissions.json");
        let mut oversize = checkpoint.clone();
        oversize.disposition = disposition;
        oversize.assistant_source = DurableBytes::new(vec![b'o'; 64 * 1024 * 1024 + 1]);
        let ordinary = block_on(session.append_event(
            SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet {
                checkpoint: oversize.clone(),
            }),
            23,
            &Tracer::disabled(),
        ));
        match disposition {
            RecoveryCheckpointDisposition::Continuable => {
                ordinary.unwrap();
            }
            RecoveryCheckpointDisposition::HistoryOnly => assert_eq!(
                ordinary,
                Err(LoadedWritableError::Storage(ConversationStorageError::Metadata(
                    SessionMetadataError::TooLarge
                )))
            ),
        }
        assert_eq!(read(&fixture, "recovery.json"), old_recovery);
        let mut replacement = session.state().clone();
        replacement.recovery_checkpoint = Some(oversize);
        assert_eq!(
            block_on(session.commit_durable_state_replacement(replacement, 24)),
            Err(LoadedWritableError::Storage(ConversationStorageError::Metadata(
                SessionMetadataError::TooLarge
            )))
        );
        assert_eq!(archive_bytes(&fixture), old_archive);
        assert_eq!(read(&fixture, "recovery.json"), old_recovery);
        assert_eq!(read(&fixture, "permissions.json"), old_permission);
        assert_eq!(fixture.boundary.observed(), (0, 0));
        assert_eq!(
            block_on(session.confirm_writer()),
            Err(LoadedWritableError::Writer(
                ConversationWriterError::SessionCommitFailed
            ))
        );
        drop(session);
        assert_eq!(fixture.reopen().state().recovery_checkpoint, Some(checkpoint));
    }
}

#[test]
fn complete_group_then_torn_ordinary_append_keeps_the_validated_boundary() {
    let fixture = canonical_seed();
    let expected = fixture.load();
    let mut bytes = archive_bytes(&fixture);
    bytes.extend_from_slice(b"{\"schema_version\":2,\"seq\":");
    put(&fixture, "events.jsonl", &bytes);
    assert!(
        block_on(trogonai_harness_session::conversation_storage::read_conversation_metadata(&fixture.store))
            .unwrap()
            .is_some()
    );
    exact_state(&fixture, &expected);
}

#[test]
fn exact_encoded_budget_and_escape_heavy_drafts_preserve_the_typed_bytes() {
    let fixture = Fixture::new();
    let mut session = fixture.seed();
    let mut checkpoint = pending_checkpoint(&session);
    checkpoint.assistant_source = DurableBytes::new("\\\"\nλ".repeat(2 * 1024 * 1024));
    set(&mut session, &checkpoint);
    drop(session);
    let session = fixture.reopen();
    let expected = fixture.replacement(&session);
    publish(&fixture, session, expected.clone(), Boundary::Drop);
    exact_state(&fixture, &expected);
    let mut checkpoint = pending_checkpoint(&fixture.reopen());
    checkpoint.assistant_source = DurableBytes::new(Vec::new());
    let overhead = trogonai_harness_session::durable_state_codec::encode_recovery_checkpoint(&checkpoint)
        .unwrap()
        .len();
    checkpoint.assistant_source = DurableBytes::new(vec![b'x'; 64 * 1024 * 1024 - overhead]);
    let encoded = trogonai_harness_session::durable_state_codec::encode_recovery_checkpoint(&checkpoint).unwrap();
    assert_eq!(encoded.len(), 64 * 1024 * 1024);
    let mut session = fixture.reopen();
    set(&mut session, &checkpoint);
    let mut state = session.state().clone();
    state.recovery_checkpoint = Some(checkpoint);
    publish(&fixture, session, state.clone(), Boundary::Success);
    exact_state(&fixture, &state);
}

#[test]
fn recovered_checkpoint_bytes_still_require_the_live_credential_witness() {
    let fixture = Fixture::new();
    let mut session = fixture.seed();
    let mut checkpoint = pending_checkpoint(&session);
    let original = CredentialAccountId::parse("fixture-original-account").unwrap();
    let other = CredentialAccountId::parse("fixture-other-account").unwrap();
    let source = CredentialSource::ChatgptSubscription;
    checkpoint.authority.credential_source = Some(source);
    checkpoint.authority.credential_identity = CredentialAuthority::derive(source, Some(&original));
    checkpoint.attempts = trogonai_harness_session::durable_state::ProviderAttempts::restored(
        std::num::NonZeroUsize::new(3).unwrap(),
        1,
        false,
    )
    .unwrap();
    set(&mut session, &checkpoint);
    let state = fixture.replacement(&session);
    publish(&fixture, session, state, Boundary::Drop);
    let loaded = fixture.load();
    let checkpoint = loaded.recovery_checkpoint.unwrap();
    assert!(!trogonai_harness_agent::checkpoint::should_reject_recovery_authority(
        &checkpoint,
        Some(source),
        Some(&original)
    ));
    assert!(trogonai_harness_agent::checkpoint::should_reject_recovery_authority(
        &checkpoint,
        Some(source),
        Some(&other)
    ));
    assert!(trogonai_harness_agent::checkpoint::should_reject_recovery_authority(
        &checkpoint,
        None,
        None
    ));
}

#[test]
fn incomplete_group_is_never_writable_and_recovery_salvages_only_before_the_group() {
    let fixture = canonical_seed();
    let mut frames = values(&fixture);
    let first = frames
        .iter()
        .position(|frame| frame["canonical_checkpoint"]["kind"] == "chunk")
        .unwrap();
    let ordinary_bytes: usize = frames[..first]
        .iter()
        .map(|frame| serde_json::to_vec(frame).unwrap().len() + 1)
        .sum();
    frames.pop();
    write_values(&fixture, &frames);
    let before = archive_bytes(&fixture);
    let clock = trogonai_harness_host::memory::FixedClock::new();
    let timer = trogonai_harness_host::memory::FixedTimer::on(clock.clone());
    let lock = block_on(fixture.store.lock(
        &LeafName::new("writer.lock").unwrap(),
        std::time::Duration::ZERO,
        &clock,
        &timer,
        &trogonai_harness_host::CancelToken::new(),
    ))
    .unwrap();
    let name = trogonai_harness_types::SessionId::new("archive-platform").unwrap();
    let writable =
        trogonai_harness_session::log::WritableSessionDir::new(fixture.store.clone(), name.clone(), Some(lock));
    assert!(
        block_on(
            trogonai_harness_session::loaded_writable::open_conversation_writable_session(
                writable,
                30,
                &trogonai_harness_host::memory::FixedEntropy::zeroed(),
                &Tracer::disabled()
            )
        )
        .is_err()
    );
    assert_eq!(archive_bytes(&fixture), before);
    let boundary =
        block_on(trogonai_harness_session::conversation_recovery::find_conversation_recovery_boundary(&fixture.store))
            .unwrap();
    assert_eq!(boundary.bytes, ordinary_bytes as u64);
    assert_eq!(boundary.seq, first as u64);
    let state = block_on(
        trogonai_harness_session::conversation_storage::load_conversation_recovery_state(
            &fixture.store,
            &name,
            boundary,
        ),
    )
    .unwrap();
    assert!(state.recovery_checkpoint.is_none());
    assert_eq!(state.history.turns().len(), 1);
    assert_eq!((state.total_input_tokens, state.total_output_tokens), (31, 9));
    assert_eq!(archive_bytes(&fixture), before);
}

#[test]
fn new_record_duplicate_fields_unknown_fields_and_nested_checkpoint_duplicates_refuse() {
    let fixture = canonical_seed();
    let original = String::from_utf8(archive_bytes(&fixture)).unwrap();
    let line = original
        .lines()
        .find(|line| line.contains("canonical_checkpoint"))
        .unwrap();
    for changed in [
        line.replacen("\"schema_version\":4", "\"schema_version\":4,\"schema_version\":4", 1),
        line.replacen("{", "{\"unknown_checkpoint_field\":0,", 1),
    ] {
        assert_ne!(changed, line);
        let modified = original.replacen(line, &changed, 1);
        put(&fixture, "events.jsonl", modified.as_bytes());
        assert!(load_result(&fixture).is_err());
    }
    put(&fixture, "events.jsonl", original.as_bytes());
    let mut frames = values(&fixture);
    let chunk = frames
        .iter()
        .position(|frame| frame["canonical_checkpoint"]["kind"] == "chunk")
        .unwrap();
    let descriptor = frames
        .iter()
        .position(|frame| frame["canonical_checkpoint"]["kind"] == "descriptor")
        .unwrap();
    let bytes =
        trogonai_harness_text::base64::decode(frames[chunk]["canonical_checkpoint"]["data"].as_str().unwrap()).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let duplicated = text.replacen('{', "{\"turn_id\":7,", 1);
    let checksum = trogonai_harness_types::ContentHash::of(duplicated.as_bytes());
    frames[chunk]["canonical_checkpoint"]["data"] = trogonai_harness_text::base64::encode(duplicated.as_bytes()).into();
    for index in [chunk, descriptor] {
        frames[index]["canonical_checkpoint"]["total_bytes"] = duplicated.len().into();
        frames[index]["canonical_checkpoint"]["checksum"] = serde_json::to_value(checksum).unwrap();
    }
    write_values(&fixture, &frames);
    assert!(
        load_result(&fixture).is_err(),
        "duplicate field inside typed checkpoint must refuse before typed admission"
    );
}

#[test]
fn unused_reserved_gap_is_consumed_and_future_control_identity_refuses() {
    let fixture = canonical_seed();
    put(&fixture, "component-publication-instance.json", b"9");
    let mut session = fixture.reopen();
    let state = session.state().clone();
    block_on(session.commit_durable_state_replacement(state, 31)).unwrap();
    drop(session);
    let frames = values(&fixture);
    let descriptor = frames
        .iter()
        .find(|frame| frame["canonical_checkpoint"]["kind"] == "descriptor")
        .unwrap();
    assert_eq!(descriptor["canonical_checkpoint"]["instance"], 10);
    put(&fixture, "component-publication-instance.json", b"11");
    let mut recovery: serde_json::Value = serde_json::from_slice(&read(&fixture, "recovery.json")).unwrap();
    recovery["component_generation"] = "instance-11".into();
    put(&fixture, "recovery.json", &serde_json::to_vec(&recovery).unwrap());
    assert_eq!(
        load_result(&fixture),
        Err(ConversationStorageError::ControlRecordAheadOfLog { file: "recovery.json" })
    );
}

#[test]
fn upgraded_metadata_over_an_intact_legacy_archive_still_uses_legacy_selection() {
    let fixture = Fixture::new();
    let mut session = fixture.seed();
    let checkpoint = pending_checkpoint(&session);
    set(&mut session, &checkpoint);
    drop(session);
    let mut frames = values(&fixture);
    // Project only the original ordinary seed records, exactly the pre-extension journal grammar.
    frames.retain(|frame| frame.get("canonical_checkpoint").is_none());
    assert_eq!(frames.len(), 3);
    for (index, frame) in frames.iter_mut().enumerate() {
        frame["seq"] = (index as u64 + 1).into();
    }
    write_values(&fixture, &frames);
    let mut metadata: serde_json::Value = serde_json::from_slice(&read(&fixture, "session.json")).unwrap();
    metadata["schema_version"] = 7.into();
    metadata.as_object_mut().unwrap().remove("component_generation");
    put(&fixture, "session.json", &serde_json::to_vec(&metadata).unwrap());
    let mut recovery: serde_json::Value = serde_json::from_slice(&read(&fixture, "recovery.json")).unwrap();
    recovery["conversation_seq"] = 3.into();
    recovery.as_object_mut().unwrap().remove("component_generation");
    put(&fixture, "recovery.json", &serde_json::to_vec(&recovery).unwrap());
    let reopened = fixture.reopen();
    assert_eq!(reopened.state().recovery_checkpoint, Some(checkpoint));
    assert_eq!(reopened.state().history.turns().len(), 1);
    assert_eq!(
        (
            reopened.state().total_input_tokens,
            reopened.state().total_output_tokens
        ),
        (17, 5)
    );
}

#[path = "native_archive_checkpoint_chunks/validation_repair18_tests.rs"]
mod validation_repair18_tests;
