use super::*;

#[test]
fn the_dark_theme_is_what_a_renderer_gets_without_asking() {
    assert_eq!(Theme::default().name, "trogonai-dark");
}

#[test]
fn grey_moves_the_other_way_on_a_light_background() {
    assert_eq!(Theme::trogonai_dark().inline_code_open.as_ref(), "\x1b[38;5;255m");
    assert_eq!(Theme::trogonai_light().inline_code_open.as_ref(), "\x1b[38;5;235m");
    assert_eq!(Theme::trogonai_dark().task_completed_open.as_ref(), "\x1b[38;5;252m");
    assert_eq!(Theme::trogonai_light().task_completed_open.as_ref(), "\x1b[38;5;238m");
}

#[test]
fn apply_theme_copies_themed_inline_and_task_slots() {
    let mut target = Theme::trogonai_dark();
    let source = Theme::trogonai_light();
    apply_theme(&mut target, &source);
    assert_eq!(target.inline_code_open, source.inline_code_open);
    assert_eq!(target.task_completed_open, source.task_completed_open);
    assert_eq!(target.inline_code_close(), "\x1b[39m");
}

#[test]
fn dim_wraps_what_it_is_given() {
    let mut out = String::from("head ");
    write_dim(&mut out, "quiet");
    assert_eq!(out, "head \x1b[2mquiet\x1b[22m");
}

#[test]
fn a_thematic_break_is_sixty_cells_of_rule() {
    let mut out = String::new();
    write_horizontal_rule(&mut out);
    let drawn = out
        .strip_prefix(DIM_OPEN)
        .and_then(|rest| rest.strip_suffix(DIM_CLOSE))
        .expect("the rule is dimmed");
    assert_eq!(drawn.chars().count(), HORIZONTAL_RULE_WIDTH);
    assert!(drawn.chars().all(|cell| cell == '\u{2500}'));
}

#[test]
fn the_box_characters_are_the_ones_the_contract_spelled_in_bytes() {
    assert_eq!(TABLE_COLUMN_SEP.as_bytes(), b" \xe2\x94\x82 ");
    assert_eq!(TABLE_HORIZ.as_bytes(), b"\xe2\x94\x80");
    assert_eq!(TABLE_JUNCTION.as_bytes(), b"\xe2\x94\x80\xe2\x94\xbc\xe2\x94\x80");
    assert_eq!(VERTICAL_RULE_PREFIX.as_bytes(), b"\xe2\x94\x82 ");
    assert_eq!(BULLET_MARKER.as_bytes(), b"\xe2\x80\xa2 ");
    assert_eq!(TASK_PENDING_MARKER.as_bytes(), b"\xe2\x98\x90");
    assert_eq!(TASK_COMPLETED_MARKER.as_bytes(), b"\xe2\x9c\x93");
}
