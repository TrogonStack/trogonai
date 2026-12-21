use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn};

use super::*;

fn image(id: usize) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("image-{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

fn turn(text: &str, images: Vec<ImageAttachment>) -> HistoryTurn {
    let mut user = UserTurn::new(text);
    user.images = images;
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(user, "looking")))
}

fn text_of(turn: &HistoryTurn) -> &str {
    user_text_of(turn)
}

fn ids_of(turn: &HistoryTurn) -> Vec<usize> {
    images_of(turn).iter().map(|attachment| attachment.id).collect()
}

#[test]
fn a_history_whose_images_all_have_ids_is_left_alone() {
    let mut history = vec![turn("see [Image #1]", vec![image(1)])];
    assert!(!repair_legacy_zero_image_ids(&mut history));
    assert_eq!(text_of(&history[0]), "see [Image #1]");
    assert_eq!(ids_of(&history[0]), vec![1]);
}

#[test]
fn a_history_with_no_images_is_left_alone() {
    let mut history = vec![
        turn("nothing attached", Vec::new()),
        HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new("older", 3, 1)),
    ];
    assert!(!repair_legacy_zero_image_ids(&mut history));
}

#[test]
fn an_image_keeps_the_number_its_turn_still_names() {
    let mut history = vec![turn("see [Image #7]", vec![image(0)])];
    assert!(repair_legacy_zero_image_ids(&mut history));
    assert_eq!(ids_of(&history[0]), vec![7]);
    assert_eq!(text_of(&history[0]), "see [Image #7]");
}

#[test]
fn a_number_the_conversation_writes_twice_says_nothing() {
    let mut history = vec![
        turn("see [Image #7]", vec![image(0)]),
        turn("and [Image #7] again", Vec::new()),
    ];
    assert!(repair_legacy_zero_image_ids(&mut history));

    assert_eq!(ids_of(&history[0]), vec![1]);
    assert_eq!(text_of(&history[0]), "see [Image #1]");
    assert_eq!(text_of(&history[1]), "and [Image #7] again");
}

#[test]
fn a_number_another_image_already_answers_to_is_taken() {
    let mut history = vec![
        turn("see [Image #4]", vec![image(0)]),
        turn("earlier [Image #9]", vec![image(4)]),
    ];
    assert!(repair_legacy_zero_image_ids(&mut history));

    assert_eq!(ids_of(&history[0]), vec![1]);
    assert_eq!(text_of(&history[0]), "see [Image #1]");
}

#[test]
fn the_lowest_free_number_is_handed_out_in_order() {
    let mut history = vec![
        turn("first [Image #2]", vec![image(0)]),
        turn("second, no placeholder", vec![image(0), image(0)]),
    ];
    assert!(repair_legacy_zero_image_ids(&mut history));

    assert_eq!(ids_of(&history[0]), vec![2]);
    assert_eq!(ids_of(&history[1]), vec![1, 3]);
    assert_eq!(text_of(&history[0]), "first [Image #2]");
    assert_eq!(text_of(&history[1]), "second, no placeholder");
}

#[test]
fn zero_is_not_a_number_an_image_may_keep() {
    let mut history = vec![turn("see [Image #0]", vec![image(0)])];
    assert!(repair_legacy_zero_image_ids(&mut history));

    assert_eq!(ids_of(&history[0]), vec![1]);
    assert_eq!(text_of(&history[0]), "see [Image #1]");
}

#[test]
fn an_image_with_no_placeholder_of_its_own_leaves_the_text_alone() {
    let mut history = vec![turn("no placeholders here", vec![image(0)])];
    assert!(repair_legacy_zero_image_ids(&mut history));

    assert_eq!(ids_of(&history[0]), vec![1]);
    assert_eq!(text_of(&history[0]), "no placeholders here");
}

#[test]
fn images_pair_with_the_openings_that_stand_in_their_positions() {
    let mut history = vec![turn("a [Image #5] b [Image #6] c", vec![image(0), image(0)])];
    assert!(repair_legacy_zero_image_ids(&mut history));

    assert_eq!(ids_of(&history[0]), vec![5, 6]);
    assert_eq!(text_of(&history[0]), "a [Image #5] b [Image #6] c");
}

#[test]
fn an_unreadable_opening_still_takes_its_images_turn() {
    let mut history = vec![turn("a [Image #x] b [Image #6] c", vec![image(0), image(0)])];
    assert!(repair_legacy_zero_image_ids(&mut history));

    assert_eq!(ids_of(&history[0]), vec![1, 6]);
    assert_eq!(text_of(&history[0]), "a [Image #x] b [Image #6] c");
}

#[test]
fn an_opening_that_is_never_closed_ends_the_walk_where_it_started() {
    let slots: Vec<LegacySlot> = LegacySlots::over("a [Image #2 b").collect();
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0].id, None);
    assert_eq!(slots[0].start, 2);
    assert_eq!(slots[0].length, IMAGE_PLACEHOLDER_PREFIX.len());
}

#[test]
fn renumbering_rewrites_only_the_placeholders_that_moved() {
    let mut history = vec![turn(
        "keep [Image #3] and fix [Image #3] here",
        vec![image(0), image(0)],
    )];
    assert!(repair_legacy_zero_image_ids(&mut history));

    assert_eq!(ids_of(&history[0]), vec![1, 2]);
    assert_eq!(text_of(&history[0]), "keep [Image #1] and fix [Image #2] here");
}

#[test]
fn a_turn_nobody_typed_contributes_no_text_and_no_images() {
    let summary = HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new("older [Image #1]", 3, 1));
    assert_eq!(user_text_of(&summary), "");
    assert!(images_of(&summary).is_empty());
    assert_eq!(history_placeholder_id_count(&[summary], 1), 0);
}
