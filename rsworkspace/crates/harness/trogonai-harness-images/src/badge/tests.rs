use trogonai_harness_types::span::{ImageId, Span};

use super::*;

fn badge(image_id: usize, abs_path: &str) -> String {
    let mut out = String::new();
    write_image_badge(&mut out, image_id, abs_path).expect("writing to a string cannot fail");
    out
}

fn clipped(image_id: usize, abs_path: &str, max_cells: usize) -> String {
    let mut out = String::new();
    write_image_badge_clipped(&mut out, image_id, abs_path, max_cells).expect("writing to a string cannot fail");
    out
}

fn token(id: usize, start: usize, end: usize) -> ImageToken {
    ImageToken {
        span: Span::new(start, end).expect("a forward range"),
        id: ImageId::new(id),
    }
}

#[test]
fn a_badge_is_a_hyperlink_wrapped_around_a_label() {
    assert_eq!(
        badge(2, "/tmp/pic.png"),
        "\x1b]8;;file:///tmp/pic.png\x1b\\[Image 2]\x1b]8;;\x1b\\"
    );
}

#[test]
fn a_space_in_a_filename_does_not_end_the_link_early() {
    assert_eq!(
        badge(1, "/home/me/CleanShot 2026.png"),
        "\x1b]8;;file:///home/me/CleanShot%202026.png\x1b\\[Image 1]\x1b]8;;\x1b\\"
    );
}

#[test]
fn the_characters_a_uri_reserves_are_encoded_rather_than_sent_as_they_are() {
    assert_eq!(
        badge(1, "/tmp/a#b?c%d.png"),
        "\x1b]8;;file:///tmp/a%23b%3Fc%25d.png\x1b\\[Image 1]\x1b]8;;\x1b\\"
    );
}

#[test]
fn a_badge_costs_exactly_what_its_label_reads_as() {
    assert_eq!(image_badge_visible_width(1), "[Image 1]".len());
    assert_eq!(image_badge_visible_width(10), "[Image 10]".len());
    assert_eq!(image_badge_visible_width(100), "[Image 100]".len());
}

#[test]
fn a_label_cut_to_fit_still_closes_the_link_it_opened() {
    let written = clipped(10, "/tmp/a.png", 8);

    assert!(written.contains("\x1b]8;;file:///tmp/a.png\x1b\\"), "{written:?}");
    assert!(written.contains("[Image 1"), "{written:?}");
    assert!(written.ends_with("\x1b]8;;\x1b\\"), "{written:?}");
}

#[test]
fn a_single_cell_is_enough_to_open_and_close_the_link() {
    let written = clipped(1, "/tmp/a.png", 1);

    assert!(written.contains("\x1b]8;;file:///tmp/a.png\x1b\\["), "{written:?}");
    assert!(written.ends_with("\x1b]8;;\x1b\\"), "{written:?}");
}

#[test]
fn no_room_at_all_writes_nothing_rather_than_an_empty_link() {
    assert_eq!(clipped(1, "/tmp/a.png", 0), "");
}

#[test]
fn the_link_is_never_the_part_that_gets_cut() {
    let written = clipped(1, "/tmp/a b#c.png", 4);

    assert!(written.contains("file:///tmp/a%20b%23c.png"), "{written:?}");
    assert!(written.ends_with("\x1b]8;;\x1b\\"), "{written:?}");
}

#[test]
fn an_offset_at_a_token_boundary_follows_the_rewrite() {
    let source = [token(8, 3, 13)];
    let target = [token(100, 3, 15)];

    assert_eq!(
        project_offset_through_placeholder_rewrite(&source, &target, 20, 3),
        Some(3)
    );
    assert_eq!(
        project_offset_through_placeholder_rewrite(&source, &target, 20, 13),
        Some(15)
    );
    assert_eq!(
        project_offset_through_placeholder_rewrite(&source, &target, 20, 20),
        Some(22)
    );
}

#[test]
fn an_offset_inside_a_token_has_nowhere_to_land() {
    let source = [token(8, 3, 13)];
    let target = [token(100, 3, 15)];

    assert_eq!(
        project_offset_through_placeholder_rewrite(&source, &target, 20, 8),
        None
    );
}

#[test]
fn two_texts_that_are_not_rewrites_of_each_other_project_nothing() {
    let source = [token(8, 3, 13)];
    let target = [token(100, 3, 15)];

    assert_eq!(
        project_offset_through_placeholder_rewrite(&source, &[], 20, 3),
        None,
        "a different number of tokens is a different text"
    );
    assert_eq!(
        project_offset_through_placeholder_rewrite(&source, &target, 20, 21),
        None,
        "an offset past the end of the source"
    );
    assert_eq!(
        project_offset_through_placeholder_rewrite(&source, &target, 12, 3),
        None,
        "a token reaching past the end of the source"
    );
    assert_eq!(
        project_offset_through_placeholder_rewrite(&source, &[token(100, 3, 3)], 20, 3),
        None,
        "a badge that stands for nothing"
    );
}

#[test]
fn tokens_out_of_order_project_nothing() {
    let source = [token(1, 10, 20), token(2, 3, 8)];
    let target = [token(1, 10, 22), token(2, 3, 9)];

    assert_eq!(
        project_offset_through_placeholder_rewrite(&source, &target, 40, 30),
        None
    );
}

#[test]
fn an_offset_after_several_tokens_carries_every_earlier_change() {
    let source = [token(1, 2, 12), token(2, 20, 30)];
    let target = [token(1, 2, 14), token(2, 22, 35)];

    assert_eq!(
        project_offset_through_placeholder_rewrite(&source, &target, 40, 40),
        Some(45)
    );
}

#[test]
fn an_attachment_is_found_by_the_id_a_placeholder_names() {
    let attachments = [
        ImageAttachment {
            id: 1,
            path: "/tmp/one.png".to_owned(),
            media_type: "image/png".to_owned(),
            snapshot_path: None,
            snapshot_sha256: None,
        },
        ImageAttachment {
            id: 4,
            path: "/tmp/four.png".to_owned(),
            media_type: "image/png".to_owned(),
            snapshot_path: None,
            snapshot_sha256: None,
        },
    ];

    assert_eq!(
        find_by_id(&attachments, 4).map(|found| found.path.as_str()),
        Some("/tmp/four.png")
    );
    assert!(find_by_id(&attachments, 2).is_none());
}
