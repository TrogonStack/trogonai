use super::*;

fn at(millis: i64) -> UnixMillis {
    UnixMillis::new(millis)
}

#[test]
fn compaction_activity_is_bounded_and_rejects_stale_updates_and_dismissals() {
    assert!(size_of::<State>() <= 128);
    let mut state = State::default();
    let manual = state.begin(Origin::Manual, None, at(10));
    state.queued(manual, 7, at(20));
    state.running(manual, Stage::Summary);
    state.settle(
        manual,
        Feedback {
            outcome: Outcome::Succeeded,
            publication: Publication::Committed,
            ..Feedback::default()
        },
        at(30),
    );
    let settled = state.snapshot.clone();
    state.settle(
        manual,
        failure(CompactionError::Cancelled, Stage::Summary, true),
        at(40),
    );
    assert_eq!(settled, state.snapshot);
    let auto = state.begin(Origin::Automatic, Some(7), at(50));
    let overflow = state.begin(Origin::ProviderOverflow, Some(7), at(60));
    assert_ne!(manual, auto);
    assert_ne!(auto, overflow);
    assert!(state.snapshot.revision > settled.revision);
    state.settle(
        auto,
        failure(CompactionError::InvalidCompactionHandoff, Stage::Validation, false),
        at(70),
    );
    assert!(!state.dismiss(manual, settled.revision));
    assert_eq!(state.snapshot.operation.as_ref().map(|op| op.id), Some(overflow));
    state.stopping(overflow);
    state.running(overflow, Stage::Publication);
    assert!(matches!(
        state.snapshot.operation.as_ref().unwrap().phase,
        Phase::Stopping(_)
    ));
    state.settle(
        overflow,
        Feedback {
            outcome: Outcome::Succeeded,
            publication: Publication::Committed,
            ..Feedback::default()
        },
        at(80),
    );
    assert!(!state.snapshot.operation.as_ref().unwrap().visible(at(80)));
}

#[test]
fn compaction_activity_transient_expiry_and_persistent_feedback_are_identity_scoped() {
    let mut state = State::default();
    for outcome in [Outcome::NoOp, Outcome::Busy] {
        let id = state.begin(Origin::Manual, None, at(0));
        state.settle(
            id,
            Feedback {
                outcome,
                ..Feedback::default()
            },
            at(100),
        );
        let revision = state.snapshot.revision;
        assert!(state.snapshot.operation.as_ref().unwrap().visible(at(1_599)));
        assert!(!state.expire(id, revision, at(1_599)));
        assert!(state.expire(id, revision, at(1_600)));
        assert!(!state.snapshot.operation.as_ref().unwrap().visible(at(1_600)));
    }
    for outcome in [Outcome::Failed, Outcome::Cancelled] {
        let id = state.begin(Origin::Manual, None, at(0));
        state.settle(
            id,
            Feedback {
                outcome,
                ..Feedback::default()
            },
            at(1),
        );
        assert!(state.snapshot.operation.as_ref().unwrap().visible(at(1_000_000)));
        assert!(!state.expire(id, state.snapshot.revision, at(1_000_000)));
        assert!(state.dismiss(id, state.snapshot.revision));
    }
}

#[test]
fn compaction_activity_failure_retains_error_and_publication_provenance() {
    let uncertain = failure(CompactionError::SessionPersistenceUncertain, Stage::Publication, true);
    assert_eq!(uncertain.outcome, Outcome::Failed);
    assert_eq!(uncertain.publication, Publication::Uncertain);
    assert_eq!(uncertain.err, Some(CompactionError::SessionPersistenceUncertain));
    assert_eq!(
        failure(CompactionError::Cancelled, Stage::Summary, false).outcome,
        Outcome::Cancelled
    );
    assert_eq!(
        failure(CompactionError::Aborted, Stage::Publication, true).outcome,
        Outcome::Cancelled
    );
    assert_eq!(
        failure(CompactionError::Aborted, Stage::Publication, false).outcome,
        Outcome::Failed
    );
    assert_eq!(
        failure(CompactionError::ConnectionTimedOut, Stage::Summary, true).outcome,
        Outcome::Failed
    );
}
