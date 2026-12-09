//! Retained writers after an archive rename on native storage.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

#[path = "support/archive_replacement_boundary.rs"]
mod support;

use futures_executor::block_on;
use std::num::{NonZeroU64, NonZeroUsize};
use support::Fixture;
use trogonai_harness_host::HostFailureError;
use trogonai_harness_host::Tracer;
use trogonai_harness_session::conversation_storage::ConversationStorageError;
use trogonai_harness_session::durable::DurableBytes;
use trogonai_harness_session::durable_state::{
    ProviderAttempts, RecoveryCheckpoint, RecoveryCheckpointDisposition, RecoveryToolState,
};
use trogonai_harness_session::event_log::RecoveryCheckpointSet;
use trogonai_harness_session::loaded_writable::LoadedWritableError;
use trogonai_harness_session::loaded_writable::SessionUpdate;
use trogonai_harness_session::log::MarkerError;
use trogonai_harness_session::turn_authority::TurnAuthority;
use trogonai_harness_types::{ModelRecoveryAction, ModelRecoveryCause, ProviderId};

#[test]
fn native_archive_sync_failure_preserves_primary_error_and_refuses_or_replays_followup() {
    let fixture = Fixture::new();
    let mut session = fixture.seed();
    let old = fixture.archive();
    let replacement = fixture.replacement(&session);
    let failure = HostFailureError::Other("archive directory sync injected".to_owned());
    fixture.boundary.arm(Some(failure.clone()));
    assert_eq!(
        block_on(session.commit_durable_state_replacement(replacement, 12)),
        Err(LoadedWritableError::Storage(ConversationStorageError::Marker(
            MarkerError::Host(failure)
        ))),
    );
    assert_eq!(fixture.boundary.observed(), (1, 1));
    fixture.assert_published(old.as_ref());
    fixture.boundary.heal();
    fixture.finish(session, None);
}

#[test]
fn native_archive_success_keeps_the_new_writer_usable() {
    let fixture = Fixture::new();
    let mut session = fixture.seed();
    let old = fixture.archive();
    let replacement = fixture.replacement(&session);
    block_on(session.commit_durable_state_replacement(replacement, 12)).unwrap();
    assert_eq!(fixture.boundary.observed(), (0, 0));
    fixture.assert_published(old.as_ref());
    fixture.boundary.heal();
    block_on(session.confirm_writer()).unwrap();
    fixture.finish(session, Some(true));
}

#[test]
fn nonempty_native_sync_failure_preserves_error_images_checkpoint_and_followup() {
    let fixture = Fixture::new();
    let mut session = fixture.seed_nonempty();
    let old = fixture.archive();
    let replacement = fixture.nonempty_replacement(&session);
    let failure = HostFailureError::Other("archive directory sync injected".to_owned());
    fixture.boundary.arm(Some(failure.clone()));
    assert_eq!(
        block_on(session.commit_durable_state_replacement(replacement, 12)),
        Err(LoadedWritableError::Storage(ConversationStorageError::Marker(
            MarkerError::Host(failure)
        )))
    );
    assert_eq!(fixture.boundary.observed(), (1, 1));
    fixture.assert_nonempty_published(old.as_ref(), false);
    fixture.boundary.heal();
    fixture.finish_nonempty(session, None);
}

#[test]
fn nonempty_native_success_rebinds_checkpoint_and_keeps_images_and_writer() {
    let fixture = Fixture::new();
    let mut session = fixture.seed_nonempty();
    let old = fixture.archive();
    let replacement = fixture.nonempty_replacement(&session);
    block_on(session.commit_durable_state_replacement(replacement, 12)).unwrap();
    assert_eq!(fixture.boundary.observed(), (0, 0));
    fixture.assert_nonempty_published(old.as_ref(), true);
    block_on(session.confirm_writer()).unwrap();
    fixture.finish_nonempty(session, Some(true));
}

fn native_checkpoint_only_replacement(fail_sync: bool) {
    let fixture = Fixture::new();
    let mut session = fixture.seed();
    let checkpoint = RecoveryCheckpoint {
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
    };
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
    assert_eq!(session.state().history.turns(), fixture.load().history.turns());
    assert!(session.state().component_images.is_empty());
    let expected = fixture.checkpoint_position(false, false, &checkpoint);
    fixture.assert_commit_position(&session, expected);
    let old = fixture.archive();
    let replacement = fixture.replacement(&session);
    if fail_sync {
        let failure = HostFailureError::Other("checkpoint-only archive directory sync injected".to_owned());
        fixture.boundary.arm(Some(failure.clone()));
        assert_eq!(
            block_on(session.commit_durable_state_replacement(replacement, 12)),
            Err(LoadedWritableError::Storage(ConversationStorageError::Marker(
                MarkerError::Host(failure)
            )))
        );
        assert_eq!(fixture.boundary.observed(), (1, 1));
    } else {
        block_on(session.commit_durable_state_replacement(replacement, 12)).unwrap();
        assert_eq!(fixture.boundary.observed(), (0, 0));
    }
    fixture.assert_published(old.as_ref());
    fixture.boundary.heal();
    drop(session);
    let reopened = fixture.reopen();
    let expected = fixture.checkpoint_position(false, true, &checkpoint);
    fixture.assert_commit_position(&reopened, expected);
    assert_eq!(
        reopened.state().recovery_checkpoint,
        Some(checkpoint),
        "a totals-only replacement must preserve the pending request through public reopen"
    );
    assert_eq!(
        (
            reopened.state().total_input_tokens,
            reopened.state().total_output_tokens
        ),
        (31, 9)
    );
    assert!(reopened.state().component_images.is_empty());
    assert_eq!(reopened.state(), &fixture.load());
}

#[test]
fn checkpoint_only_native_success_rebinds_the_pending_request() {
    native_checkpoint_only_replacement(false);
}

#[test]
fn checkpoint_only_native_sync_failure_preserves_the_pending_request() {
    native_checkpoint_only_replacement(true);
}
