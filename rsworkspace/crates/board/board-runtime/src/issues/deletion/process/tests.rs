use trogon_decider::{DecisionError, Evolve, evaluate_decision};
use trogonai_proto::issues::v1;

use super::{DeletionProcess, DeletionProcessError, DeletionStep, DeletionStepRecorded, RecordDeletionStep};

fn command(step: DeletionStep) -> RecordDeletionStep {
    RecordDeletionStep {
        stream_id: "board.issue_deleted.thr-1".into(),
        step,
        record: v1::DeletedIssue {
            id: "thr-1".into(),
            ..Default::default()
        },
    }
}

fn reached(steps: &[DeletionStep]) -> DeletionProcess {
    steps.iter().fold(DeletionProcess::default(), |state, step| {
        state
            .evolve(&DeletionStepRecorded {
                step: *step,
                record: v1::DeletedIssue::default(),
            })
            .unwrap()
    })
}

#[test]
fn steps_record_in_order_exactly_once() {
    let order = [
        DeletionStep::Started,
        DeletionStep::ThreadFenced,
        DeletionStep::ArtifactsFenced,
        DeletionStep::Completed,
    ];
    for (index, step) in order.iter().enumerate() {
        let state = reached(&order[..index]);
        assert!(evaluate_decision(state, &command(*step)).is_ok());
        let done = reached(&order[..=index]);
        assert!(matches!(
            evaluate_decision(done, &command(*step)),
            Err(DecisionError::Decide(DeletionProcessError::AlreadyRecorded))
        ));
    }
}

#[test]
fn a_step_cannot_skip_its_predecessor() {
    let state = reached(&[DeletionStep::Started]);
    assert!(matches!(
        evaluate_decision(state, &command(DeletionStep::ArtifactsFenced)),
        Err(DecisionError::Decide(DeletionProcessError::OutOfOrder(
            DeletionStep::ArtifactsFenced
        )))
    ));
}

#[test]
fn a_legacy_marker_replays_as_a_completed_process() {
    for step in [
        DeletionStep::Started,
        DeletionStep::ThreadFenced,
        DeletionStep::ArtifactsFenced,
        DeletionStep::Completed,
    ] {
        assert!(matches!(
            evaluate_decision(reached(&[DeletionStep::Completed]), &command(step)),
            Err(DecisionError::Decide(DeletionProcessError::AlreadyRecorded))
        ));
    }
}
