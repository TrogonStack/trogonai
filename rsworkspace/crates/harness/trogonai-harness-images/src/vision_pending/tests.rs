use super::*;

#[test]
fn the_native_route_has_nothing_pending() {
    let transition =
        transition_pending_images(VisionRoute::NativeImages, &[1, 2], &VisionAttempt::Start).expect("valid ids");
    assert_eq!(transition.pending_ids, vec![1, 2]);
    assert_eq!(transition.gate, VisionGate::Unrestricted);
    assert_eq!(transition.disposition, PendingTransitionDisposition::NotApplicable);
}

#[test]
fn a_rejected_attempt_leaves_the_set_alone_and_the_gate_shut() {
    for (attempt, expected) in [
        (
            VisionAttempt::Malformed,
            PendingTransitionDisposition::RejectedMalformed,
        ),
        (
            VisionAttempt::Unauthorized,
            PendingTransitionDisposition::RejectedUnauthorized,
        ),
        (VisionAttempt::Cancelled, PendingTransitionDisposition::Cancelled),
        (VisionAttempt::Start, PendingTransitionDisposition::Unchanged),
    ] {
        let transition = transition_pending_images(VisionRoute::TextOnly, &[4, 7], &attempt).expect("valid ids");
        assert_eq!(transition.pending_ids, vec![4, 7]);
        assert_eq!(transition.gate, VisionGate::VisionRequired);
        assert_eq!(transition.disposition, expected);
    }
}

#[test]
fn an_empty_pending_set_opens_the_gate() {
    let transition =
        transition_pending_images(VisionRoute::TextOnly, &[], &VisionAttempt::Malformed).expect("valid ids");
    assert!(transition.pending_ids.is_empty());
    assert_eq!(transition.gate, VisionGate::Unrestricted);
}

#[test]
fn settling_removes_only_what_was_looked_at() {
    let transition = transition_pending_images(VisionRoute::TextOnly, &[1, 2, 3], &VisionAttempt::Valid(vec![2]))
        .expect("valid ids");
    assert_eq!(transition.pending_ids, vec![1, 3]);
    assert_eq!(transition.gate, VisionGate::VisionRequired);
    assert_eq!(transition.disposition, PendingTransitionDisposition::Settled);
}

#[test]
fn settling_everything_opens_the_gate() {
    let transition = transition_pending_images(VisionRoute::TextOnly, &[1, 2], &VisionAttempt::Valid(vec![2, 1, 9]))
        .expect("valid ids");
    assert!(transition.pending_ids.is_empty());
    assert_eq!(transition.gate, VisionGate::Unrestricted);
    assert_eq!(transition.disposition, PendingTransitionDisposition::Settled);
}

#[test]
fn a_malformed_id_set_is_refused_on_either_side() {
    assert_eq!(
        transition_pending_images(VisionRoute::TextOnly, &[0], &VisionAttempt::Start),
        Err(ImageIdError::Invalid)
    );
    assert_eq!(
        transition_pending_images(VisionRoute::TextOnly, &[1], &VisionAttempt::Valid(vec![1, 1])),
        Err(ImageIdError::Duplicate)
    );
    assert_eq!(
        transition_pending_images(VisionRoute::TextOnly, &[1], &VisionAttempt::Valid(vec![])),
        Err(ImageIdError::Empty)
    );
}

#[test]
fn batches_are_capped_and_cover_everything() {
    let ids: Vec<usize> = (1..=19).collect();
    let batches: Vec<&[usize]> = VisionBatchIterator::new(&ids).collect();
    assert_eq!(batches.len(), 3);
    assert_eq!(batches[0].len(), MAX_PROVIDER_IMAGES_PER_BATCH);
    assert_eq!(batches[1].len(), MAX_PROVIDER_IMAGES_PER_BATCH);
    assert_eq!(batches[2].len(), 19 - 2 * MAX_PROVIDER_IMAGES_PER_BATCH);
    assert_eq!(batches.concat(), ids, "every id appears once, in order");

    assert_eq!(VisionBatchIterator::new(&[]).count(), 0);
}
