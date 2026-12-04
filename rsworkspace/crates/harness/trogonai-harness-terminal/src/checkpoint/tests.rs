use super::*;

fn cursor(segment: u64, offset: u64) -> RawCursor {
    RawCursor::new(std::num::NonZeroU64::new(segment).expect("a segment past zero"), offset)
}

fn envelope(payload: &[u8], applied: RawCursor) -> CheckpointEnvelope {
    CheckpointEnvelope::new(
        NonZeroU16::new(1).expect("a revision past zero"),
        applied,
        NonZeroU32::new(payload.len() as u32).expect("a payload past zero"),
        CheckpointChecksum::of(payload),
    )
    .expect("a payload within the bound")
}

#[test]
fn a_payload_is_the_one_its_envelope_was_written_from() {
    let payload = b"screen";
    assert_eq!(envelope(payload, cursor(1, 8)).verify(payload), Ok(()));
}

#[test]
fn a_payload_of_the_wrong_length_is_refused_before_it_is_hashed() {
    assert_eq!(
        envelope(b"screen", cursor(1, 8)).verify(b"screens"),
        Err(CheckpointMismatchError::Length),
    );
}

#[test]
fn a_payload_of_the_right_length_and_the_wrong_bytes_is_refused() {
    assert_eq!(
        envelope(b"screen", cursor(1, 8)).verify(b"scream"),
        Err(CheckpointMismatchError::Checksum),
    );
}

#[test]
fn a_payload_larger_than_a_checkpoint_may_be_has_no_envelope() {
    let length = MAX_CHECKPOINT_PAYLOAD_BYTES as u32 + 1;
    assert_eq!(
        CheckpointEnvelope::new(
            NonZeroU16::new(1).expect("a revision past zero"),
            cursor(1, 0),
            NonZeroU32::new(length).expect("a payload past zero"),
            CheckpointChecksum::of(b""),
        ),
        Err(CheckpointTooLargeError { length }),
    );
}

#[test]
fn a_checkpoint_anchors_at_or_behind_where_the_output_has_reached() {
    let saved = envelope(b"screen", cursor(2, 16));
    assert!(saved.anchored_at(cursor(2, 16)));
    assert!(saved.anchored_at(cursor(2, 40)));
    assert!(!saved.anchored_at(cursor(2, 8)));
    assert!(!saved.anchored_at(cursor(3, 16)));
}
