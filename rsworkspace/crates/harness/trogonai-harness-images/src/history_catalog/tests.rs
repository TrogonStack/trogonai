use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn};

use super::*;

fn image(id: usize, path: &str) -> ImageAttachment {
    ImageAttachment {
        id,
        path: path.to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

fn turn(images: Vec<ImageAttachment>) -> HistoryTurn {
    let mut user = UserTurn::new("look at this");
    user.images = images;
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(user, "looking")))
}

fn summary() -> HistoryTurn {
    HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new("older turns", 3, 1))
}

fn ids(catalog: &ImageCatalog) -> Vec<usize> {
    catalog.attachments().iter().map(|attachment| attachment.id).collect()
}

#[test]
fn a_conversation_with_no_images_authorizes_none() {
    let catalog = ImageCatalog::collect(&[turn(Vec::new()), summary()], &[]).expect("nothing attached is a catalog");
    assert!(catalog.is_empty());
    assert_eq!(catalog.len(), 0);
}

#[test]
fn the_catalog_is_every_image_the_conversation_has_attached() {
    let history = vec![turn(vec![image(3, "c.png")]), turn(vec![image(1, "a.png")])];
    let catalog = ImageCatalog::collect(&history, &[image(2, "b.png")]).expect("distinct non-zero ids are a catalog");

    assert_eq!(ids(&catalog), vec![1, 2, 3]);
    assert_eq!(
        catalog.attachment_for_id(2).map(|found| found.path.as_str()),
        Some("b.png")
    );
    assert!(catalog.attachment_for_id(4).is_none());
}

#[test]
fn a_summary_turn_authorizes_nothing_of_its_own() {
    let catalog =
        ImageCatalog::collect(&[summary(), turn(vec![image(1, "a.png")])], &[]).expect("a summary attaches nothing");
    assert_eq!(ids(&catalog), vec![1]);
}

#[test]
fn an_image_that_was_never_given_an_id_is_not_a_catalog_entry() {
    let error = ImageCatalog::collect(&[], &[image(0, "a.png")]).expect_err("id zero is not a catalog id");
    assert_eq!(error, ImageCatalogError::InvalidImageId);
    assert_eq!(error.label(), "InvalidImageId");
}

#[test]
fn two_images_cannot_answer_to_the_same_id() {
    let history = vec![turn(vec![image(1, "a.png")]), turn(vec![image(1, "b.png")])];
    let error = ImageCatalog::collect(&history, &[]).expect_err("one id cannot name two images");
    assert_eq!(error, ImageCatalogError::DuplicateImageId);
    assert_eq!(error.label(), "DuplicateImageId");
}

#[test]
fn replacing_the_current_images_keeps_what_history_authorized() {
    let history = vec![turn(vec![image(1, "old.png")])];
    let catalog = ImageCatalog::collect(&history, &[image(2, "typing.png")]).expect("the catalog is well formed");

    let replaced = catalog
        .replacing_current_images(&[image(2, "typing.png")], &[image(3, "instead.png")])
        .expect("the old current images still match");

    assert_eq!(ids(&replaced), vec![1, 3]);
    assert_eq!(
        replaced.attachment_for_id(1).map(|found| found.path.as_str()),
        Some("old.png")
    );
}

#[test]
fn replacing_nothing_with_nothing_leaves_the_catalog_as_it_was() {
    let catalog = ImageCatalog::collect(&[turn(vec![image(1, "a.png")])], &[]).expect("the catalog is well formed");
    let replaced = catalog
        .replacing_current_images(&[], &[])
        .expect("changing nothing changes nothing");
    assert_eq!(replaced, catalog);
}

#[test]
fn replacing_an_image_the_catalog_never_held_is_refused_as_stale() {
    let catalog = ImageCatalog::collect(&[], &[image(1, "a.png")]).expect("the catalog is well formed");
    let error = catalog
        .replacing_current_images(&[image(9, "gone.png")], &[])
        .expect_err("an unknown id means the caller is behind");
    assert_eq!(error, ImageCatalogError::StaleImageCatalog);
    assert_eq!(error.label(), "StaleImageCatalog");
}

#[test]
fn replacing_an_image_the_catalog_spells_differently_is_refused_as_stale() {
    let catalog = ImageCatalog::collect(&[], &[image(1, "a.png")]).expect("the catalog is well formed");
    let error = catalog
        .replacing_current_images(&[image(1, "moved.png")], &[])
        .expect_err("a changed path means the caller is behind");
    assert_eq!(error, ImageCatalogError::StaleImageCatalog);
}

#[test]
fn the_images_being_replaced_must_themselves_be_a_list_of_distinct_ids() {
    let catalog = ImageCatalog::collect(&[], &[image(1, "a.png")]).expect("the catalog is well formed");

    assert_eq!(
        catalog
            .replacing_current_images(&[image(0, "a.png")], &[])
            .expect_err("id zero was never authorized"),
        ImageCatalogError::InvalidImageId
    );
    assert_eq!(
        catalog
            .replacing_current_images(&[image(1, "a.png"), image(1, "a.png")], &[])
            .expect_err("one id cannot be replaced twice"),
        ImageCatalogError::DuplicateImageId
    );
}

#[test]
fn a_finished_turn_adds_the_images_it_attached() {
    let catalog = ImageCatalog::collect(&[], &[image(1, "a.png")]).expect("the catalog is well formed");
    let merged = catalog
        .merging_history_turn(&turn(vec![image(2, "b.png"), image(3, "c.png")]))
        .expect("new ids are new authority");

    assert_eq!(ids(&merged), vec![1, 2, 3]);
}

#[test]
fn a_finished_turn_repeating_an_id_it_already_had_adds_nothing() {
    let catalog = ImageCatalog::collect(&[], &[image(1, "a.png")]).expect("the catalog is well formed");
    let merged = catalog
        .merging_history_turn(&turn(vec![image(1, "a.png")]))
        .expect("the same image under the same id is the same authority");

    assert_eq!(ids(&merged), vec![1]);
}

#[test]
fn a_finished_turn_reusing_an_id_for_another_image_is_refused_as_stale() {
    let catalog = ImageCatalog::collect(&[], &[image(1, "a.png")]).expect("the catalog is well formed");
    let error = catalog
        .merging_history_turn(&turn(vec![image(1, "different.png")]))
        .expect_err("an id cannot come to mean another image");
    assert_eq!(error, ImageCatalogError::StaleImageCatalog);
}

#[test]
fn a_finished_turn_must_itself_attach_a_list_of_distinct_ids() {
    let catalog = ImageCatalog::default();

    assert_eq!(
        catalog
            .merging_history_turn(&turn(vec![image(0, "a.png")]))
            .expect_err("id zero is not a catalog id"),
        ImageCatalogError::InvalidImageId
    );
    assert_eq!(
        catalog
            .merging_history_turn(&turn(vec![image(1, "a.png"), image(1, "b.png")]))
            .expect_err("one turn cannot attach an id twice"),
        ImageCatalogError::DuplicateImageId
    );
}

#[test]
fn merging_a_summary_turn_leaves_the_catalog_as_it_was() {
    let catalog = ImageCatalog::collect(&[], &[image(1, "a.png")]).expect("the catalog is well formed");
    let merged = catalog
        .merging_history_turn(&summary())
        .expect("a summary attaches nothing");
    assert_eq!(merged, catalog);
}

#[test]
fn a_history_says_whether_it_ever_attached_an_id() {
    let history = vec![summary(), turn(vec![image(4, "d.png")])];
    assert!(history_contains_image_id(&history, 4));
    assert!(!history_contains_image_id(&history, 5));
    assert!(!history_contains_image_id(&[], 4));
}

#[test]
fn the_entries_can_be_taken_out_of_a_catalog_that_is_owned() {
    let catalog =
        ImageCatalog::collect(&[], &[image(1, "a.png"), image(2, "b.png")]).expect("the catalog is well formed");
    let attachments = catalog.into_attachments();
    assert_eq!(attachments.len(), 2);
    assert_eq!(attachments[0].id, 1);
}
