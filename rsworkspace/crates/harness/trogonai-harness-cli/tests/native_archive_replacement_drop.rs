//! Cancellation of a polled replacement at the public directory-sync boundary.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

#[path = "support/archive_replacement_boundary.rs"]
mod support;

use futures_executor::block_on;
use futures_util::task::noop_waker_ref;
use std::future::Future;
use std::num::{NonZeroU64, NonZeroUsize};
use std::task::Context;
use std::time::Duration;
use support::Fixture;
use trogonai_harness_host::Tracer;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::{CancelToken, LeafName};
use trogonai_harness_session::conversation_storage::read_conversation_metadata;
use trogonai_harness_session::conversation_writer::ConversationWriterError;
use trogonai_harness_session::discovery::classify_conversation_candidate;
use trogonai_harness_session::durable::DurableBytes;
use trogonai_harness_session::durable_state::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::durable_state::{
    ProviderAttempts, RecoveryCheckpoint, RecoveryCheckpointDisposition, RecoveryToolState,
};
use trogonai_harness_session::event_log::RecoveryCheckpointSet;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::loaded_writable::create_conversation_session;
use trogonai_harness_session::loaded_writable::{LoadedWritableError, SessionUpdate};
use trogonai_harness_session::log::WritableSessionDir;
use trogonai_harness_session::turn_authority::TurnAuthority;
use trogonai_harness_types::{ModelId, SessionId, UnixMillis};
use trogonai_harness_types::{ModelRecoveryAction, ModelRecoveryCause, ProviderId};

#[test]
fn dropping_native_replacement_after_rename_fences_the_retained_session_until_reopen() {
    let fixture = Fixture::new();
    let mut session = fixture.seed();
    let old = fixture.archive();
    let replacement = fixture.replacement(&session);
    fixture.boundary.arm(None);
    let mut pending = Box::pin(session.commit_durable_state_replacement(replacement, 12));
    let mut context = Context::from_waker(noop_waker_ref());
    assert!(pending.as_mut().poll(&mut context).is_pending());
    assert_eq!(fixture.boundary.observed(), (1, 1));
    fixture.assert_published(old.as_ref());
    let before_drop = fixture.visible();
    drop(pending);
    assert_eq!(fixture.visible(), before_drop);
    fixture.boundary.heal();
    assert_eq!(fixture.boundary.observed(), (1, 1));
    fixture.finish(session, Some(false));
}

#[test]
fn releasing_the_native_boundary_completes_replacement_and_keeps_the_writer_usable() {
    let fixture = Fixture::new();
    let mut session = fixture.seed();
    let old = fixture.archive();
    let replacement = fixture.replacement(&session);
    fixture.boundary.arm(None);
    let mut pending = Box::pin(session.commit_durable_state_replacement(replacement, 12));
    let mut context = Context::from_waker(noop_waker_ref());
    assert!(pending.as_mut().poll(&mut context).is_pending());
    assert_eq!(fixture.boundary.observed(), (1, 1));
    fixture.assert_published(old.as_ref());
    fixture.boundary.heal();
    block_on(pending).unwrap();
    block_on(session.confirm_writer()).unwrap();
    fixture.finish(session, Some(true));
}

#[test]
fn dropping_nonempty_native_replacement_preserves_images_checkpoint_and_refuses_followup() {
    let fixture = Fixture::new();
    let mut session = fixture.seed_nonempty();
    let old = fixture.archive();
    let replacement = fixture.nonempty_replacement(&session);
    fixture.boundary.arm(None);
    let mut pending = Box::pin(session.commit_durable_state_replacement(replacement, 12));
    let mut context = Context::from_waker(noop_waker_ref());
    assert!(pending.as_mut().poll(&mut context).is_pending());
    assert_eq!(fixture.boundary.observed(), (1, 1));
    fixture.assert_nonempty_published(old.as_ref(), false);
    let before_drop = fixture.visible();
    drop(pending);
    assert_eq!(fixture.visible(), before_drop);
    fixture.boundary.heal();
    assert_eq!(fixture.boundary.observed(), (1, 1));
    fixture.finish_nonempty(session, Some(false));
}

#[test]
fn releasing_nonempty_native_replacement_rebinds_checkpoint_and_keeps_images_and_writer() {
    let fixture = Fixture::new();
    let mut session = fixture.seed_nonempty();
    let old = fixture.archive();
    let replacement = fixture.nonempty_replacement(&session);
    fixture.boundary.arm(None);
    let mut pending = Box::pin(session.commit_durable_state_replacement(replacement, 12));
    let mut context = Context::from_waker(noop_waker_ref());
    assert!(pending.as_mut().poll(&mut context).is_pending());
    assert_eq!(fixture.boundary.observed(), (1, 1));
    fixture.assert_nonempty_published(old.as_ref(), false);
    fixture.boundary.heal();
    block_on(pending).unwrap();
    fixture.assert_nonempty_published(old.as_ref(), true);
    block_on(session.confirm_writer()).unwrap();
    fixture.finish_nonempty(session, Some(true));
}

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

#[derive(Clone, Copy)]
enum CheckpointBoundary {
    Drop,
    Release,
    Success,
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

fn checkpoint_archive_seq(fixture: &Fixture) -> u64 {
    let bytes = block_on(fixture.archive().read_all(1024 * 1024)).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    text.split_inclusive('\n')
        .next_back()
        .map(|line| {
            trogonai_harness_session::conversation_event::decode_conversation_envelope(line)
                .unwrap()
                .seq
        })
        .unwrap_or(0)
}

fn native_checkpoint_only_boundary(boundary: CheckpointBoundary, empty_history: bool) {
    let fixture = Fixture::new();
    let mut session = if empty_history {
        empty_history_session(&fixture)
    } else {
        fixture.seed()
    };
    let checkpoint = pending_checkpoint(&session);
    block_on(session.append_event(
        SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet {
            checkpoint: checkpoint.clone(),
        }),
        2,
        &Tracer::disabled(),
    ))
    .unwrap();
    drop(session);
    let mut session = fixture.reopen();
    assert_eq!(session.state().recovery_checkpoint, Some(checkpoint.clone()));
    assert_eq!(session.state(), &fixture.load());
    assert!(session.state().component_images.is_empty());
    assert!(session.state().reply_usage.is_empty());
    assert_eq!(
        checkpoint_archive_seq(&fixture),
        fixture.checkpoint_position(empty_history, false, &checkpoint)
    );
    assert_eq!(session.state().history.turns().len(), usize::from(!empty_history));
    assert_eq!(
        (session.state().total_input_tokens, session.state().total_output_tokens),
        if empty_history { (0, 0) } else { (17, 5) }
    );
    let seed = session.state().clone();
    let old = fixture.archive();
    let replacement = fixture.replacement(&session);
    if matches!(boundary, CheckpointBoundary::Success) {
        block_on(session.commit_durable_state_replacement(replacement.clone(), 12)).unwrap();
        assert_eq!(fixture.boundary.observed(), (0, 0));
        block_on(session.confirm_writer()).unwrap();
    } else {
        fixture.boundary.arm(None);
        let mut pending = Box::pin(session.commit_durable_state_replacement(replacement.clone(), 12));
        let mut context = Context::from_waker(noop_waker_ref());
        assert!(pending.as_mut().poll(&mut context).is_pending());
        assert_eq!(fixture.boundary.observed(), (1, 1));
        let old_stat = block_on(old.stat()).unwrap();
        let new_stat = block_on(fixture.archive().stat()).unwrap();
        assert_ne!(old_stat.inode, 0);
        assert_eq!(old_stat.device, new_stat.device);
        assert_ne!(old_stat.inode, new_stat.inode);
        let published = fixture.load();
        assert_eq!(published.history, replacement.history);
        assert_eq!((published.total_input_tokens, published.total_output_tokens), (31, 9));
        assert!(published.reply_usage.is_empty());
        assert!(published.component_images.is_empty());
        match boundary {
            CheckpointBoundary::Drop => {
                let before_drop = fixture.visible();
                drop(pending);
                assert_eq!(fixture.visible(), before_drop);
                assert_eq!(fixture.boundary.observed(), (1, 1));
                fixture.boundary.heal();
                assert_eq!(fixture.visible(), before_drop);
                assert_eq!(fixture.boundary.observed(), (1, 1));
                assert_eq!(session.state(), &seed);
                assert_eq!(
                    block_on(session.confirm_writer()),
                    Err(LoadedWritableError::Writer(
                        ConversationWriterError::SessionCommitFailed
                    ))
                );
                assert_eq!(fixture.visible(), before_drop);
            }
            CheckpointBoundary::Release => {
                fixture.boundary.heal();
                block_on(pending).unwrap();
                assert_eq!(fixture.boundary.observed(), (1, 1));
                block_on(session.confirm_writer()).unwrap();
            }
            CheckpointBoundary::Success => unreachable!(),
        }
    }
    fixture.boundary.heal();
    drop(session);
    let reopened = fixture.reopen();
    let expected_seq = fixture.checkpoint_position(empty_history, true, &checkpoint);
    assert_eq!(checkpoint_archive_seq(&fixture), expected_seq);
    fixture.assert_commit_position(&reopened, expected_seq);
    assert_eq!(
        reopened.state().recovery_checkpoint,
        Some(checkpoint),
        "dropping or completing a totals-only replacement must preserve the exact pending request"
    );
    assert_eq!(reopened.state().history, replacement.history);
    assert_eq!(
        (
            reopened.state().total_input_tokens,
            reopened.state().total_output_tokens
        ),
        (31, 9)
    );
    assert_eq!(reopened.state().reply_usage, seed.reply_usage);
    assert_eq!(reopened.state().permission_state, seed.permission_state);
    assert_eq!(reopened.state().preferences, seed.preferences);
    assert!(reopened.state().component_images.is_empty());
    assert_eq!(reopened.state(), &fixture.load());
    if empty_history {
        let metadata = block_on(read_conversation_metadata(&fixture.store)).unwrap().unwrap();
        let candidate = block_on(classify_conversation_candidate(
            &fixture.store,
            &reopened.state().id,
            metadata.clone(),
        ))
        .unwrap();
        assert_eq!(candidate.summary.id, reopened.state().id);
        assert_eq!(candidate.summary.history_len, 0);
        assert!(!candidate.summary.has_checkpoint);
        assert_eq!(candidate.summary.created_at_ms.as_millis(), metadata.created_at_ms);
        assert_eq!(candidate.summary.updated_at_ms.as_millis(), metadata.updated_at_ms);
    }
}

#[test]
fn checkpoint_only_native_drop_preserves_the_pending_request() {
    native_checkpoint_only_boundary(CheckpointBoundary::Drop, false);
}

#[test]
fn checkpoint_only_native_release_rebinds_the_pending_request() {
    native_checkpoint_only_boundary(CheckpointBoundary::Release, false);
}

#[test]
fn empty_history_checkpoint_native_drop_preserves_the_pending_request() {
    native_checkpoint_only_boundary(CheckpointBoundary::Drop, true);
}

#[test]
fn empty_history_checkpoint_native_release_rebinds_the_pending_request() {
    native_checkpoint_only_boundary(CheckpointBoundary::Release, true);
}

#[test]
fn empty_history_checkpoint_native_success_rebinds_the_pending_request() {
    native_checkpoint_only_boundary(CheckpointBoundary::Success, true);
}
