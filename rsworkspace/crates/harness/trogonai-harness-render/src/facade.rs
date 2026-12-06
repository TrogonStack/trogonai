//! Shared rendering facade for the interactive terminal.
//!
//! The composition root passes the application version to [`welcome_message`], keeping rendering
//! independent of the entry-point crate.

use std::fmt::Write as _;

use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_output::status_line::{
    STATUSLINE_SEPARATOR, append_session_status_segments, append_status_segment, compact_model_label,
};
pub use trogonai_harness_output::status_line::{SUBAGENT_STATUS_WIDTH, StatuslineItems, build_session_status_line};
use trogonai_harness_text::theme::{self, Style, Theme as SharedTheme};
use trogonai_harness_text::width::{
    prefix_by_width, prefix_by_width_ignoring_ansi, visible_width, visible_width_ignoring_ansi,
};
use trogonai_harness_types::{Channel, ReasoningEffort};

use crate::code_highlight::Theme as CodeTheme;
pub use crate::theme_detection::{Detection as ThemeDetection, ThemeProbe};
pub use crate::theme_protocol::{
    Background as TerminalBackground, parse_osc11_response, truecolor_supported_for_values,
};
pub use crate::user_message_card::Rgb as TerminalRgb;
use crate::user_message_card::UserMessageCard;
use crate::visual_layout::{
    Event, Source, UnitKind, input_prefix, iterator, projected_anchor_column, summarize, terminal_column,
    visible_window,
};

mod constants;
use constants::DEV_REVISION_BYTES;
pub use constants::{BOLD_STYLE, INPUT_PREFIX, RESET_STYLE};

/// All theme-dependent styles used by terminal presentation.
#[derive(Debug, Clone)]
pub struct RenderTheme {
    /// Shared theme slots for every styled surface.
    pub theme: SharedTheme,
    /// Style for an added-line marker after capability selection.
    pub diff_added_marker_style: Style,
    /// Style for a removed-line marker after capability selection.
    pub diff_removed_marker_style: Style,
    terminal_background: Option<TerminalRgb>,
    truecolor_enabled: bool,
    user_message_card: UserMessageCard,
}

impl std::ops::Deref for RenderTheme {
    type Target = SharedTheme;

    fn deref(&self) -> &Self::Target {
        &self.theme
    }
}

impl Default for RenderTheme {
    fn default() -> Self {
        Self::new(false, None)
    }
}

impl RenderTheme {
    /// Initializes every style for a theme and optional detected background.
    #[must_use]
    pub fn new(light: bool, terminal_background: Option<TerminalRgb>) -> Self {
        let mut theme = Self {
            theme: theme::builtin(light),
            diff_added_marker_style: Style::default(),
            diff_removed_marker_style: Style::default(),
            terminal_background,
            truecolor_enabled: true,
            user_message_card: UserMessageCard::default(),
        };
        theme.apply_theme(theme::builtin(light), terminal_background);
        theme
    }

    /// Whether this theme targets a light terminal background.
    #[must_use]
    pub fn is_light(&self) -> bool {
        self.theme.light
    }

    /// Changes whether the next theme initialization uses RGB terminal escapes.
    pub fn set_truecolor_support(&mut self, enabled: bool) {
        self.truecolor_enabled = enabled;
        self.refresh_diff_markers();
    }

    /// Reinitializes every style for a theme and optional detected background.
    pub fn init_theme(&mut self, light: bool, terminal_background: Option<TerminalRgb>) {
        self.apply_theme(theme::builtin(light), terminal_background);
    }

    /// Applies every slot from a shared theme.
    pub fn apply_theme(&mut self, shared: SharedTheme, terminal_background: Option<TerminalRgb>) {
        theme::activate(shared.clone());
        self.theme = shared;
        self.terminal_background = terminal_background;
        self.refresh_diff_markers();
        self.user_message_card.apply_theme(&self.theme, terminal_background);
    }

    /// Whether applying this theme/background pair would change presentation.
    #[must_use]
    pub fn theme_needs_update(&self, light: bool, terminal_background: Option<TerminalRgb>) -> bool {
        if light != self.theme.light {
            return true;
        }
        terminal_background
            .is_some_and(|background| self.terminal_background.is_none_or(|current| current != background))
    }

    /// Syntax-highlighting theme corresponding to this terminal theme.
    #[must_use]
    pub fn code_theme(&self) -> CodeTheme {
        if self.theme.light {
            CodeTheme::Light
        } else {
            CodeTheme::Dark
        }
    }

    /// Submitted-message renderer carrying the same theme state.
    #[must_use]
    pub const fn user_message_card(&self) -> &UserMessageCard {
        &self.user_message_card
    }

    /// Whether diff markers should use RGB terminal escapes.
    #[must_use]
    pub const fn truecolor_enabled(&self) -> bool {
        self.truecolor_enabled
    }

    fn refresh_diff_markers(&mut self) {
        if self.truecolor_enabled {
            self.diff_added_marker_style = self.theme.diff_added_marker_truecolor.clone();
            self.diff_removed_marker_style = self.theme.diff_removed_marker_truecolor.clone();
        } else {
            self.diff_added_marker_style = self.theme.diff_added_marker_fallback.clone();
            self.diff_removed_marker_style = self.theme.diff_removed_marker_fallback.clone();
        }
    }
}

/// Re-export of the terminal theme override parser.
#[must_use]
pub fn explicit_theme_override(environment: &dyn trogonai_harness_host::env::Environment) -> Option<bool> {
    crate::theme_detection::explicit_theme_override(environment)
}

/// Names a custom theme file under `~/.trogonai-agent/themes/<name>.json`.
#[must_use]
pub fn explicit_theme_name(environment: &dyn trogonai_harness_host::env::Environment) -> Option<String> {
    crate::theme_detection::explicit_theme_name(environment)
}

/// Runs the complete theme probe.
#[must_use]
pub fn detect_theme(probe: &ThemeProbe<'_>) -> ThemeDetection {
    probe.detect_theme()
}

/// Re-export of the OSC 11 parser.
#[must_use]
pub fn parse_terminal_background(bytes: &[u8]) -> Option<TerminalBackground> {
    parse_osc11_response(bytes)
}

/// One rendered input row and the cursor column on that row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputLineView {
    /// Bytes to paint.
    pub line: Vec<u8>,
    /// One-based terminal cursor column, or zero for a non-cursor row.
    pub cursor_col: u16,
}

/// Number of visual input rows and the row containing the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MultilineInfo {
    /// Total visual rows, saturated to `u16`.
    pub total_lines: u16,
    /// Zero-based cursor row, saturated to `u16`.
    pub cursor_line: u16,
}

/// Measures the visual rows occupied by input.
#[must_use]
pub fn count_multiline_info(input: &[u8], cursor: usize, width: u16) -> MultilineInfo {
    let summary = summarize(Source::new(input, cursor, width), None);
    MultilineInfo {
        total_lines: u16::try_from(summary.total_rows).unwrap_or(u16::MAX),
        cursor_line: u16::try_from(summary.cursor.row_index).unwrap_or(u16::MAX),
    }
}

/// Builds one row from the cursor-containing visible input window.
#[must_use]
pub fn build_input_line_for_row(
    input: &[u8],
    cursor: usize,
    line_index: usize,
    total_lines: usize,
    width: u16,
) -> InputLineView {
    if width == 0 {
        return InputLineView {
            line: Vec::new(),
            cursor_col: 1,
        };
    }
    let source = Source::new(input, cursor, width);
    let summary = summarize(source, None);
    let window = visible_window(summary.cursor.row_index, summary.total_rows, total_lines.max(1));
    let actual_row = window.first_row.saturating_add(line_index);
    InputLineView {
        line: copy_visual_row(source, actual_row),
        cursor_col: if summary.cursor.row_index == actual_row {
            terminal_column(summary.cursor, width)
        } else {
            0
        },
    }
}

/// Builds the visual input row containing the cursor.
#[must_use]
pub fn build_input_line(input: &[u8], cursor: usize, width: u16) -> InputLineView {
    let multiline = count_multiline_info(input, cursor, width);
    build_input_line_for_row(
        input,
        cursor,
        usize::from(multiline.cursor_line),
        usize::from(multiline.total_lines),
        width,
    )
}

/// Projects a raw input index onto the cursor's visual row.
#[must_use]
pub fn input_column_for_index(input: &[u8], cursor: usize, target: usize, width: u16) -> u16 {
    projected_anchor_column(summarize(Source::new(input, cursor, width), Some(target)), width)
}

/// Whether a byte is printable seven-bit ASCII.
#[must_use]
pub const fn is_printable_ascii(byte: u8) -> bool {
    byte >= 32 && byte <= 126
}

fn copy_visual_row(source: Source<'_>, target_row: usize) -> Vec<u8> {
    let mut output = Vec::new();
    let mut started = false;
    let mut remaining_cells = 0usize;
    let mut omitted_positive_unit = false;
    for event in iterator(source) {
        match event {
            Event::Unit(unit) if unit.row_index < target_row => continue,
            Event::Unit(unit) if unit.row_index > target_row => break,
            Event::Unit(unit) => {
                start_visual_row(
                    source.terminal_cols,
                    target_row,
                    &mut output,
                    &mut started,
                    &mut remaining_cells,
                );
                if remaining_cells == 0 {
                    continue;
                }
                match unit.kind {
                    UnitKind::Text => {
                        if unit.cell_width == 0 {
                            if !omitted_positive_unit {
                                output.extend_from_slice(&source.input[unit.raw_start..unit.raw_end]);
                            }
                        } else if unit.cell_width <= remaining_cells {
                            output.extend_from_slice(&source.input[unit.raw_start..unit.raw_end]);
                            remaining_cells -= unit.cell_width;
                            omitted_positive_unit = false;
                        } else {
                            omitted_positive_unit = true;
                        }
                    }
                    UnitKind::PastePlaceholder => {
                        let bytes = &source.input[unit.raw_start..unit.raw_end];
                        let valid = std::str::from_utf8(bytes).unwrap_or("");
                        let visible = prefix_by_width(valid, remaining_cells);
                        output.extend_from_slice(visible.as_bytes());
                        let emitted_width = visible_width(visible);
                        remaining_cells -= emitted_width;
                        omitted_positive_unit = emitted_width < unit.cell_width;
                    }
                    UnitKind::Tab => {
                        if unit.cell_width > 0 && unit.cell_width <= remaining_cells {
                            output.resize(output.len() + unit.cell_width, b' ');
                            remaining_cells -= unit.cell_width;
                            omitted_positive_unit = false;
                        } else if unit.cell_width > 0 {
                            omitted_positive_unit = true;
                        }
                    }
                    UnitKind::SkillToken(index) => {
                        let token = &source.skill_tokens[index];
                        if unit.cell_width <= remaining_cells {
                            output.extend_from_slice(token.name().as_bytes());
                            remaining_cells -= unit.cell_width;
                            omitted_positive_unit = false;
                        } else {
                            omitted_positive_unit = true;
                        }
                    }
                    UnitKind::ImageBadge { .. } => {}
                }
            }
            Event::RowEnd(row) if row.index < target_row => continue,
            Event::RowEnd(row) if row.index == target_row => {
                start_visual_row(
                    source.terminal_cols,
                    target_row,
                    &mut output,
                    &mut started,
                    &mut remaining_cells,
                );
                break;
            }
            Event::RowEnd(_) => break,
        }
    }
    output
}

fn start_visual_row(
    width: u16,
    row_index: usize,
    output: &mut Vec<u8>,
    started: &mut bool,
    remaining_cells: &mut usize,
) {
    if *started {
        return;
    }
    *started = true;
    let prefix = input_prefix(row_index);
    output.extend_from_slice(prefix_by_width(prefix.bytes, usize::from(width)).as_bytes());
    *remaining_cells = usize::from(width).saturating_sub(prefix.cell_width);
}

/// Channel, version, and revision supplied by the composition root for the
/// welcome banner's build label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildLabelInput<'a> {
    /// Which update stream produced this binary.
    pub channel: Channel,
    /// Application version text.
    pub version: &'a str,
    /// Git revision baked into dev builds.
    pub revision: &'a str,
}

/// Dev builds ship on every merged PR, so the version alone cannot identify the
/// binary: the header carries the commit and a brighter `[dev]` tag.
#[must_use]
pub fn write_build_label(input: BuildLabelInput<'_>, theme: &RenderTheme) -> String {
    match input.channel {
        Channel::Stable => format!("v{}", input.version),
        Channel::Dev => {
            if input.revision.len() < DEV_REVISION_BYTES || input.revision == "unknown" {
                format!("v{} {}[dev]{}", input.version, theme.hint_style, theme.dim_style)
            } else {
                format!(
                    "v{}-{} {}[dev]{}",
                    input.version,
                    &input.revision[..DEV_REVISION_BYTES],
                    theme.hint_style,
                    theme.dim_style
                )
            }
        }
    }
}

/// Builds the welcome banner using build metadata supplied by the composition root.
#[must_use]
pub fn welcome_message(version: &str, theme: &RenderTheme) -> String {
    welcome_message_with_build(
        BuildLabelInput {
            channel: Channel::Stable,
            version,
            revision: "",
        },
        theme,
    )
}

/// Builds the welcome banner from an explicit build label input.
#[must_use]
pub fn welcome_message_with_build(input: BuildLabelInput<'_>, theme: &RenderTheme) -> String {
    let build_label = write_build_label(input, theme);
    format!(
        "{}TrogonAI Agent{}{} {build_label} · Run /help for commands{RESET_STYLE}\n\n",
        theme.subtitle_style, RESET_STYLE, theme.dim_style
    )
}

/// Inputs used to build a status line.
#[derive(Debug, Clone, Copy)]
pub struct HintLine<'a> {
    /// Whether permission input is active.
    pub awaiting_permission: bool,
    /// Whether credentials are available.
    pub has_api_key: bool,
    /// Provider-qualified model name.
    pub model: &'a str,
    /// Current permission mode.
    pub permission_mode: PermissionMode,
    /// Number of queued messages.
    pub queued_count: usize,
    /// Whether fast mode is active.
    pub fast_mode: bool,
    /// Whether the model supports fast mode.
    pub model_supports_fast: bool,
    /// Current reasoning effort.
    pub effort: &'a ReasoningEffort,
    /// Whether the model supports reasoning effort.
    pub model_supports_effort: bool,
    /// Additional status segments.
    pub statusline: StatuslineItems<'a>,
    /// Visible terminal width.
    pub width: u16,
    /// Bytes available in the caller's status-line buffer.
    pub output_capacity: usize,
}

/// Builds the status line shown beneath input.
#[must_use]
pub fn build_hint_line(input: HintLine<'_>, theme: &RenderTheme) -> String {
    if input.width == 0 {
        return String::new();
    }
    let mut output = String::with_capacity(256);
    if !input.awaiting_permission && !input.has_api_key {
        append_status_segment(&mut output, "run /login", input.output_capacity);
    }
    if !input.awaiting_permission && input.queued_count > 0 {
        append_status_segment(
            &mut output,
            &format!("queued {}", input.queued_count),
            input.output_capacity,
        );
    }
    let model_label = compact_model_label(input.model);
    let permission_label = permission_mode_status_label(input.permission_mode, theme);
    let status_limit = usize::from(input.width).min(input.output_capacity);
    if visible_width_ignoring_ansi(&permission_label)
        + visible_width(STATUSLINE_SEPARATOR)
        + visible_width(&model_label)
        <= status_limit
    {
        append_status_segment(&mut output, &permission_label, input.output_capacity);
    }
    append_session_status_segments(
        &mut output,
        &model_label,
        input.effort,
        input.model_supports_effort,
        input.model_supports_fast && input.fast_mode,
        input.statusline,
        status_limit,
        input.output_capacity,
    );
    prefix_by_width_ignoring_ansi(&output, usize::from(input.width)).to_owned()
}

fn permission_mode_status_label(mode: PermissionMode, theme: &RenderTheme) -> String {
    match mode {
        PermissionMode::Ask => "ask".to_owned(),
        PermissionMode::Auto => format!("{}auto{}", theme.permission_auto_style, theme.statusline_style),
        PermissionMode::Yolo => format!("{}full access{}", theme.permission_auto_style, theme.statusline_style),
    }
}

/// Formats the instruction printed when a session is handed to another process.
#[must_use]
pub fn format_resume_handoff(session_id: &str, terminal_cols: u16, theme: &RenderTheme) -> String {
    const LABEL: &str = "Continue session with:";
    const COMMAND: &str = "trogonai-agent --resume ";
    let separator = if LABEL.len() + 1 + COMMAND.len() + session_id.len() <= usize::from(terminal_cols) {
        " "
    } else {
        "\n  "
    };
    let mut output = String::new();
    let _ = writeln!(
        output,
        "{}{LABEL}{separator}{COMMAND}{session_id}{RESET_STYLE}",
        theme.dim_style
    );
    output
}

#[cfg(test)]
mod tests;
