use buffa::Message as _;
use trogon_decider::{DecisionError, EventData, EventDecode, Evolve};
use trogon_decider_testing::{evaluate_decision, terminal_reason};
use trogonai_board_issues_proto::v1;

use super::{
    DeletionProcess, DeletionProcessError, DeletionStep, DeletionStepRecorded, IssueDeletionTerminalReason,
    RecordDeletionStep,
};

fn command(step: DeletionStep) -> RecordDeletionStep {
    RecordDeletionStep {
        stream_id: "board.issue_deleted.iss_1".into(),
        step,
        record: v1::DeletedIssue {
            id: "iss_1".into(),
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
        assert_eq!(terminal_reason(&state), None);
        assert!(evaluate_decision(state, &command(*step)).is_ok());
        if *step == DeletionStep::Completed {
            continue;
        }
        let done = reached(&order[..=index]);
        assert!(matches!(
            evaluate_decision(done, &command(*step)),
            Err(DecisionError::Rejected(DeletionProcessError::AlreadyRecorded))
        ));
    }
}

#[test]
fn a_step_cannot_skip_its_predecessor() {
    let state = reached(&[DeletionStep::Started]);
    assert!(matches!(
        evaluate_decision(state, &command(DeletionStep::ArtifactsFenced)),
        Err(DecisionError::Rejected(DeletionProcessError::OutOfOrder(
            DeletionStep::ArtifactsFenced
        )))
    ));
}

#[test]
fn a_completed_process_rejects_every_step() {
    for step in [
        DeletionStep::Started,
        DeletionStep::ThreadFenced,
        DeletionStep::ArtifactsFenced,
        DeletionStep::Completed,
    ] {
        assert!(matches!(
            evaluate_decision(reached(&[DeletionStep::Completed]), &command(step)),
            Err(DecisionError::Terminal {
                reason: IssueDeletionTerminalReason::Completed,
                ..
            })
        ));
    }
}

fn decode_marker(payload: &[u8]) -> DeletionStepRecorded {
    DeletionStepRecorded::decode(EventData::new("issue.deleted", payload))
        .unwrap()
        .unwrap()
}

#[test]
fn a_completed_marker_decodes_as_a_completed_process() {
    let record = v1::DeletedIssue {
        id: "issue-1".into(),
        revision: 3,
        deleted_at_ms: 30,
        ..Default::default()
    };
    let marker = decode_marker(&record.encode_to_vec());
    assert_eq!(marker.step, DeletionStep::Completed);
    assert_eq!(marker.record, record);
    let state = DeletionProcess::default().evolve(&marker).unwrap();
    assert_eq!(terminal_reason(&state), Some(IssueDeletionTerminalReason::Completed));
    assert!(matches!(
        evaluate_decision(state, &command(DeletionStep::Started)),
        Err(DecisionError::Terminal {
            reason: IssueDeletionTerminalReason::Completed,
            ..
        })
    ));
}
