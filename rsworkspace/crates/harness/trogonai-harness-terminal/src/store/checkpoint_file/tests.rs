use super::*;

fn envelope(applied_cursor: RawCursor, payload: &[u8]) -> CheckpointEnvelope {
    CheckpointEnvelope::new(
        NonZeroU16::new(3).expect("nonzero"),
        applied_cursor,
        NonZeroU32::new(payload.len() as u32).expect("nonzero"),
        CheckpointChecksum::of(payload),
    )
    .expect("well-formed envelope")
}

fn cursor(segment: u64, offset: u64) -> RawCursor {
    RawCursor::new(NonZeroU64::new(segment).expect("nonzero"), offset)
}

#[test]
fn a_checkpoint_file_keeps_its_pinned_envelope_bytes() {
    let wire = [
        84, 71, 67, 80, 1, 0, 3, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 45, 113, 22, 66, 183,
        38, 176, 68, 1, 98, 124, 169, 251, 172, 50, 245, 200, 83, 15, 177, 144, 60, 196, 219, 2, 37, 135, 23, 146, 26,
        72, 129, 120,
    ];
    let checkpoint = decode_checkpoint(&wire).expect("a pinned checkpoint file");
    assert_eq!(checkpoint.payload, b"x");
    assert_eq!(checkpoint.envelope, envelope(cursor(1, 0), b"x"));
    assert_eq!(
        encode_checkpoint(&checkpoint.envelope, &checkpoint.payload).unwrap(),
        wire
    );
}

#[test]
fn an_encoded_checkpoint_decodes_back_to_the_same_envelope_and_payload() {
    let payload = b"a saved screen".to_vec();
    let envelope = envelope(cursor(1, 100), &payload);
    let bytes = encode_checkpoint(&envelope, &payload).expect("payload matches envelope");
    let checkpoint = decode_checkpoint(&bytes).expect("well-formed checkpoint");
    assert_eq!(envelope, checkpoint.envelope);
    assert_eq!(payload, checkpoint.payload);
}

#[test]
fn a_single_byte_payload_round_trips() {
    let payload = b"x".to_vec();
    let envelope = envelope(cursor(1, 0), &payload);
    let bytes = encode_checkpoint(&envelope, &payload).expect("payload matches envelope");
    let checkpoint = decode_checkpoint(&bytes).expect("well-formed checkpoint");
    assert_eq!(payload, checkpoint.payload);
}

#[test]
fn encoding_a_mismatched_payload_is_refused() {
    let payload = b"a saved screen".to_vec();
    let envelope = envelope(cursor(1, 100), &payload);
    assert_eq!(
        Err(CheckpointMismatchError::Length),
        encode_checkpoint(&envelope, b"shorter")
    );
}

#[test]
fn bytes_too_short_for_a_header_are_invalid() {
    assert_eq!(Err(DecodeCheckpointError::Invalid), decode_checkpoint(&[0; 10]));
}

#[test]
fn bytes_with_the_wrong_magic_are_invalid() {
    let payload = b"payload".to_vec();
    let envelope = envelope(cursor(1, 5), &payload);
    let mut bytes = encode_checkpoint(&envelope, &payload).expect("well-formed");
    bytes[0] = b'X';
    assert_eq!(Err(DecodeCheckpointError::Invalid), decode_checkpoint(&bytes));
}

#[test]
fn bytes_with_an_unsupported_schema_version_are_rejected_by_name() {
    let payload = b"payload".to_vec();
    let envelope = envelope(cursor(1, 5), &payload);
    let mut bytes = encode_checkpoint(&envelope, &payload).expect("well-formed");
    bytes[4..6].copy_from_slice(&99u16.to_le_bytes());
    assert_eq!(
        Err(DecodeCheckpointError::UnsupportedSchema { found: 99 }),
        decode_checkpoint(&bytes)
    );
}

#[test]
fn a_header_claiming_an_oversized_payload_is_too_large_even_if_the_bytes_disagree() {
    let payload = b"payload".to_vec();
    let envelope = envelope(cursor(1, 5), &payload);
    let mut bytes = encode_checkpoint(&envelope, &payload).expect("well-formed");
    let oversized = (MAX_CHECKPOINT_PAYLOAD_BYTES as u32) + 1;
    bytes[24..28].copy_from_slice(&oversized.to_le_bytes());
    assert!(matches!(
        decode_checkpoint(&bytes),
        Err(DecodeCheckpointError::TooLarge(_))
    ));
}

#[test]
fn a_length_disagreeing_with_the_header_is_invalid() {
    let payload = b"payload".to_vec();
    let envelope = envelope(cursor(1, 5), &payload);
    let mut bytes = encode_checkpoint(&envelope, &payload).expect("well-formed");
    bytes.push(0);
    assert_eq!(Err(DecodeCheckpointError::Invalid), decode_checkpoint(&bytes));
}

#[test]
fn a_zero_segment_cursor_is_invalid() {
    let payload = b"payload".to_vec();
    let envelope = envelope(cursor(1, 5), &payload);
    let mut bytes = encode_checkpoint(&envelope, &payload).expect("well-formed");
    bytes[8..16].copy_from_slice(&0u64.to_le_bytes());
    assert_eq!(Err(DecodeCheckpointError::Invalid), decode_checkpoint(&bytes));
}

#[test]
fn a_zero_engine_schema_revision_is_invalid() {
    let payload = b"payload".to_vec();
    let envelope = envelope(cursor(1, 5), &payload);
    let mut bytes = encode_checkpoint(&envelope, &payload).expect("well-formed");
    bytes[6..8].copy_from_slice(&0u16.to_le_bytes());
    assert_eq!(Err(DecodeCheckpointError::Invalid), decode_checkpoint(&bytes));
}

#[test]
fn a_corrupted_payload_fails_the_checksum() {
    let payload = b"payload".to_vec();
    let envelope = envelope(cursor(1, 5), &payload);
    let mut bytes = encode_checkpoint(&envelope, &payload).expect("well-formed");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF;
    assert_eq!(Err(DecodeCheckpointError::ChecksumMismatch), decode_checkpoint(&bytes));
}

#[test]
fn the_reserve_scales_with_the_screen_and_leaves_headroom() {
    let dimensions = crate::render::Dimensions::new(24, 80).expect("a size within bound");
    assert_eq!(24 * 80 * 16 + 64 * 1024, checkpoint_reserve_bytes(dimensions));
}

#[test]
fn the_largest_screen_reserves_without_overflowing() {
    let dimensions = crate::render::Dimensions::new(4096, 4096).expect("the largest size");
    assert_eq!(4096u64 * 4096 * 16 + 64 * 1024, checkpoint_reserve_bytes(dimensions));
}

#[test]
fn a_checkpoint_covering_everything_up_to_the_output_cursor_is_contiguous() {
    let payload = b"payload".to_vec();
    let envelope = envelope(cursor(1, 20), &payload);
    assert!(contiguous_after_checkpoint(&envelope, cursor(1, 0), cursor(1, 20)));
}

#[test]
fn a_checkpoint_taken_after_the_output_cursor_is_not_contiguous() {
    let payload = b"payload".to_vec();
    let envelope = envelope(cursor(1, 20), &payload);
    assert!(!contiguous_after_checkpoint(&envelope, cursor(1, 0), cursor(1, 10)));
}

#[test]
fn a_gap_between_available_from_and_the_checkpoint_is_not_contiguous() {
    let payload = b"payload".to_vec();
    let envelope = envelope(cursor(1, 20), &payload);
    assert!(!contiguous_after_checkpoint(&envelope, cursor(1, 21), cursor(1, 30)));
}
