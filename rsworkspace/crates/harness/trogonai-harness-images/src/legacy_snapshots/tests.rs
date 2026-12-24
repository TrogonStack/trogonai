use std::cell::RefCell;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_types::ImageAttachment;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn};

use super::*;
use crate::snapshot::{NoSnapshots, SnapshotUnavailableError};

struct RecordingCapturer {
    refuse: Vec<String>,
    seen: RefCell<Vec<String>>,
}

impl RecordingCapturer {
    fn refusing(refuse: &[&str]) -> Self {
        Self {
            refuse: refuse.iter().map(|path| (*path).to_owned()).collect(),
            seen: RefCell::new(Vec::new()),
        }
    }
}

#[async_trait(?Send)]
impl SnapshotCapturer for RecordingCapturer {
    async fn capture(&self, attachment: &ImageAttachment) -> Result<ImageAttachment, SnapshotUnavailableError> {
        self.seen.borrow_mut().push(attachment.path.clone());
        if self.refuse.contains(&attachment.path) {
            return Err(SnapshotUnavailableError);
        }
        let mut captured = attachment.clone();
        captured.snapshot_path = Some(format!("snapshots/{}.png", attachment.id));
        captured.snapshot_sha256 = Some("a".repeat(64));
        Ok(captured)
    }
}

fn image(id: usize, path: &str) -> ImageAttachment {
    ImageAttachment {
        id,
        path: path.to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

fn captured(id: usize, path: &str) -> ImageAttachment {
    ImageAttachment {
        snapshot_path: Some(format!("snapshots/{id}.png")),
        snapshot_sha256: Some("b".repeat(64)),
        ..image(id, path)
    }
}

fn turn(text: &str, images: Vec<ImageAttachment>) -> HistoryTurn {
    let mut user = UserTurn::new(text);
    user.images = images;
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(user, "looking")))
}

fn images_of(turn: &HistoryTurn) -> &[ImageAttachment] {
    turn.user().map_or(&[], |user| user.images.as_slice())
}

#[test]
fn a_conversation_whose_images_all_have_bytes_is_left_alone() {
    let capturer = RecordingCapturer::refusing(&[]);
    let mut history = vec![turn("see it", vec![captured(1, "a.png")])];

    assert!(!block_on(repair_legacy_image_snapshots(&mut history, &capturer)));
    assert!(capturer.seen.borrow().is_empty());
    assert_eq!(images_of(&history[0])[0].snapshot_sha256, Some("b".repeat(64)));
}

#[test]
fn a_conversation_with_no_images_is_left_alone() {
    let mut history = vec![
        turn("nothing attached", Vec::new()),
        HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new("older", 3, 1)),
    ];
    assert!(!block_on(repair_legacy_image_snapshots(
        &mut history,
        &RecordingCapturer::refusing(&[])
    )));
}

#[test]
fn an_image_recorded_only_by_path_is_given_bytes() {
    let capturer = RecordingCapturer::refusing(&[]);
    let mut history = vec![turn("see it", vec![image(1, "a.png")])];

    assert!(block_on(repair_legacy_image_snapshots(&mut history, &capturer)));
    assert_eq!(capturer.seen.borrow().as_slice(), &["a.png".to_owned()]);
    assert_eq!(
        images_of(&history[0])[0].snapshot_path,
        Some("snapshots/1.png".to_owned())
    );
}

#[test]
fn an_image_trogonai_cannot_read_is_dropped_from_its_turn() {
    let capturer = RecordingCapturer::refusing(&["gone.png"]);
    let mut history = vec![turn(
        "see them",
        vec![image(1, "a.png"), image(2, "gone.png"), captured(3, "c.png")],
    )];

    assert!(block_on(repair_legacy_image_snapshots(&mut history, &capturer)));

    let remaining: Vec<usize> = images_of(&history[0]).iter().map(|attachment| attachment.id).collect();
    assert_eq!(remaining, vec![1, 3]);
}

#[test]
fn an_image_missing_only_half_of_what_it_needs_is_captured_again() {
    let capturer = RecordingCapturer::refusing(&[]);
    let mut half = captured(1, "a.png");
    half.snapshot_sha256 = None;
    let mut history = vec![turn("see it", vec![half])];

    assert!(block_on(repair_legacy_image_snapshots(&mut history, &capturer)));
    assert_eq!(images_of(&history[0])[0].snapshot_sha256, Some("a".repeat(64)));
}

#[test]
fn ids_are_settled_before_bytes_are_recorded() {
    let capturer = RecordingCapturer::refusing(&[]);
    let mut history = vec![turn("see [Image #4]", vec![image(0, "a.png")])];

    assert!(block_on(repair_legacy_images(&mut history, &capturer)));
    assert_eq!(
        images_of(&history[0])[0].snapshot_path,
        Some("snapshots/4.png".to_owned())
    );
}

#[test]
fn a_conversation_that_needs_nothing_says_so() {
    let mut history = vec![turn("see it", vec![captured(1, "a.png")])];
    assert!(!block_on(repair_legacy_images(&mut history, &NoSnapshots)));
}
