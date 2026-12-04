use super::*;

#[test]
fn a_result_that_named_no_file_does_not_claim_a_partial_view_of_one() {
    let memory = ToolResultMemory::inline(120, 120, false);
    assert_eq!(memory.coverage(), None);
    assert!(!memory.was_truncated());
}

#[test]
fn a_masked_result_is_shorter_without_having_been_truncated() {
    let memory = ToolResultMemory::inline(40, 22, false);
    assert!(
        !memory.was_truncated(),
        "the cap is what truncates; masking only rewrites"
    );
    assert_eq!(memory.output_bytes(), 40);
    assert_eq!(memory.stored_output_bytes(), 22);
}

#[test]
fn an_out_of_line_result_has_both_a_handle_and_a_preview_or_neither() {
    let inline = ToolResultMemory::inline(9, 9, false);
    assert_eq!(inline.output().handle(), None);
    assert_eq!(inline.output().preview(), None);

    let stored = inline.stored("blob-1", "first line");
    assert_eq!(stored.output().handle(), Some("blob-1"));
    assert_eq!(stored.output().preview(), Some("first line"));
}

#[test]
fn images_saved_to_a_store_are_still_remembered_once_the_copy_is_dropped() {
    let carried = ToolResultMemory::inline(12, 12, false).carrying(vec![ToolImage {
        data: "aGk=".to_owned(),
        mime_type: "image/png".to_owned(),
    }]);
    assert!(carried.has_images());
    assert_eq!(carried.image_handle(), None);

    let saved = carried.saving_images("img-1").carrying(Vec::new());
    assert!(saved.images().is_empty());
    assert!(
        saved.has_images(),
        "a gateway asking whether to fetch them would otherwise skip the message"
    );
    assert_eq!(saved.image_handle(), Some("img-1"));
}

#[test]
fn an_unreadable_saved_image_is_not_claimed_as_provider_visible() {
    let memory = ToolResultMemory::inline(8, 8, false)
        .saving_images("img-1")
        .marking_images_unavailable();

    assert!(memory.images_unavailable());
    assert!(!memory.has_images());
    assert_eq!(memory.image_handle(), Some("img-1"));
}

#[test]
fn a_windowed_read_is_remembered_as_a_view_narrower_than_the_file() {
    let memory = ToolResultMemory::inline(2000, 400, true).covering(ReadCoverage::FileHashed);
    assert_eq!(memory.coverage(), Some(ReadCoverage::FileHashed));
    assert!(
        !memory.coverage().expect("a coverage").covers_model_view(),
        "an overwrite authorized against this would delete lines nobody saw"
    );
}
