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

fn expanded(text: &str, images: &[ImageAttachment]) -> String {
    let mut out = String::new();
    expand_placeholders_with_badges(&mut out, text, images, None).expect("a String never fails to be written to");
    out
}

#[test]
fn tokens_become_badges_carrying_their_ids_and_no_path() {
    let images = [image(7, "/tmp/seven.png"), image(3, "/tmp/three.png")];

    let out = expanded("hola [Image #7] mira [Image #3] fin", &images);

    assert_eq!(out, "hola [Image 7] mira [Image 3] fin");
    assert!(!out.contains("file://"));
    assert!(!out.contains("/tmp/seven.png"));
    assert!(!out.contains("/tmp/three.png"));
}

#[test]
fn a_later_turn_image_is_labelled_with_its_own_id() {
    let images = [image(2, "/tmp/two.png")];

    assert_eq!(expanded("[Image #2] second turn", &images), "[Image 2] second turn");
}

#[test]
fn a_linked_badge_also_carries_the_image_its_own_id() {
    let images = [image(2, "/tmp/two.png")];

    let mut out = String::new();
    expand_placeholders_with_linked_badges(&mut out, "[Image #2] second turn", &images, None)
        .expect("a String never fails to be written to");

    assert!(out.contains("[Image 2]"));
    assert!(!out.contains("[Image 1]"));
    assert!(out.contains("file:///tmp/two.png"));
}

#[test]
fn ids_stay_put_no_matter_what_order_they_appear_in() {
    let images = [image(1, "/tmp/one.png"), image(2, "/tmp/two.png")];

    assert_eq!(
        expanded("[Image #2] before [Image #1]", &images),
        "[Image 2] before [Image 1]"
    );
}

#[test]
fn an_unknown_id_is_left_as_the_token_it_was() {
    assert_eq!(expanded("before [Image #9] after", &[]), "before [Image #9] after");
}

#[test]
fn nothing_to_expand_is_reported_as_nothing_expanded() {
    let mut out = String::new();
    let result = expand_placeholders_with_badges(&mut out, "before [Image #9] after", &[], None)
        .expect("a String never fails to be written to");

    assert!(!result.expanded_any);
    assert_eq!(result.cursor_out, None);
}

#[test]
fn a_cursor_at_the_start_stays_at_the_start() {
    let images = [image(1, "/tmp/a.png")];

    let mut out = String::new();
    let result = expand_placeholders_with_badges(&mut out, "[Image #1]X", &images, Some(0))
        .expect("a String never fails to be written to");

    assert_eq!(result.cursor_out, Some(0));
}

#[test]
fn a_cursor_after_the_placeholder_lands_after_the_badge() {
    let images = [image(1, "/tmp/a.png")];

    let mut out = String::new();
    let result = expand_placeholders_with_badges(&mut out, "[Image #1]X", &images, Some(10))
        .expect("a String never fails to be written to");

    assert_eq!(result.cursor_out, Some(out.len() - 1));
}

#[test]
fn a_cursor_at_the_end_lands_at_the_end_of_the_expansion() {
    let images = [image(1, "/tmp/a.png")];

    let mut out = String::new();
    let result = expand_placeholders_with_badges(&mut out, "[Image #1]X", &images, Some(11))
        .expect("a String never fails to be written to");

    assert_eq!(result.cursor_out, Some(out.len()));
}
