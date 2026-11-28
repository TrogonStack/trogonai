//! The terminal vocabulary the markdown renderer draws with.
//!
//! Theme-dependent escapes come from [`Theme`] the renderer is handed, which is
//! the same answer given per call site instead of per process.

pub use crate::theme::{Theme, activate, builtin, closing_for, current};

/// Copies presentation slots from one theme into another.
pub fn apply_theme(target: &mut Theme, source: &Theme) {
    *target = source.clone();
}

/// Opens bold.
pub const BOLD_OPEN: &str = "\x1b[1m";
/// Closes bold. Also closes dim, which is the same terminal attribute.
pub const BOLD_CLOSE: &str = "\x1b[22m";
/// Opens italic.
pub const ITALIC_OPEN: &str = "\x1b[3m";
/// Closes italic.
pub const ITALIC_CLOSE: &str = "\x1b[23m";
/// Opens dim.
pub const DIM_OPEN: &str = "\x1b[2m";
/// Closes dim. Also closes bold, which is the same terminal attribute.
pub const DIM_CLOSE: &str = "\x1b[22m";
/// Opens underline.
pub const UNDERLINE_OPEN: &str = "\x1b[4m";
/// Closes underline.
pub const UNDERLINE_CLOSE: &str = "\x1b[24m";
/// Opens strikethrough.
pub const STRIKE_OPEN: &str = "\x1b[9m";
/// Closes strikethrough.
pub const STRIKE_CLOSE: &str = "\x1b[29m";

/// Separates two table cells on a row.
///
/// Padded on both sides so the separator lines up with the junction in
/// [`TABLE_JUNCTION`], which carries the same padding as box drawing.
pub const TABLE_COLUMN_SEP: &str = " \u{2502} ";
/// One cell of a table's horizontal rule.
pub const TABLE_HORIZ: &str = "\u{2500}";
/// Where a table's horizontal rule crosses a column separator.
pub const TABLE_JUNCTION: &str = "\u{2500}\u{253c}\u{2500}";
/// Opens each line of a blockquote.
pub const VERTICAL_RULE_PREFIX: &str = "\u{2502} ";
/// Opens each item of an unordered list.
pub const BULLET_MARKER: &str = "\u{2022} ";
/// Stands in for an unchecked task item's checkbox.
pub const TASK_PENDING_MARKER: &str = "\u{2610}";
/// Stands in for a checked task item's checkbox.
pub const TASK_COMPLETED_MARKER: &str = "\u{2713}";

/// How much of a possible table the renderer will hold before giving up on it
/// and emitting the lines as they came.
pub const MAX_PIPE_BUFFER_BYTES: usize = 32 * 1024;

/// How many cells wide a thematic break is drawn.
pub const HORIZONTAL_RULE_WIDTH: usize = 60;

/// OSC 8 links longer than this fall back to literal rendering.
pub const MAX_LINK_URL_BYTES: usize = 2083;

/// Appends `bytes` dimmed.
pub fn write_dim(out: &mut String, bytes: &str) {
    out.push_str(DIM_OPEN);
    out.push_str(bytes);
    out.push_str(DIM_CLOSE);
}

/// Appends a thematic break.
pub fn write_horizontal_rule(out: &mut String) {
    out.push_str(DIM_OPEN);
    for _ in 0..HORIZONTAL_RULE_WIDTH {
        out.push_str(TABLE_HORIZ);
    }
    out.push_str(DIM_CLOSE);
}

#[cfg(test)]
mod tests {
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
}
