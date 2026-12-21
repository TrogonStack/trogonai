use super::VsCodeSlot;

/// Maximum length for a configured custom theme name stored at startup.
pub const MAX_THEME_SOURCE_NAME_BYTES: usize = 64;

pub(super) const CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];

/// Maximum theme file size accepted by the parser.
pub const MAX_THEME_BYTES: usize = 1024 * 1024;

pub(super) const VSCODE_SLOT_MAP: [VsCodeSlot; 26] = [
    VsCodeSlot {
        key: "divider",
        sources: &["editorLineNumber.foreground", "panel.border"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "hint",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "statusline",
        sources: &["statusBar.foreground", "editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "tag",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: true,
    },
    VsCodeSlot {
        key: "subtitle",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: true,
    },
    VsCodeSlot {
        key: "system_notice_label",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: true,
    },
    VsCodeSlot {
        key: "system_notice_text",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "dim",
        sources: &["editorLineNumber.foreground", "editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "link",
        sources: &["textLink.foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "warning",
        sources: &["editorWarning.foreground", "terminal.ansiYellow"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "green",
        sources: &["terminal.ansiGreen"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "red",
        sources: &["terminal.ansiRed"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "diff_added",
        sources: &["editorGutter.addedBackground", "terminal.ansiGreen"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "diff_removed",
        sources: &["editorGutter.deletedBackground", "terminal.ansiRed"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "diff_added_marker",
        sources: &["editorGutter.addedBackground", "terminal.ansiGreen"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "diff_removed_marker",
        sources: &["editorGutter.deletedBackground", "terminal.ansiRed"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "approval_button_active",
        sources: &["button.foreground", "editor.background"],
        bg_sources: &["button.background", "editor.foreground"],
        bold: true,
    },
    VsCodeSlot {
        key: "approval_button_inactive",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &["editor.lineHighlightBackground"],
        bold: false,
    },
    VsCodeSlot {
        key: "selected_completion",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: true,
    },
    VsCodeSlot {
        key: "permission_auto",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "user_card_marker",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "user_card_accent",
        sources: &["editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "inline_code",
        sources: &["terminal.ansiCyan", "editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "task_completed",
        sources: &["terminal.ansiGreen", "editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "tool_stdout",
        sources: &["terminal.foreground", "editor.foreground", "foreground"],
        bg_sources: &[],
        bold: false,
    },
    VsCodeSlot {
        key: "tool_stderr",
        sources: &["editorWarning.foreground", "terminal.foreground", "editor.foreground"],
        bg_sources: &[],
        bold: false,
    },
];
