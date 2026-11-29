use super::*;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nbody";

fn recorded(bytes: &[u8], media_type: &str) -> ImageAttachment {
    ImageAttachment {
        id: 1,
        path: "/tmp/shot.png".to_owned(),
        media_type: media_type.to_owned(),
        snapshot_path: Some("/tmp/snapshots/image-1.bin".to_owned()),
        snapshot_sha256: Some(digest_hex(bytes)),
    }
}

#[test]
fn bytes_that_agree_with_everything_recorded_are_verified() {
    let snapshot =
        VerifiedSnapshot::verify(&recorded(PNG, "image/png"), PNG.to_vec()).expect("the bytes agree with the record");

    assert_eq!(snapshot.bytes(), PNG);
    assert_eq!(snapshot.media_type(), "image/png");
}

#[test]
fn an_image_that_recorded_no_snapshot_has_nothing_to_check_against() {
    let mut attachment = recorded(PNG, "image/png");
    attachment.snapshot_path = None;
    assert_eq!(
        VerifiedSnapshot::verify(&attachment, PNG.to_vec()),
        Err(SnapshotRejectedError::NotRecorded)
    );

    let mut attachment = recorded(PNG, "image/png");
    attachment.snapshot_sha256 = None;
    assert_eq!(
        VerifiedSnapshot::verify(&attachment, PNG.to_vec()),
        Err(SnapshotRejectedError::NotRecorded)
    );
}

#[test]
fn a_digest_no_sha256_could_be_written_as_is_refused_before_hashing() {
    let mut attachment = recorded(PNG, "image/png");
    attachment.snapshot_sha256 = Some("abc".to_owned());
    assert_eq!(
        VerifiedSnapshot::verify(&attachment, PNG.to_vec()),
        Err(SnapshotRejectedError::UnreadableDigest)
    );
}

#[test]
fn bytes_hashing_to_something_else_are_corrupt() {
    let attachment = recorded(PNG, "image/png");
    let mut altered = PNG.to_vec();
    altered.push(b'!');
    assert_eq!(
        VerifiedSnapshot::verify(&attachment, altered),
        Err(SnapshotRejectedError::Corrupt)
    );
}

#[test]
fn a_digest_recorded_in_uppercase_does_not_match_its_own_bytes() {
    let mut attachment = recorded(PNG, "image/png");
    attachment.snapshot_sha256 = attachment.snapshot_sha256.as_ref().map(|digest| digest.to_uppercase());
    assert_eq!(
        VerifiedSnapshot::verify(&attachment, PNG.to_vec()),
        Err(SnapshotRejectedError::Corrupt)
    );
}

#[test]
fn bytes_that_are_not_an_image_at_all_are_refused() {
    let text = b"not an image".to_vec();
    let attachment = recorded(&text, "image/png");
    assert_eq!(
        VerifiedSnapshot::verify(&attachment, text),
        Err(SnapshotRejectedError::UnsupportedFormat)
    );
}

#[test]
fn bytes_of_one_format_recorded_as_another_are_refused() {
    let attachment = recorded(PNG, "image/jpeg");
    assert_eq!(
        VerifiedSnapshot::verify(&attachment, PNG.to_vec()),
        Err(SnapshotRejectedError::FormatMismatch)
    );
}

#[test]
fn bytes_past_the_ceiling_are_refused_before_they_are_hashed() {
    let oversized = vec![0u8; crate::MAX_IMAGE_BYTES + 1];
    let attachment = recorded(&oversized, "image/png");
    assert_eq!(
        VerifiedSnapshot::verify(&attachment, oversized),
        Err(SnapshotRejectedError::TooLarge)
    );
}

#[test]
fn nothing_is_copied_for_a_turn_that_carries_no_images() {
    let attachment = recorded(PNG, "image/png");
    assert_eq!(NoSnapshots.copy(&attachment, 2), Err(SnapshotUnavailableError));
}
