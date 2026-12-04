/// Rows reserved for approval panel chrome.
pub const APPROVAL_CHROME_ROWS: u16 = 3;

/// Rows in the compact approval panel.
pub const APPROVAL_PANEL_ROWS_COMPACT: u16 = 8;

/// Rows in the spacious approval panel.
pub const APPROVAL_PANEL_ROWS_SPACIOUS: u16 = 11;

/// Minimum terminal height that permits the spacious approval panel.
pub const APPROVAL_SPACIOUS_MIN_TERMINAL_ROWS: u16 = 34;

/// Label for approving the current request once.
pub const APPROVAL_ONCE_LABEL: &str = "1. Yes";

/// Label for denying the current request.
pub const APPROVAL_DENY_LABEL: &str = "3. No";

/// Full approval navigation hint.
pub const APPROVAL_HINT: &str = "1–3 choose now    ↑↓ or tab options    enter confirm    esc cancel";

/// Full approval navigation hint when amendment is available.
pub const APPROVAL_AMENDMENT_HINT: &str = "1–3 choose now    ↑↓ options    tab amend    enter confirm    esc cancel";

/// Compact approval navigation hint.
pub const APPROVAL_HINT_COMPACT: &str = "1–3 choose now    enter confirm    esc cancel";

/// Minimal approval navigation hint.
pub const APPROVAL_HINT_MINIMAL: &str = "enter confirm    esc cancel";

/// Approval hints ordered from widest to narrowest.
pub const APPROVAL_HINT_VARIANTS: [&str; 3] = [APPROVAL_HINT, APPROVAL_HINT_COMPACT, APPROVAL_HINT_MINIMAL];

/// Amendment hints ordered from widest to narrowest.
pub const APPROVAL_AMENDMENT_HINT_VARIANTS: [&str; 3] =
    [APPROVAL_AMENDMENT_HINT, APPROVAL_HINT_COMPACT, APPROVAL_HINT_MINIMAL];
