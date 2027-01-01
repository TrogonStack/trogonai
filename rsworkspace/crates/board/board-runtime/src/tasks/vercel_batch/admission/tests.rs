use super::*;
use trogon_decider_testing::{TestCase, terminal_reason};
use trogonai_board_threads_proto::threads::v1::TaskBatchItem;

fn attempt(id: &str) -> TaskBatchReservationAttempt {
    TaskBatchReservationAttempt {
        attempt_id: id.into(),
        manifest: TaskBatchManifest {
            thread_ids: vec!["thread".into()],
            reservation_attempt_id: Some(id.into()),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
}

fn record(event: AdmissionEvent) -> RecordAttempt<'static> {
    RecordAttempt {
        key: "batch",
        event,
        cancellation: None,
    }
}

#[test]
fn batch_plan_acceptance_refuses_a_digest_mismatch() {
    let attempt = attempt("one");
    let mut manifest = (*attempt.manifest).clone();
    let bytes = BatchItemPlan {
        items: vec![TaskBatchItem {
            thread_id: "thread".into(),
            ..Default::default()
        }],
    }
    .encode_to_vec();
    let state = AdmissionState::default()
        .evolve(&AdmissionEvent::Started(attempt))
        .unwrap()
        .evolve(&AdmissionEvent::Chunk(BatchItemPlanChunkRecorded {
            attempt_id: "one".into(),
            index: 0,
            plan_fragment: bytes.clone(),
        }))
        .unwrap();
    manifest.chunk_count = Some(1);
    manifest.plan_digest = Some(vec![0; 32]);
    TestCase::new()
        .given_state(state.clone())
        .when(record(AdmissionEvent::Accepted(manifest.clone())))
        .then_error(BatchAdmissionError::InvalidPlan);
    manifest.plan_digest = Some(Sha256::digest(bytes).to_vec());
    TestCase::new()
        .given_state(state)
        .when(record(AdmissionEvent::Accepted(manifest.clone())))
        .then([AdmissionEvent::Accepted(manifest)]);
}

#[test]
fn cancelled_batch_plan_chunks_do_not_count_toward_a_new_attempt() {
    let first = attempt("one");
    let second = attempt("two");
    let chunk = BatchItemPlanChunkRecorded {
        attempt_id: "one".into(),
        index: 0,
        plan_fragment: vec![1],
    };
    let state = AdmissionState::default()
        .evolve(&AdmissionEvent::Started(first.clone()))
        .unwrap()
        .evolve(&AdmissionEvent::Chunk(chunk.clone()))
        .unwrap()
        .evolve(&AdmissionEvent::Cancelled(first))
        .unwrap()
        .evolve(&AdmissionEvent::Started(second))
        .unwrap();
    assert!(state.chunks.is_empty());
    TestCase::new()
        .given_state(state)
        .when(record(AdmissionEvent::Chunk(chunk)))
        .then_error(BatchAdmissionError::Cancelled);
}

#[test]
fn a_completed_batch_returns_its_winning_manifest() {
    let manifest = (*attempt("one").manifest).clone();
    let state = AdmissionState::default()
        .evolve(&AdmissionEvent::Completed(manifest.clone()))
        .unwrap();
    let command = record(AdmissionEvent::Started(attempt("two")));
    let Err(DecisionError::Terminal {
        state,
        reason: TaskBatchAdmissionTerminalReason::Completed,
    }) = trogon_decider_testing::evaluate_decision(state, &command)
    else {
        panic!("expected the completed batch");
    };
    assert_eq!(state.accepted(), Some(&manifest));
}

#[test]
fn completed_manifest_cannot_omit_an_accepted_item_to_skip_readiness() {
    let attempt = attempt("one");
    let mut manifest = (*attempt.manifest).clone();
    let empty = manifest.clone();
    manifest.items.push(TaskBatchItem {
        thread_id: "thread".into(),
        ..Default::default()
    });
    let state = AdmissionState::default()
        .evolve(&AdmissionEvent::Started(attempt))
        .unwrap()
        .evolve(&AdmissionEvent::Accepted(manifest))
        .unwrap();
    assert_eq!(terminal_reason(&state), None);
    TestCase::new()
        .given_state(state)
        .when(record(AdmissionEvent::Completed(empty)))
        .then_error(BatchAdmissionError::Conflict);
}

#[test]
fn batch_start_without_a_plan_digest_is_refused() {
    let mut started = attempt("one");
    TestCase::new()
        .given_state(AdmissionState::default())
        .when(record(AdmissionEvent::Started(started.clone())))
        .then_error(BatchAdmissionError::InvalidPlan);
    if let Some(manifest) = started.manifest.as_option_mut() {
        manifest.plan_digest = Some(vec![0; 32]);
    }
    TestCase::new()
        .given_state(AdmissionState::default())
        .when(record(AdmissionEvent::Started(started.clone())))
        .then([AdmissionEvent::Started(started)]);
}
