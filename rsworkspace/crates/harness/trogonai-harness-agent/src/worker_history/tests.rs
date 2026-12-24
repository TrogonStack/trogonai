use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn, HistoryTurn};

use super::*;

fn image(id: usize, snapshot: &str) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("/read/{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: Some(snapshot.to_owned()),
        snapshot_sha256: None,
    }
}

#[test]
fn a_compacted_summary_turn_carries_no_images() {
    let summary = CompactedSummaryHistoryTurn::new("summary", 1, 1);
    assert!(history_turn_images(&HistoryTurn::CompactedSummary(summary)).is_empty());
}

#[test]
fn two_lists_with_different_snapshot_paths_do_not_match() {
    let left = [image(1, "/a.png")];
    let right = [image(1, "/b.png")];
    assert!(!same_image_snapshots(&left, &right));
}

#[test]
fn two_lists_with_the_same_snapshots_match() {
    let left = [image(1, "/a.png"), image(2, "/b.png")];
    let right = [image(1, "/a.png"), image(2, "/b.png")];
    assert!(same_image_snapshots(&left, &right));
}

#[test]
fn optional_bytes_treat_absent_and_present_as_different() {
    assert!(optional_bytes_equal(None, None));
    assert!(!optional_bytes_equal(Some("a"), None));
    assert!(optional_bytes_equal(Some("a"), Some("a")));
}

#[test]
fn assistant_turn_images_are_read_from_the_user_half() {
    let turn = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: None,
        user: UserTurn {
            text: "hi".to_owned(),
            images: vec![image(1, "/snap.png")],
            work_id: None,
            message_id: None,
            operations: Vec::new(),
        },
        assistant: String::new(),
        execution: Default::default(),
        provider_replay: None,
    }));
    assert_eq!(history_turn_images(&turn).len(), 1);
}
