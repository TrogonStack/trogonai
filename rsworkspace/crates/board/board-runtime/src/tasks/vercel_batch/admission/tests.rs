use super::*;
use trogonai_proto::board::threads::v1::TaskBatchItem;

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

fn decide(
    state: &AdmissionState,
    event: AdmissionEvent,
) -> Result<Decision<RecordAttempt<'static>>, BatchAdmissionError> {
    RecordAttempt::decide(
        state,
        &RecordAttempt {
            key: "batch",
            event,
            cancellation: None,
        },
    )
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
    assert!(matches!(
        decide(&state, AdmissionEvent::Accepted(manifest.clone())),
        Err(BatchAdmissionError::InvalidPlan)
    ));
    manifest.plan_digest = Some(Sha256::digest(bytes).to_vec());
    assert!(decide(&state, AdmissionEvent::Accepted(manifest)).is_ok());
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
    assert!(matches!(
        decide(&state, AdmissionEvent::Chunk(chunk)),
        Err(BatchAdmissionError::Cancelled)
    ));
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
    assert!(matches!(
        decide(&state, AdmissionEvent::Completed(empty)),
        Err(BatchAdmissionError::Conflict)
    ));
}
