use trogon_decider::Evolve;

use super::*;
use crate::commands::domain::{
    AbandonmentCause, FetchFailureReason, FileImportId, ProviderFileRef, SlackFileRef, TenantAccount,
};
use crate::commands::tests::{
    abandoned, attempt, connection, connection_changed, failed, file_import_id, requested, requester, retried, shared,
    started, stored,
};

fn replay(events: &[v1alpha1::FileImportEvent]) -> Result<FileImportState, EvolveError> {
    events
        .iter()
        .try_fold(FileImportState::default(), |state, event| state.evolve(event))
}

#[test]
fn request_opens_the_first_attempt() {
    let state = replay(&[requested("board:thread-1", "connection-a")]).unwrap();
    assert!(state.is_requested());
    assert!(state.has_requester(&requester("board:thread-1")));
    assert!(state.has_connection(&connection("connection-a")));
    let latest = state.latest_attempt().unwrap();
    assert_eq!(latest.number, 1);
    assert!(matches!(latest.status, AttemptStatus::Unstarted));
}

#[test]
fn share_adds_a_requester() {
    let state = replay(&[requested("board:thread-1", "connection-a"), shared("board:thread-2")]).unwrap();
    assert!(state.has_requester(&requester("board:thread-2")));
}

#[test]
fn connection_change_replaces_the_connection() {
    let state = replay(&[
        requested("board:thread-1", "connection-a"),
        failed(1, FetchFailureReason::ConnectionUnavailable),
        connection_changed("board:thread-1", "connection-b"),
    ])
    .unwrap();
    assert!(state.has_connection(&connection("connection-b")));
    assert!(!state.has_connection(&connection("connection-a")));
}

#[test]
fn outcomes_close_the_attempt() {
    let stored_state = replay(&[requested("board:thread-1", "connection-a"), started(1), stored(1)]).unwrap();
    assert!(trogon_decider_testing::terminal_outcome(&stored_state).is_none());
    assert!(matches!(
        stored_state.latest_attempt().unwrap().status,
        AttemptStatus::Stored(_)
    ));

    let failed_state = replay(&[
        requested("board:thread-1", "connection-a"),
        started(1),
        failed(1, FetchFailureReason::NotFound),
    ])
    .unwrap();
    assert!(trogon_decider_testing::terminal_outcome(&failed_state).is_none());
    assert!(matches!(
        failed_state.latest_attempt().unwrap().status,
        AttemptStatus::Failed(_)
    ));
}

#[test]
fn latest_failure_for_connection_tracks_only_the_latest_attempt() {
    let failed_state = replay(&[
        requested("board:thread-1", "connection-a"),
        failed(1, FetchFailureReason::ConnectionUnavailable),
    ])
    .unwrap();
    assert!(failed_state.latest_failed_for_connection());

    let retried_state = replay(&[
        requested("board:thread-1", "connection-a"),
        failed(1, FetchFailureReason::ConnectionUnavailable),
        retried("board:thread-1", 2),
    ])
    .unwrap();
    assert!(!retried_state.latest_failed_for_connection());

    let other = replay(&[
        requested("board:thread-1", "connection-a"),
        abandoned(1, AbandonmentCause::DeliveriesExhausted, 5),
    ])
    .unwrap();
    assert!(!other.latest_failed_for_connection());
}

#[test]
fn retry_opens_the_next_attempt_and_keeps_the_earlier_one() {
    let state = replay(&[
        requested("board:thread-1", "connection-a"),
        failed(1, FetchFailureReason::ProviderUnavailable),
        retried("board:thread-1", 2),
    ])
    .unwrap();
    assert_eq!(state.latest_attempt().unwrap().number, 2);
    assert!(matches!(
        state.attempt(attempt(1)).unwrap().status,
        AttemptStatus::Failed(_)
    ));
    assert!(state.attempt(attempt(3)).is_none());
}

#[test]
fn second_request_is_refused() {
    assert_eq!(
        replay(&[
            requested("board:thread-1", "connection-a"),
            requested("board:thread-1", "connection-a")
        ])
        .err(),
        Some(EvolveError::AlreadyRequested)
    );
}

#[test]
fn event_before_the_request_is_refused() {
    assert_eq!(replay(&[started(1)]).err(), Some(EvolveError::NotRequested));
}

#[test]
fn empty_event_is_refused() {
    assert_eq!(
        replay(&[v1alpha1::FileImportEvent::default()]).err(),
        Some(EvolveError::MissingEvent)
    );
}

#[test]
fn event_for_another_import_is_refused() {
    let other = FileImportId::derive(
        &TenantAccount::new("tenant-b").unwrap(),
        &ProviderFileRef::SlackFile(SlackFileRef::new("T0001", "F0001", None).unwrap()),
    );
    let mut foreign = shared("board:thread-2");
    if let Some(FileImportEventCase::FileImportShared(event)) = &mut foreign.event {
        event.file_import_id = other.to_proto().into();
    }
    assert_eq!(
        replay(&[requested("board:thread-1", "connection-a"), foreign]).err(),
        Some(EvolveError::ForeignImport)
    );
    assert_ne!(other, file_import_id());
}

#[test]
fn duplicate_requester_is_refused() {
    assert_eq!(
        replay(&[requested("board:thread-1", "connection-a"), shared("board:thread-1")]).err(),
        Some(EvolveError::DuplicateRequester)
    );
}

#[test]
fn outcome_for_a_closed_attempt_is_refused() {
    assert_eq!(
        replay(&[
            requested("board:thread-1", "connection-a"),
            stored(1),
            failed(1, FetchFailureReason::NotFound)
        ])
        .err(),
        Some(EvolveError::AttemptNotOpen { attempt: 1 })
    );
    assert_eq!(
        replay(&[requested("board:thread-1", "connection-a"), stored(2)]).err(),
        Some(EvolveError::AttemptNotOpen { attempt: 2 })
    );
}

#[test]
fn second_start_is_refused() {
    assert_eq!(
        replay(&[requested("board:thread-1", "connection-a"), started(1), started(1)]).err(),
        Some(EvolveError::AttemptAlreadyStarted { attempt: 1 })
    );
}

#[test]
fn retry_needs_a_failed_latest_attempt() {
    assert_eq!(
        replay(&[
            requested("board:thread-1", "connection-a"),
            retried("board:thread-1", 2)
        ])
        .err(),
        Some(EvolveError::RetryWithoutFailure)
    );
    assert_eq!(
        replay(&[
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::NotFound),
            retried("board:thread-1", 3)
        ])
        .err(),
        Some(EvolveError::RetryOutOfOrder {
            attempt: 3,
            expected: 2
        })
    );
}

#[test]
fn missing_required_field_is_refused() {
    let mut broken = requested("board:thread-1", "connection-a");
    if let Some(FileImportEventCase::FileImportRequested(event)) = &mut broken.event {
        event.connection = MessageField::none();
    }
    assert_eq!(replay(&[broken]).err(), Some(EvolveError::MissingField("connection")));
}

fn snapshot(events: &[v1alpha1::FileImportEvent]) -> state::State {
    replay(events).unwrap().as_ref().clone()
}

fn invariant(snapshot: state::State) -> Result<(), StateInvariantError> {
    FileImportState::try_from(snapshot).map(|_| ())
}

#[test]
fn replayed_history_satisfies_the_invariants() {
    assert_eq!(invariant(state::State::default()), Ok(()));
    assert_eq!(
        invariant(snapshot(&[
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::NotFound),
            retried("board:thread-1", 2),
            started(2),
        ])),
        Ok(())
    );
}

#[test]
fn corrupt_snapshots_break_the_invariants() {
    let mut no_cap = snapshot(&[requested("board:thread-1", "connection-a")]);
    no_cap.max_bytes = None;
    assert_eq!(invariant(no_cap), Err(StateInvariantError::MissingMaxBytes));

    let mut no_attempts = snapshot(&[requested("board:thread-1", "connection-a")]);
    no_attempts.attempts.clear();
    assert_eq!(invariant(no_attempts), Err(StateInvariantError::NoAttempts));

    let mut reopened = snapshot(&[
        requested("board:thread-1", "connection-a"),
        failed(1, FetchFailureReason::NotFound),
        retried("board:thread-1", 2),
    ]);
    reopened.attempts[0].outcome = MessageField::none();
    assert_eq!(
        invariant(reopened),
        Err(StateInvariantError::OpenBeforeLatest { attempt: 1 })
    );

    let mut empty_outcome = snapshot(&[
        requested("board:thread-1", "connection-a"),
        failed(1, FetchFailureReason::NotFound),
    ]);
    empty_outcome.attempts[0].outcome.get_or_insert_default().kind = None;
    assert_eq!(
        invariant(empty_outcome),
        Err(StateInvariantError::EmptyOutcome { attempt: 1 })
    );

    let mut no_deadline = snapshot(&[requested("board:thread-1", "connection-a"), started(1)]);
    no_deadline.attempts[0].attempt_deadline = MessageField::none();
    assert_eq!(
        invariant(no_deadline),
        Err(StateInvariantError::StartedWithoutDeadline { attempt: 1 })
    );

    let mut no_start = snapshot(&[requested("board:thread-1", "connection-a"), started(1)]);
    no_start.attempts[0].started_at = MessageField::none();
    assert_eq!(
        invariant(no_start),
        Err(StateInvariantError::DeadlineWithoutStart { attempt: 1 })
    );
}

#[test]
fn outcome_without_a_kind_does_not_reopen_the_attempt() {
    let mut empty_outcome = snapshot(&[requested("board:thread-1", "connection-a"), started(1)]);
    empty_outcome.attempts[0].outcome.get_or_insert_default().kind = None;
    assert_eq!(
        FileImportState::try_from(empty_outcome),
        Err(StateInvariantError::EmptyOutcome { attempt: 1 })
    );
}

#[test]
fn connection_change_needs_a_connection_failure() {
    assert_eq!(
        replay(&[
            requested("board:thread-1", "connection-a"),
            connection_changed("board:thread-1", "connection-b"),
        ])
        .err(),
        Some(EvolveError::ConnectionChangeWithoutConnectionFailure)
    );
    assert_eq!(
        replay(&[
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::NotFound),
            connection_changed("board:thread-1", "connection-b"),
        ])
        .err(),
        Some(EvolveError::ConnectionChangeWithoutConnectionFailure)
    );
}

#[test]
fn connection_change_and_retry_need_a_known_requester() {
    assert_eq!(
        replay(&[
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ConnectionUnavailable),
            connection_changed("board:stranger", "connection-b"),
        ])
        .err(),
        Some(EvolveError::UnknownRequester)
    );
    assert_eq!(
        replay(&[
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::NotFound),
            retried("board:stranger", 2),
        ])
        .err(),
        Some(EvolveError::UnknownRequester)
    );
}

#[test]
fn requested_snapshots_need_requesters_provider_ref_and_connection() {
    let mut no_requesters = snapshot(&[requested("board:thread-1", "connection-a")]);
    no_requesters.requesters.clear();
    assert_eq!(invariant(no_requesters), Err(StateInvariantError::NoRequesters));

    let mut no_provider_ref = snapshot(&[requested("board:thread-1", "connection-a")]);
    no_provider_ref.provider_ref = MessageField::none();
    assert_eq!(invariant(no_provider_ref), Err(StateInvariantError::MissingProviderRef));

    let mut unreadable_provider_ref = snapshot(&[requested("board:thread-1", "connection-a")]);
    unreadable_provider_ref.provider_ref = MessageField::some(Default::default());
    assert_eq!(
        invariant(unreadable_provider_ref),
        Err(StateInvariantError::UnreadableProviderRef)
    );

    let mut no_connection = snapshot(&[requested("board:thread-1", "connection-a")]);
    no_connection.connection = MessageField::none();
    assert_eq!(invariant(no_connection), Err(StateInvariantError::MissingConnection));
}

#[test]
fn attempts_run_contiguously_from_one() {
    let mut starts_at_two = snapshot(&[requested("board:thread-1", "connection-a")]);
    starts_at_two.attempts[0].number = 2;
    assert_eq!(
        invariant(starts_at_two),
        Err(StateInvariantError::AttemptOutOfSequence {
            attempt: 2,
            expected: 1
        })
    );

    let mut gap = snapshot(&[
        requested("board:thread-1", "connection-a"),
        failed(1, FetchFailureReason::NotFound),
        retried("board:thread-1", 2),
    ]);
    gap.attempts[1].number = 3;
    assert_eq!(
        invariant(gap),
        Err(StateInvariantError::AttemptOutOfSequence {
            attempt: 3,
            expected: 2
        })
    );
}

#[test]
fn only_empty_snapshots_can_represent_unrequested_imports() {
    let mut partial = snapshot(&[requested("board:thread-1", "connection-a")]);
    partial.file_import_id = MessageField::none();
    assert_eq!(
        FileImportState::try_from(partial),
        Err(StateInvariantError::PartialImport)
    );
}

#[test]
fn a_closed_attempt_cannot_hide_a_corrupt_deadline() {
    let mut closed = snapshot(&[requested("board:thread-1", "connection-a"), started(1), stored(1)]);
    closed.attempts[0].attempt_deadline.get_or_insert_default().seconds = i64::MAX;
    assert_eq!(
        FileImportState::try_from(closed),
        Err(StateInvariantError::UnreadableDeadline { attempt: 1 })
    );
}

#[test]
fn restored_attempts_must_follow_the_same_retry_rule_as_replayed_attempts() {
    let mut import = snapshot(&[requested("board:thread-1", "connection-a"), stored(1)]);
    import.attempts.push(state::Attempt {
        number: 2,
        ..Default::default()
    });
    assert_eq!(
        FileImportState::try_from(import),
        Err(StateInvariantError::StoredBeforeLatest { attempt: 1 })
    );
}

#[test]
fn replay_rejects_an_unknown_fetch_failure_reason_at_the_event() {
    let mut failure = failed(1, FetchFailureReason::NotFound);
    if let Some(FileImportEventCase::FileFetchFailed(event)) = &mut failure.event {
        event.reason = Default::default();
    }
    assert_eq!(
        replay(&[requested("board:thread-1", "connection-a"), failure]),
        Err(EvolveError::Invariant(StateInvariantError::InvalidAttemptField {
            attempt: 1,
            field: "reason"
        }))
    );
}

#[test]
fn a_request_without_an_identity_version_is_v1_and_unknown_versions_are_refused() {
    let requested_under = |identity_version| {
        let mut event = requested("board:thread-1", "connection-a");
        let Some(FileImportEventCase::FileImportRequested(requested)) = event.event.as_mut() else {
            panic!("expected FileImportRequested");
        };
        requested.identity_version = identity_version;
        replay(&[event])
    };
    assert_eq!(
        requested_under(None).unwrap(),
        replay(&[requested("board:thread-1", "connection-a")]).unwrap()
    );
    for unknown in [
        types::FileImportIdentityVersion::FILE_IMPORT_IDENTITY_VERSION_UNSPECIFIED.into(),
        EnumValue::from(99),
    ] {
        assert_eq!(
            requested_under(Some(unknown)).err(),
            Some(EvolveError::UnknownIdentityVersion)
        );
    }
}
