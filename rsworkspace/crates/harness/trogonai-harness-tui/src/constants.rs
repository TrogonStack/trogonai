//! Every constant the crate names, in one place, so a limit or a marker is changed where it is read.

use std::time::Duration;

use crate::file_approval_chrome_row::FileApprovalChromeRow;
use trogonai_harness_render::footer_approval_ui::FileApprovalScreenRowKind;

pub(crate) const FILE_SCREEN_MIN_ROWS: u16 = 8;

pub(crate) const FILE_SCREEN_SPACED_CONTROLS_MIN_ROWS: u16 = 15;

pub(crate) const COMMAND_SCREEN_SPACED_CONTROLS_MIN_ROWS: u16 = 13;

pub(crate) const REVIEW_LINE_NUMBER_MIN_WIDTH: usize = 5;

pub(crate) const DOCUMENT_SCROLL_WHEEL_ROWS: i32 = 3;

pub(crate) const TRANSCRIPT_REVIEW_SEPARATOR_ROWS: usize = 2;

pub(crate) const PROGRESSIVE_TRANSCRIPT_ENTRY_THRESHOLD: usize = 128;

pub(crate) const PROGRESSIVE_TRANSCRIPT_BYTE_THRESHOLD: usize = 32 * 1024;

pub(crate) const PROGRESSIVE_REVIEW_ROW_THRESHOLD: usize = 512;

pub(crate) const TRANSCRIPT_LAYOUT_CHECKPOINT_LINES: usize = 64;

pub(crate) const SOLID_DIVIDER_GLYPH: &str = "─";

pub(crate) const DOTTED_DIVIDER_GLYPH: &str = "┄";

pub(crate) const COMPACT_FILE_APPROVAL_CHROME_ROWS: [FileApprovalChromeRow; 8] = [
    FileApprovalChromeRow::DottedDivider,
    FileApprovalChromeRow::Row(FileApprovalScreenRowKind::Header),
    FileApprovalChromeRow::Row(FileApprovalScreenRowKind::Question),
    FileApprovalChromeRow::Row(FileApprovalScreenRowKind::Choice(0)),
    FileApprovalChromeRow::Row(FileApprovalScreenRowKind::Choice(1)),
    FileApprovalChromeRow::Row(FileApprovalScreenRowKind::Choice(2)),
    FileApprovalChromeRow::Row(FileApprovalScreenRowKind::Divider),
    FileApprovalChromeRow::Row(FileApprovalScreenRowKind::Hint),
];

pub(crate) const SPACED_FILE_APPROVAL_CHROME_ROWS: [FileApprovalChromeRow; 11] = [
    FileApprovalChromeRow::DottedDivider,
    FileApprovalChromeRow::Row(FileApprovalScreenRowKind::Header),
    FileApprovalChromeRow::Spacer,
    FileApprovalChromeRow::Row(FileApprovalScreenRowKind::Question),
    FileApprovalChromeRow::Spacer,
    FileApprovalChromeRow::Row(FileApprovalScreenRowKind::Choice(0)),
    FileApprovalChromeRow::Row(FileApprovalScreenRowKind::Choice(1)),
    FileApprovalChromeRow::Row(FileApprovalScreenRowKind::Choice(2)),
    FileApprovalChromeRow::Spacer,
    FileApprovalChromeRow::Row(FileApprovalScreenRowKind::Divider),
    FileApprovalChromeRow::Row(FileApprovalScreenRowKind::Hint),
];

pub(crate) const COMMAND_REVIEW_HINT_COMPACT: &str = "1–3 choose now    enter confirm    esc cancel";

pub(crate) const COMMAND_REVIEW_HINT_MINIMAL: &str = "enter confirm    esc cancel";

pub(crate) const COMMAND_REVIEW_AMENDMENT_HINTS: [&str; 5] = [
    "1–3 choose now    ↑↓ options    tab amend    wheel scroll    enter confirm    esc cancel",
    "1–3 choose now    ↑↓ options    wheel scroll    enter confirm    esc cancel",
    "1–3 choose    wheel scroll    enter confirm    esc cancel",
    COMMAND_REVIEW_HINT_COMPACT,
    COMMAND_REVIEW_HINT_MINIMAL,
];

pub(crate) const COMMAND_REVIEW_NAVIGATION_HINTS: [&str; 5] = [
    "1–3 choose now    ↑↓ or tab options    wheel scroll    enter confirm    esc cancel",
    "1–3 choose now    ↑↓ options    wheel scroll    enter confirm    esc cancel",
    "1–3 choose    wheel scroll    enter confirm    esc cancel",
    COMMAND_REVIEW_HINT_COMPACT,
    COMMAND_REVIEW_HINT_MINIMAL,
];

/// Terminal bytes written when ask presentation restores the terminal.
pub const RESTORE_TERMINAL_SEQUENCE: &str = "\x1b[0m\x1b]8;;\x1b\\\x1b[?25h\x1b[?7h\n";

/// Terminal bytes written when ask presentation prepares the terminal.
pub const PREPARE_TERMINAL_SEQUENCE: &str = "\x1b[0m\x1b]8;;\x1b\\\x1b[?7l";

pub(crate) const BOUNDARY_REPLACEMENT: &[u8] = b"\xef\xbf\xbd\x1b[0m";

/// The column the first report of a pair is taken at.
pub const FIRST_TAG_COLUMN: u16 = 1;

/// The column the second report of a pair is taken at.
pub const CONFIRMATION_TAG_COLUMN: u16 = 2;

/// How long a reply may be outstanding with nothing arriving.
pub const CURSOR_PROBE_RESPONSE_IDLE_TIMEOUT: Duration = Duration::from_millis(100);

pub(crate) const MAX_RESPONSE_BYTES: usize = 16;

pub(crate) const CURSOR_PROBE_MAX_CANDIDATE_BYTES: usize = 64;

pub(crate) const MAX_DEFERRED_BYTES: usize = MAX_RESPONSE_BYTES + CURSOR_PROBE_MAX_CANDIDATE_BYTES;

pub(crate) const MAX_FORWARD_BYTES: usize = MAX_DEFERRED_BYTES + 1;

pub(crate) const SGR_MOUSE_MAX_BYTES: u8 = 18;

pub(crate) const CONTROL_SEQUENCE_DISCARD_MAX_BYTES: u16 = 32;

pub(crate) const KITTY_UP_KEY: u16 = 57_352;

pub(crate) const KITTY_DOWN_KEY: u16 = 57_353;

pub(crate) const SHIFT_MODIFIER: u16 = 0x01;

pub(crate) const ALT_MODIFIER: u16 = 0x02;

pub(crate) const CTRL_MODIFIER: u16 = 0x04;

pub(crate) const SUPER_MODIFIER: u16 = 0x08;

pub(crate) const KEYPAD_SUPPORTED_MODIFIERS: u16 = SHIFT_MODIFIER | ALT_MODIFIER | CTRL_MODIFIER | SUPER_MODIFIER;

pub(crate) const MAX_INPUT_READS_PER_FACT_COLLECTION: usize = 32;

pub(crate) const INPUT_BUFFER_BYTES: usize = 128;

pub(crate) const ROOMY_HEADER_ROWS: u16 = 2;

/// Maximum inline rows including the roomy header.
pub const MAX_INLINE_ROWS: u16 = 12;

/// The choices a server's screen lists, in the order it lists them.
pub(crate) const SERVER_CHOICES: [trogonai_harness_mcp::menu_state::Action; 5] = [
    trogonai_harness_mcp::menu_state::Action::Authenticate,
    trogonai_harness_mcp::menu_state::Action::Logout,
    trogonai_harness_mcp::menu_state::Action::Remove,
    trogonai_harness_mcp::menu_state::Action::TrustApprove,
    trogonai_harness_mcp::menu_state::Action::TrustReject,
];

pub(crate) const SIGN_IN_LABEL: &str = "Open the sign-in page";

pub(crate) const ANSWERS_WIDTH: usize = "   yes  no".len();

pub(crate) const MAX_INPUT_BYTES: usize = 4096;

pub(crate) const RESIZE_PENDING_BIT: u8 = 1 << 0;

pub(crate) const AFFIRMATIVE_CLAIMED_BIT: u8 = 1 << 1;

pub(crate) const CLEAR_RESIZE_PENDING_MASK: u8 = !RESIZE_PENDING_BIT;

pub(crate) const CLEAR_AFFIRMATIVE_CLAIMED_MASK: u8 = !AFFIRMATIVE_CLAIMED_BIT;

#[cfg(test)]
pub(crate) const APPROVAL_SCROLLBACK_TRANSCRIPT: &str = concat!(
    "APPROVAL_SCROLLBACK_01\nAPPROVAL_SCROLLBACK_02\nAPPROVAL_SCROLLBACK_03\n",
    "APPROVAL_SCROLLBACK_04\nAPPROVAL_SCROLLBACK_05\nAPPROVAL_SCROLLBACK_06\n",
    "APPROVAL_SCROLLBACK_07\nAPPROVAL_SCROLLBACK_08\nAPPROVAL_SCROLLBACK_09\n",
    "APPROVAL_SCROLLBACK_10\nAPPROVAL_SCROLLBACK_11\nAPPROVAL_SCROLLBACK_12\n",
    "APPROVAL_SCROLLBACK_13\nAPPROVAL_SCROLLBACK_14\nAPPROVAL_SCROLLBACK_15\n",
    "APPROVAL_SCROLLBACK_16\nAPPROVAL_SCROLLBACK_17\nAPPROVAL_SCROLLBACK_18\n",
    "APPROVAL_SCROLLBACK_19\nAPPROVAL_SCROLLBACK_20\nAPPROVAL_SCROLLBACK_21\n",
    "APPROVAL_SCROLLBACK_22\nAPPROVAL_SCROLLBACK_23\nAPPROVAL_SCROLLBACK_24\n",
    "APPROVAL_SCROLLBACK_25\nAPPROVAL_SCROLLBACK_26\nAPPROVAL_SCROLLBACK_27\n",
    "APPROVAL_SCROLLBACK_28\nAPPROVAL_SCROLLBACK_29\nAPPROVAL_SCROLLBACK_30\n",
    "APPROVAL_SCROLLBACK_31\nAPPROVAL_SCROLLBACK_32\nAPPROVAL_SCROLLBACK_33\n",
    "APPROVAL_SCROLLBACK_34\nAPPROVAL_SCROLLBACK_35\nAPPROVAL_SCROLLBACK_36\n",
    "APPROVAL_SCROLLBACK_37\nAPPROVAL_SCROLLBACK_38\nAPPROVAL_SCROLLBACK_39\n",
    "APPROVAL_SCROLLBACK_40\n",
);

pub(crate) const MOUSE_REPORT_ESCAPE_TIMEOUT_MS: i64 = 250;

pub(crate) const TRACE_SCOPE: &str = "theme";

/// How long a reply may sit half-arrived.
///
/// Shorter than the cursor probe's hundred milliseconds because an OSC 11 reply begins with the
/// same Escape the Escape key sends, and a person who pressed Escape should not wait on a reply
/// that is never coming.
pub const THEME_MONITOR_RESPONSE_IDLE_TIMEOUT: Duration = Duration::from_millis(75);

/// How long the terminal has to answer a query.
pub const BACKGROUND_RESPONSE_TIMEOUT: Duration = Duration::from_millis(200);

pub(crate) const THEME_MONITOR_MAX_CANDIDATE_BYTES: usize = 64;

pub(crate) const DARK_RESPONSE: &[u8] = b"\x1b[?997;1n";

pub(crate) const LIGHT_RESPONSE: &[u8] = b"\x1b[?997;2n";

pub(crate) const OSC11_PREFIX: &[u8] = b"\x1b]11;rgb:";
