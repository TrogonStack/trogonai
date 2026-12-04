#[test]
fn a_counter_hands_out_the_id_it_was_showing_and_moves_on() {
    let mut counter = super::ImageIdCounter::default();

    assert_eq!(counter.peek(), Some(1));
    assert_eq!(counter.allocate(), Some(1));
    assert_eq!(counter.peek(), Some(2));
    assert_eq!(counter.allocate(), Some(2));
}

#[test]
fn a_counter_with_no_ids_left_hands_out_none_rather_than_the_last_one_twice() {
    let mut counter = super::ImageIdCounter::starting_at(usize::MAX);

    assert_eq!(counter.allocate(), Some(usize::MAX));
    assert_eq!(counter.peek(), None);
    assert_eq!(counter.allocate(), None);
    assert_eq!(counter.allocate(), None);
}

use super::*;

fn image(id: usize) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("/tmp/{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

#[test]
fn sorted_helpers_find_ids_and_validate_uniqueness() {
    let images = [image(1), image(4), image(9)];

    assert!(image_attachments_sorted_by_id(&images));
    assert_eq!(find_image_index_by_id_sorted(&images, 1), Some(0));
    assert_eq!(find_image_index_by_id_sorted(&images, 4), Some(1));
    assert_eq!(find_image_index_by_id_sorted(&images, 9), Some(2));
    assert_eq!(find_image_index_by_id_sorted(&images, 5), None);

    assert!(!image_attachments_sorted_by_id(&[image(2), image(1)]));
    assert!(!image_attachments_sorted_by_id(&[image(1), image(1)]));
    assert!(image_attachments_sorted_by_id(&[]));
    assert!(image_attachments_sorted_by_id(&[image(7)]));
}

#[test]
fn unsorted_lookup_finds_any_order() {
    let images = [image(9), image(1), image(4)];
    assert_eq!(find_image_index_by_id(&images, 1), Some(1));
    assert_eq!(find_image_index_by_id(&images, 5), None);
}

#[test]
fn requested_ids_must_be_a_distinct_non_empty_list() {
    assert_eq!(validate_image_ids(&[]), Err(ImageIdError::Empty));
    assert_eq!(validate_image_ids(&[1, 0]), Err(ImageIdError::Invalid));
    assert_eq!(validate_image_ids(&[1, 2, 1]), Err(ImageIdError::Duplicate));
    assert_eq!(validate_image_ids(&[3, 1, 2]), Ok(()));
}

#[test]
fn resolving_answers_in_the_order_requested() {
    let catalog = [image(1), image(4), image(9)];
    let resolved = resolve_authorized_images(&catalog, &[9, 1]).expect("both are present");
    assert_eq!(resolved.iter().map(|image| image.id).collect::<Vec<_>>(), vec![9, 1]);
}

#[test]
fn resolving_refuses_a_missing_id_and_an_unordered_catalog() {
    let catalog = [image(1), image(4)];
    assert_eq!(
        resolve_authorized_images(&catalog, &[5]),
        Err(ResolveImagesError::Unauthorized)
    );
    assert_eq!(
        resolve_authorized_images(&[image(4), image(1)], &[1]),
        Err(ResolveImagesError::InvalidCatalog)
    );
    assert_eq!(
        resolve_authorized_images(&catalog, &[]),
        Err(ResolveImagesError::Ids(ImageIdError::Empty))
    );
}

#[test]
fn bounds_start_at_one_and_follow_the_highest_id() {
    assert_eq!(
        calculate_next_image_id(&[]),
        Ok(ImageIdBounds {
            maximum_id: None,
            next_id: 1
        })
    );
    assert_eq!(
        calculate_next_image_id(&[image(9), image(2)]),
        Ok(ImageIdBounds {
            maximum_id: Some(9),
            next_id: 10
        })
    );
    assert_eq!(calculate_next_image_id(&[image(0)]), Err(ImageIdBoundsError::Invalid));
    assert_eq!(
        calculate_next_image_id(&[image(usize::MAX)]),
        Err(ImageIdBoundsError::Overflow)
    );
}
