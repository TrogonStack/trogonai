use trogonai_harness_images::write_image_badge_clipped;
use trogonai_harness_terminal::engine::Grid;

use super::*;

#[test]
fn a_divider_uses_the_active_theme_and_requested_width() {
    let theme = RenderTheme::default();

    assert_eq!(
        compose_divider_row(&theme, 3),
        format!("{}───{RESET_STYLE}", theme.divider_style)
    );
}

#[test]
fn absolute_columns_and_padding_preserve_terminal_positioning() {
    let mut out = String::from("\x1b[1mab");
    append_spaces_to_column(&mut out, 4);
    append_absolute_column(&mut out, 7);

    assert_eq!(out, "\x1b[1mab  \x1b[7G");
    append_spaces_to_column(&mut out, 1);
    assert_eq!(out, "\x1b[1mab  \x1b[7G");
}

#[test]
fn a_clipped_image_badge_closes_osc_8_before_following_cells() {
    let mut out = String::new();
    write_image_badge_clipped(&mut out, 1, "/tmp/a.png", 1).expect("writing to a string cannot fail");
    out.push('Z');

    let mut grid = Grid::new(8, 1).expect("a valid grid");
    grid.feed(out.as_bytes()).expect("valid terminal output");

    let badge_cell = grid.cell_at(1, 1).expect("the badge cell");
    let following_cell = grid.cell_at(1, 2).expect("the following cell");
    assert_eq!(badge_cell.codepoint, '[');
    assert_ne!(badge_cell.style.hyperlink_id, 0);
    assert_eq!(following_cell.style.hyperlink_id, 0);
}

#[test]
fn tiny_widths_clip_prefixes_and_suppress_content_units() {
    let input = "界\u{301}\n[Image #5]";

    let mut zero = String::new();
    append_clipped(&mut zero, input, 0);
    assert!(zero.is_empty());

    let mut two = String::new();
    append_clipped(&mut two, input, 2);
    assert_eq!(two, "界\u{301}");
}

#[test]
fn clipping_never_splits_unicode_display_units() {
    let emoji = "\u{1f469}\u{200d}\u{1f4bb}";

    let mut narrow = String::new();
    append_clipped(&mut narrow, emoji, 1);
    assert_eq!(narrow, "");

    let mut exact = String::new();
    append_clipped(&mut exact, emoji, 2);
    assert_eq!(exact, emoji);

    let text_presentation = "\u{2600}\u{fe0e}";
    let mut text = String::new();
    append_clipped(&mut text, text_presentation, 1);
    assert_eq!(text, text_presentation);
}

#[test]
fn single_line_ellipsis_projections_preserve_semantic_tails() {
    let mut trailing = String::new();
    append_single_line_ellipsized(&mut trailing, "abcdef", 4);
    assert_eq!(trailing, "abc…");

    let mut middle = String::new();
    append_single_line_middle_ellipsized(&mut middle, "abcdef", 5);
    assert_eq!(middle, "ab…ef");

    let mut prefix_biased = String::new();
    append_single_line_prefix_biased_ellipsized(&mut prefix_biased, "abcdefghijkl", 7);
    assert_eq!(prefix_biased, "abcde…l");

    let mut exact = String::new();
    append_single_line_middle_ellipsized(&mut exact, "a\nb", 3);
    assert_eq!(exact, "a b");

    let mut one = String::new();
    append_single_line_middle_ellipsized(&mut one, "界a", 1);
    assert_eq!(one, "…");

    let mut unicode = String::new();
    append_single_line_middle_ellipsized(&mut unicode, "界abcdef", 5);
    assert_eq!(unicode, "界…ef");
    assert_eq!(visible_width(&unicode), 5);

    let mut zero = String::new();
    append_single_line_middle_ellipsized(&mut zero, "abcdef", 0);
    assert!(zero.is_empty());
}
