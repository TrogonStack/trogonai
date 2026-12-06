pub(super) const MAX_STATUS_LINE_LEN: usize = 512;

pub(super) const FREEFORM_QUESTION_HINTS: [&str; 4] = [
    "↑↓ cursor · shift+↑↓ options · tab questions · enter answer · esc cancel",
    "shift+↑↓ options · tab questions · enter answer · esc cancel",
    "tab questions · enter answer · esc cancel",
    "enter answer · esc cancel",
];

pub(super) const PREDEFINED_QUESTION_HINTS: [&str; 3] = [
    "↑↓ options · tab questions · enter answer · esc cancel",
    "tab questions · enter answer · esc cancel",
    "enter answer · esc cancel",
];
