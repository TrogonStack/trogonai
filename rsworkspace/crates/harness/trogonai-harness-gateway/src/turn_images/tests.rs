use futures_executor::block_on;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Mode};
use trogonai_harness_images::CaptureAbandonedError;
use trogonai_harness_types::ImageAttachment;

use super::*;

// Real, decodable 1x1 PNG images (not just the magic bytes the runtime's own snapshot
// check looks for): admission now decodes every snapshot this module
// reads, so a fixture that only looked like a PNG to the digest check
// would be withheld rather than sent, which is not what these tests
// about reading and indexing are about.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xde, 0x00, 0x00, 0x00, 0x0c, 0x49,
    0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x38, 0xa1, 0xa1, 0x01, 0x00, 0x02, 0xd4, 0x01, 0x19, 0x05, 0x50, 0x8f, 0xa4,
    0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];
const OTHER_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xde, 0x00, 0x00, 0x00, 0x0c, 0x49,
    0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xd0, 0x38, 0xa1, 0x01, 0x00, 0x02, 0x34, 0x01, 0x19, 0x1d, 0x93, 0xd3, 0x2d,
    0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

fn generous_limits() -> ProviderImageLimits {
    ProviderImageLimits {
        max_encoded_bytes: 50 * 1024 * 1024,
        max_dimension_px: Some(8000),
        max_images_per_request: 100,
        source: "test",
    }
}

fn directory() -> SnapshotDirectory {
    let parent = MemoryPrivateDir::new();
    SnapshotDirectory::new(parent.put_dir("snapshots", Mode::PRIVATE_DIR), "/state/snapshots")
}

fn captured(snapshots: &SnapshotDirectory, id: usize, bytes: &[u8]) -> ImageAttachment {
    let mut attachment = ImageAttachment {
        id,
        path: format!("/work/{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    };
    block_on(snapshots.capture_bytes(&mut attachment, bytes, &CaptureBudget::unbounded())).expect("a png captures");
    attachment
}

fn showing(images: Vec<ImageAttachment>) -> Message {
    Message::User {
        content: "look".to_owned(),
        images,
    }
}

#[test]
fn a_conversation_with_no_attachments_resolves_to_nothing_to_show() {
    let snapshots = directory();
    let mut messages = [Message::user("hello"), Message::system("be brief")];

    let resolved = block_on(resolve_turn_images(
        &snapshots,
        &mut messages,
        &CaptureBudget::unbounded(),
        &generous_limits(),
    ))
    .expect("a conversation with no images needs no reading");

    assert!(resolved.is_empty());
}

#[test]
fn every_message_that_carries_images_resolves_against_its_own_index() {
    let snapshots = directory();
    let first = captured(&snapshots, 1, PNG);
    let second = captured(&snapshots, 2, OTHER_PNG);
    let mut messages = [
        Message::user("nothing here"),
        showing(vec![first, second]),
        Message::user("nor here"),
    ];

    let resolved = block_on(resolve_turn_images(
        &snapshots,
        &mut messages,
        &CaptureBudget::unbounded(),
        &generous_limits(),
    ))
    .expect("captured images read back");

    assert_eq!(resolved.message_indexes().collect::<Vec<_>>(), vec![1]);
    let sent = resolved.for_message(1);
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].bytes(), PNG);
    assert_eq!(sent[1].bytes(), OTHER_PNG);
    assert_eq!(sent[0].media_type(), "image/png");
}

#[test]
fn an_image_that_was_never_captured_stops_the_turn() {
    let snapshots = directory();
    let uncaptured = ImageAttachment {
        id: 1,
        path: "/work/1.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    };

    let stopped = block_on(resolve_turn_images(
        &snapshots,
        &mut [showing(vec![uncaptured])],
        &CaptureBudget::unbounded(),
        &generous_limits(),
    ))
    .expect_err("an image with no snapshot cannot be shown");

    assert_eq!(stopped, SnapshotFailureError::MissingSnapshot);
}

#[test]
fn a_cancelled_turn_reads_nothing() {
    let snapshots = directory();
    let attachment = captured(&snapshots, 1, PNG);
    let cancel = CancelToken::new();
    cancel.cancel();

    let stopped = block_on(resolve_turn_images(
        &snapshots,
        &mut [showing(vec![attachment])],
        &CaptureBudget::unbounded().cancelled_by(cancel),
        &generous_limits(),
    ))
    .expect_err("a cancelled turn stops before it reads");

    assert_eq!(
        stopped,
        SnapshotFailureError::Abandoned(CaptureAbandonedError::Cancelled)
    );
}

#[test]
fn a_snapshot_whose_bytes_moved_underneath_it_stops_the_turn() {
    let snapshots = directory();
    let mut attachment = captured(&snapshots, 1, PNG);
    attachment.snapshot_sha256 = Some("0".repeat(64));

    let stopped = block_on(resolve_turn_images(
        &snapshots,
        &mut [showing(vec![attachment])],
        &CaptureBudget::unbounded(),
        &generous_limits(),
    ))
    .expect_err("bytes that do not match what was recorded are refused");

    assert_eq!(stopped, SnapshotFailureError::Corrupt);
}

#[test]
fn resolved_images_are_what_the_encoder_asks_for() {
    let snapshots = directory();
    let attachment = captured(&snapshots, 1, PNG);
    let mut messages = vec![showing(vec![attachment])];

    let resolved = block_on(resolve_turn_images(
        &snapshots,
        &mut messages,
        &CaptureBudget::unbounded(),
        &generous_limits(),
    ))
    .expect("captured images read back");

    assert_eq!(resolved.for_message(0).len(), 1);
    assert!(!resolved.is_empty());
}
