use trogonai_harness_types::{ImageId, ImageToken, Span};

use super::*;

fn composer(text: &str) -> Composer {
    let mut composer = Composer::new();
    composer.set_text(text);
    composer
}

fn column(cells: usize) -> PreferredColumn {
    PreferredColumn::new(cells)
}

#[test]
fn a_legal_target_moves_the_cursor_and_takes_the_selection_with_it() {
    let mut composer = composer("abcdef");
    composer.begin_selection(1);
    composer.extend_selection(4);
    let entities = RegisteredEntities::new();
    let mut navigation = VerticalNavigation::new();

    assert!(navigation.apply_target(&mut composer, &entities, Some(5), column(3)));
    assert_eq!(composer.cursor(), 5);
    assert!(composer.selection().is_none());
    assert_eq!(navigation.preferred_column(), Some(column(3)));
}

#[test]
fn a_press_with_nowhere_to_go_leaves_the_composer_exactly_as_it_was() {
    let mut composer = composer("abcdef");
    let entities = RegisteredEntities::new();
    let mut navigation = VerticalNavigation::new();
    navigation.apply_target(&mut composer, &entities, Some(4), column(4));
    composer.begin_selection(1);
    composer.extend_selection(4);

    assert!(!navigation.apply_target(&mut composer, &entities, None, column(0)));
    assert_eq!(composer.cursor(), 4);
    let selection = composer.selection().expect("the drag is still on");
    assert_eq!((selection.start(), selection.end()), (1, 4));
    assert_eq!(
        navigation.preferred_column(),
        None,
        "a refused move stops aiming at anything"
    );
}

#[test]
fn a_target_inside_a_placeholder_is_not_a_place_the_cursor_can_be() {
    let mut composer = composer("[Image #1]");
    composer.set_cursor(0);
    let mut entities = RegisteredEntities::new();
    entities.register_image_token(ImageToken {
        span: Span::new(0, composer.len()).expect("a forward range"),
        id: ImageId::new(1),
    });
    let mut navigation = VerticalNavigation::new();

    assert!(!navigation.apply_target(&mut composer, &entities, Some(3), column(3)));
    assert_eq!(composer.cursor(), 0);
    assert_eq!(navigation.preferred_column(), None);
}

#[test]
fn a_target_beside_a_placeholder_is_somewhere_the_cursor_can_be() {
    let mut composer = composer("[Image #1]");
    composer.set_cursor(0);
    let mut entities = RegisteredEntities::new();
    entities.register_image_token(ImageToken {
        span: Span::new(0, composer.len()).expect("a forward range"),
        id: ImageId::new(1),
    });
    let mut navigation = VerticalNavigation::new();

    assert!(navigation.apply_target(&mut composer, &entities, Some(10), column(10)));
    assert_eq!(composer.cursor(), 10);
}

#[test]
fn moving_with_selection_drags_from_where_the_cursor_started() {
    let mut composer = composer("abcdef");
    composer.set_cursor(2);
    let entities = RegisteredEntities::new();
    let mut navigation = VerticalNavigation::new();

    assert!(navigation.apply_target_with_selection(&mut composer, &entities, Some(5), column(3), true));
    let selection = composer.selection().expect("the move started a drag");
    assert_eq!((selection.start(), selection.end()), (2, 5));
    assert_eq!(navigation.preferred_column(), Some(column(3)));
}

#[test]
fn a_placeholder_the_text_no_longer_backs_does_not_block_the_cursor() {
    let mut composer = composer("[Image #2]");
    let mut entities = RegisteredEntities::new();
    entities.register_image_token(ImageToken {
        span: Span::new(0, composer.len()).expect("a forward range"),
        id: ImageId::new(1),
    });
    let mut navigation = VerticalNavigation::new();

    assert!(
        navigation.apply_target(&mut composer, &entities, Some(3), column(3)),
        "the registration names an image the text does not"
    );
}
