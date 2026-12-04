use super::*;

pub(super) const FILE_APPROVAL_HINT: &str = "1–3 choose now    ↑↓ options    tab amend    enter confirm    esc cancel";

pub(super) const FILE_APPROVAL_NAVIGATION_HINT: &str =
    "1–3 choose now    ↑↓ or tab options    enter confirm    esc cancel";

pub(super) const FILE_APPROVAL_SCREEN_HINT: &str =
    "1–3 choose now    ↑↓ options    tab amend    wheel scroll    enter confirm    esc cancel";

pub(super) const FILE_APPROVAL_NAVIGATION_SCREEN_HINT: &str =
    "1–3 choose now    ↑↓ or tab options    wheel scroll    enter confirm    esc cancel";

pub(super) const FILE_APPROVAL_HINT_COMPACT: &str = "1–3 choose now    enter confirm    esc cancel";

pub(super) const FILE_APPROVAL_HINT_MINIMAL: &str = "enter confirm    esc cancel";

pub(super) const FILE_APPROVAL_HINT_VARIANTS: [&str; 3] = [
    FILE_APPROVAL_HINT,
    FILE_APPROVAL_HINT_COMPACT,
    FILE_APPROVAL_HINT_MINIMAL,
];

pub(super) const FILE_APPROVAL_NAVIGATION_HINT_VARIANTS: [&str; 3] = [
    FILE_APPROVAL_NAVIGATION_HINT,
    FILE_APPROVAL_HINT_COMPACT,
    FILE_APPROVAL_HINT_MINIMAL,
];

pub(super) const FILE_APPROVAL_SCREEN_HINT_VARIANTS: [&str; 5] = [
    FILE_APPROVAL_SCREEN_HINT,
    "1–3 choose now    ↑↓ options    wheel scroll    enter confirm    esc cancel",
    "1–3 choose    wheel scroll    enter confirm    esc cancel",
    FILE_APPROVAL_HINT_COMPACT,
    FILE_APPROVAL_HINT_MINIMAL,
];

pub(super) const FILE_APPROVAL_NAVIGATION_SCREEN_HINT_VARIANTS: [&str; 5] = [
    FILE_APPROVAL_NAVIGATION_SCREEN_HINT,
    "1–3 choose now    ↑↓ options    wheel scroll    enter confirm    esc cancel",
    "1–3 choose    wheel scroll    enter confirm    esc cancel",
    FILE_APPROVAL_HINT_COMPACT,
    FILE_APPROVAL_HINT_MINIMAL,
];

pub(super) const FILE_APPROVAL_STATIC_ROWS: usize = 11;

pub(super) const MAX_FILE_APPROVAL_PROJECTED_ROWS: usize = MAX_PREVIEW_LINES + FILE_APPROVAL_STATIC_ROWS + 1;

pub(super) const FILE_APPROVAL_LEFT_INSET: usize = 2;

pub(super) const FILE_APPROVAL_RIGHT_MARGIN: usize = 2;

pub(super) const FILE_APPROVAL_CHOICE_PREFIX_WIDTH: usize = 7;

pub(super) const FILE_APPROVAL_LINE_NUMBER_MIN_WIDTH: usize = 5;
