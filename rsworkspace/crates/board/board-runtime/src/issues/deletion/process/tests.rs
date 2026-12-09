use buffa::Message as _;
use trogon_decider::{DecisionError, EventData, EventDecode, Evolve, evaluate_decision};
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

const JSON_MARKER: &[u8] =
    include_bytes!("../../../../../../platform/trogonai-proto/src/issues/codec/fixtures/issue.deleted.json");

fn decode_marker(payload: &[u8]) -> DeletionStepRecorded {
    DeletionStepRecorded::decode(EventData::new("issue.deleted", payload))
        .unwrap()
        .into_decoded()
        .unwrap()
}

fn assert_completed(marker: &DeletionStepRecorded) {
    assert_eq!(marker.step, DeletionStep::Completed);
    assert_eq!(marker.record.id, "issue-1");
    assert_eq!(marker.record.revision, 3);
    assert_eq!(marker.record.deleted_at_ms, 30);
    let state = DeletionProcess::default().evolve(marker).unwrap();
    assert!(matches!(
        evaluate_decision(state, &command(DeletionStep::Started)),
        Err(DecisionError::Decide(DeletionProcessError::AlreadyRecorded))
    ));
}

#[test]
fn a_json_marker_written_before_the_protobuf_migration_decodes_as_completed() {
    assert_completed(&decode_marker(JSON_MARKER));
}

#[test]
fn a_protobuf_marker_written_before_the_process_manager_decodes_as_completed() {
    let record = trogonai_proto::issues::decode_legacy_tombstone(JSON_MARKER).unwrap();
    assert_completed(&decode_marker(&record.encode_to_vec()));
}
