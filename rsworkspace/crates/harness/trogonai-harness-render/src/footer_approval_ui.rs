//! Approval-panel and file-review footer presentation.

use std::fmt::Write as _;

use trogonai_harness_contracts::{FileApprovalIntent, FileApprovalScope, MutationOperation};
use trogonai_harness_permissions::approval_prompt::Projection as ApprovalProjection;
use trogonai_harness_permissions::request::{FileApprovalRequest, PermissionRequest, RequestOrigin};
use trogonai_harness_permissions::{AmendedChoice, OfferedAnswers};
use trogonai_harness_text::terminal::{Escaped, TerminalSafe};
use trogonai_harness_text::width::{
    display_unit_at, prefix_by_width, trim_break_whitespace, visible_width, visible_width_ignoring_ansi,
    widest_fitting, wrap_cut_ignoring_ansi,
};
use trogonai_harness_text::{FileChangePreview, MAX_PREVIEW_LINES, PreviewOp, PreviewRow};

use crate::facade::{BOLD_STYLE, RESET_STYLE, RenderTheme};
use crate::footer_approval_readiness::{
    CommittedFooterApprovalShell, SettledFileApprovalShell, committed_footer_approval_rows, settled_file_approval,
};
use crate::interaction_state::{
    APPROVAL_AMENDMENT_HINT_VARIANTS, APPROVAL_CHROME_ROWS, APPROVAL_DENY_LABEL, APPROVAL_HINT, APPROVAL_HINT_VARIANTS,
    APPROVAL_ONCE_LABEL, APPROVAL_PANEL_ROWS_COMPACT, APPROVAL_PANEL_ROWS_SPACIOUS,
    APPROVAL_SPACIOUS_MIN_TERMINAL_ROWS,
};
use crate::picker_presentation::picker_window;
use crate::row_text::{append_clipped, append_single_line_ellipsized, compose_divider_row};

mod constants;
use constants::{
    FILE_APPROVAL_CHOICE_PREFIX_WIDTH, FILE_APPROVAL_HINT_MINIMAL, FILE_APPROVAL_HINT_VARIANTS,
    FILE_APPROVAL_LEFT_INSET, FILE_APPROVAL_LINE_NUMBER_MIN_WIDTH, FILE_APPROVAL_NAVIGATION_HINT_VARIANTS,
    FILE_APPROVAL_NAVIGATION_SCREEN_HINT_VARIANTS, FILE_APPROVAL_RIGHT_MARGIN, FILE_APPROVAL_SCREEN_HINT_VARIANTS,
    FILE_APPROVAL_STATIC_ROWS, MAX_FILE_APPROVAL_PROJECTED_ROWS,
};

/// A row reused by the alternate full-screen file review.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileApprovalScreenRowKind {
    /// Row divider.
    Divider,
    /// Approval title and operation.
    Header,
    /// File path and approval question.
    Question,
    /// One decision choice.
    Choice(u8),
    /// Keyboard guidance.
    Hint,
}

/// One composed alternate-screen row and whether its semantic content fit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComposedFileApprovalScreenRow {
    /// ANSI-styled row text.
    pub text: String,
    /// Whether the complete semantic content is represented.
    pub complete: bool,
}

/// Frame state shared by rows of an alternate file-approval screen.
#[derive(Clone, Copy, Debug)]
pub struct FileApprovalScreenRowInput<'a, 'p, 'r> {
    /// Who requested the approval.
    pub origin: &'a RequestOrigin,
    /// Highlighted decision index.
    pub selected_choice: u8,
    /// Available terminal columns.
    pub width: u16,
    /// Whether affirmative controls may be exposed.
    pub affirmative_visible: bool,
    /// Whether the surrounding review document can scroll.
    pub document_scrollable: bool,
    /// Current approval state, when amendment text is being projected.
    pub amendment: Option<ApprovalProjection<'p, 'r>>,
}

/// Composes one row for the alternate file-approval review screen.
#[must_use]
pub fn compose_file_approval_screen_row(
    theme: &RenderTheme,
    request: &FileApprovalRequest,
    kind: FileApprovalScreenRowKind,
    input: FileApprovalScreenRowInput<'_, '_, '_>,
) -> ComposedFileApprovalScreenRow {
    let width = input.width;
    let offered = file_offered_answers(input.amendment);
    match kind {
        FileApprovalScreenRowKind::Divider => ComposedFileApprovalScreenRow {
            text: compose_divider_row(theme, width),
            complete: true,
        },
        FileApprovalScreenRowKind::Header => {
            let header = project_file_approval_header(request, width);
            ComposedFileApprovalScreenRow {
                text: compose_file_approval_header_row(theme, request, header, input.origin, width),
                complete: header.action_visible && header.path.complete_basename_visible,
            }
        }
        FileApprovalScreenRowKind::Question => ComposedFileApprovalScreenRow {
            text: compose_file_approval_question_row(
                theme,
                request,
                project_file_approval_header(request, width),
                width,
            ),
            complete: true,
        },
        FileApprovalScreenRowKind::Choice(index) if index >= offered.count() => ComposedFileApprovalScreenRow {
            text: String::new(),
            complete: true,
        },
        FileApprovalScreenRowKind::Choice(index) => ComposedFileApprovalScreenRow {
            text: compose_file_approval_choice_row_with_blocked(
                theme,
                request,
                input.selected_choice,
                index,
                input.amendment,
                width,
                offered.answer_at(index) != trogonai_harness_permissions::PromptAnswer::Deny
                    && !input.affirmative_visible,
            ),
            complete: file_approval_choice_label_fits(request, file_choice_kind(offered, index), width),
        },
        FileApprovalScreenRowKind::Hint => ComposedFileApprovalScreenRow {
            text: compose_file_approval_hint_row_with_text(
                theme,
                width,
                &file_approval_hint_for(
                    offered,
                    widest_fitting(
                        file_approval_hint_variants_for(input.amendment, input.document_scrollable),
                        usize::from(width).saturating_sub(FILE_APPROVAL_LEFT_INSET),
                    )
                    .unwrap_or(FILE_APPROVAL_HINT_MINIMAL),
                ),
            ),
            complete: true,
        },
    }
}

/// Measures an inline approval panel using a command embedded in its label.
#[must_use]
pub fn inline_approval_panel_rows(label: &str, width: u16, terminal_rows: u16) -> u16 {
    inline_approval_panel_rows_for_command(label, None, width, terminal_rows)
}

/// Measures an inline approval panel, preferring the complete command.
#[must_use]
pub fn inline_approval_panel_rows_for_command(
    label: &str,
    command: Option<&str>,
    width: u16,
    terminal_rows: u16,
) -> u16 {
    let generic_rows = approval_panel_rows_for_terminal_rows(terminal_rows);
    let Some(projection) = project_inline_command(label, command, width) else {
        return generic_rows.saturating_sub(1);
    };
    generic_rows.saturating_sub(2).saturating_add(projection.rows)
}

/// Composes one row of an inline generic approval panel.
#[must_use]
pub fn compose_inline_approval_panel_row(
    theme: &RenderTheme,
    approval: ApprovalProjection<'_, '_>,
    width: u16,
    terminal_rows: u16,
    row_index: u16,
) -> String {
    let generic_rows = approval_panel_rows_for_terminal_rows(terminal_rows);
    let request = approval.request();
    let command = approval_command_display(request);
    let Some(projection) = project_inline_command(request.label(), command.as_deref(), width) else {
        return compose_approval_panel_row(theme, approval, width, row_index, generic_rows);
    };

    let action_row = approval_action_row_start(generic_rows);
    if row_index < action_row {
        return compose_approval_panel_row(theme, approval, width, row_index, generic_rows);
    }
    if row_index < action_row.saturating_add(projection.rows) {
        return compose_inline_command_row(theme, projection.encoded.as_str(), width, row_index - action_row)
            .unwrap_or_default();
    }
    compose_approval_panel_row(
        theme,
        approval,
        width,
        row_index.saturating_sub(projection.rows).saturating_add(1),
        generic_rows,
    )
}

fn approval_panel_rows_for_terminal_rows(terminal_rows: u16) -> u16 {
    if terminal_rows >= APPROVAL_SPACIOUS_MIN_TERMINAL_ROWS {
        APPROVAL_PANEL_ROWS_SPACIOUS
    } else {
        APPROVAL_PANEL_ROWS_COMPACT
    }
}

fn approval_action_row_start(row_count: u16) -> u16 {
    if row_count >= APPROVAL_PANEL_ROWS_SPACIOUS {
        4
    } else {
        3
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct InlineCommandProjection {
    encoded: ProjectedCommandText,
    rows: u16,
}

/// Terminal-safe command text retaining line feeds as structural boundaries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectedCommandText(String);

impl ProjectedCommandText {
    /// Returns the encoded command.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consumes the projection.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

/// Encodes command controls while retaining hard line boundaries.
#[must_use]
pub fn project_command_text(command: &str) -> ProjectedCommandText {
    let mut output = String::new();
    for (index, line) in command.split('\n').enumerate() {
        if index > 0 {
            output.push('\n');
        }
        output.push_str(TerminalSafe::encode(line.as_bytes(), usize::MAX).as_str());
    }
    ProjectedCommandText(output)
}

fn project_inline_command(label: &str, command: Option<&str>, width: u16) -> Option<InlineCommandProjection> {
    let target = command_target_for_approval(label, command)?;
    let encoded = project_command_text(target);
    let rows = inline_command_rows(encoded.as_str(), width).ok()?;
    Some(InlineCommandProjection { encoded, rows })
}

/// Failure to fit even one command display unit.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("the command does not fit in the available width")]
pub struct CommandDoesNotFitError;

/// Former name of [`CommandDoesNotFitError`].
pub type CommandDoesNotFit = CommandDoesNotFitError;

/// Iterator-like cursor over wrapped terminal-safe command segments.
#[derive(Clone, Debug)]
pub struct CommandSegmentIterator<'a> {
    remaining: &'a str,
    content_width: usize,
    trailing_empty_line: bool,
}

impl<'a> CommandSegmentIterator<'a> {
    fn new(encoded: &'a str, width: u16) -> Self {
        Self::with_content_width(encoded, usize::from(width).saturating_sub(visible_width("  $ ")))
    }

    /// Creates a segment cursor for an already-computed content width.
    #[must_use]
    pub const fn with_content_width(encoded: &'a str, content_width: usize) -> Self {
        Self {
            remaining: encoded,
            content_width,
            trailing_empty_line: false,
        }
    }

    /// Returns the next wrapped segment.
    pub fn next_segment(&mut self) -> Result<Option<&'a str>, CommandDoesNotFitError> {
        if self.remaining.is_empty() {
            if !self.trailing_empty_line {
                return Ok(None);
            }
            self.trailing_empty_line = false;
            return Ok(Some(""));
        }
        if self.content_width == 0 {
            return Err(CommandDoesNotFitError);
        }

        let line_end = self.remaining.find('\n').unwrap_or(self.remaining.len());
        let line = &self.remaining[..line_end];
        if line.is_empty() {
            self.consume_hard_line(line_end);
            return Ok(Some(""));
        }

        // Text that still needs escaping must never reach the terminal, so a line
        // that is not already safe is refused like one that cannot fit.
        let escaped = Escaped::new(line).ok_or(CommandDoesNotFitError)?;
        let hard_cut = escaped.prefix_by_width(self.content_width);
        if hard_cut.is_empty() {
            return Err(CommandDoesNotFitError);
        }
        let segment = if hard_cut.len() < line.len() {
            let soft_cut = wrap_cut_ignoring_ansi(line, self.content_width);
            if !soft_cut.is_empty() && soft_cut.len() < hard_cut.len() {
                soft_cut
            } else {
                hard_cut
            }
        } else {
            hard_cut
        };
        if segment.len() == line.len() {
            self.consume_hard_line(line_end);
        } else {
            let untrimmed = &line[segment.len()..];
            let trimmed = trim_break_whitespace(untrimmed);
            self.remaining = &self.remaining[segment.len() + untrimmed.len() - trimmed.len()..];
        }
        Ok(Some(segment))
    }

    fn consume_hard_line(&mut self, line_end: usize) {
        if line_end == self.remaining.len() {
            self.remaining = &self.remaining[line_end..];
            return;
        }
        self.remaining = &self.remaining[line_end + 1..];
        self.trailing_empty_line = self.remaining.is_empty();
    }
}

fn inline_command_rows(encoded: &str, width: u16) -> Result<u16, CommandDoesNotFitError> {
    if encoded.is_empty() {
        return Ok(1);
    }
    let mut segments = CommandSegmentIterator::new(encoded, width);
    let mut rows = 0_u16;
    while segments.next_segment()?.is_some() {
        rows = rows.saturating_add(1);
    }
    Ok(rows)
}

fn compose_inline_command_row(
    theme: &RenderTheme,
    encoded: &str,
    width: u16,
    command_row: u16,
) -> Result<String, CommandDoesNotFitError> {
    let segment = inline_command_segment(encoded, width, command_row)?.ok_or(CommandDoesNotFitError)?;
    let mut row = String::new();
    row.push_str(&theme.tag_style);
    row.push_str(if command_row == 0 { "  $ " } else { "    " });
    row.push_str(segment);
    row.push_str(RESET_STYLE);
    Ok(row)
}

fn inline_command_segment(encoded: &str, width: u16, command_row: u16) -> Result<Option<&str>, CommandDoesNotFitError> {
    if encoded.is_empty() {
        return Ok((command_row == 0).then_some(""));
    }
    let mut segments = CommandSegmentIterator::new(encoded, width);
    let mut current_row = 0;
    while let Some(segment) = segments.next_segment()? {
        if current_row == command_row {
            return Ok(Some(segment));
        }
        current_row += 1;
    }
    Ok(None)
}

/// Semantic role of one projected file-approval row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileApprovalRowKind {
    /// Top divider.
    TopDivider,
    /// Header.
    Header,
    /// Spacer after the header.
    HeaderPreviewSpacer,
    /// Preview row at the contained index.
    Preview(usize),
    /// Disclosure that preview rows are hidden.
    HiddenPreview,
    /// Spacer before the question.
    PreviewQuestionSpacer,
    /// Approval question.
    Question,
    /// Decision choice.
    Choice(u8),
    /// Spacer before keyboard guidance.
    ChoiceHintSpacer,
    /// Keyboard guidance.
    Hint,
    /// Bottom divider.
    BottomDivider,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct FileApprovalPathProjection {
    start: usize,
    leading_ellipsis: bool,
    complete_basename_visible: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileApprovalHeaderProjection {
    action: &'static str,
    path: FileApprovalPathProjection,
    show_stats: bool,
    stats_width: usize,
    action_visible: bool,
}

/// Width- and height-bounded file-approval row projection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileApprovalProjection {
    rows: Vec<FileApprovalRowKind>,
    header: FileApprovalHeaderProjection,
    /// Whether the whole basename is represented.
    pub complete_basename_visible: bool,
    /// Whether all decision labels are represented.
    pub all_choice_labels_visible: bool,
    /// Whether changed content or its notice is represented.
    pub changed_or_notice_visible: bool,
    /// Number of omitted preview rows.
    pub hidden_preview_count: usize,
    /// Whether omission is disclosed.
    pub hidden_preview_disclosed: bool,
    preview_number_width: usize,
}

impl FileApprovalProjection {
    fn new(header: FileApprovalHeaderProjection) -> Self {
        Self {
            rows: Vec::with_capacity(MAX_FILE_APPROVAL_PROJECTED_ROWS),
            header,
            complete_basename_visible: false,
            all_choice_labels_visible: false,
            changed_or_notice_visible: false,
            hidden_preview_count: 0,
            hidden_preview_disclosed: false,
            preview_number_width: FILE_APPROVAL_LINE_NUMBER_MIN_WIDTH,
        }
    }

    /// Ordered rows selected for this geometry.
    #[must_use]
    pub fn rows(&self) -> &[FileApprovalRowKind] {
        &self.rows
    }

    /// Whether an affirmative answer may be exposed for this projection.
    #[must_use]
    pub fn affirmative_eligible(&self) -> bool {
        self.complete_basename_visible
            && self.all_choice_labels_visible
            && self.changed_or_notice_visible
            && (self.hidden_preview_count == 0 || self.hidden_preview_disclosed)
    }
}

/// Rows desired by the canonical uncompressed file-approval frame.
#[must_use]
pub fn file_approval_desired_rows(preview: &FileChangePreview<String>) -> u16 {
    u16::try_from(FILE_APPROVAL_STATIC_ROWS + preview.lines().len().min(MAX_PREVIEW_LINES)).unwrap_or(u16::MAX)
}

/// Picker rows required after subtracting shared footer chrome.
#[must_use]
pub fn file_approval_picker_rows(request: &FileApprovalRequest) -> u16 {
    file_approval_desired_rows(request.preview()).saturating_sub(APPROVAL_CHROME_ROWS)
}

/// Selects file-approval rows and computes affirmative-readiness visibility.
#[must_use]
pub fn project_file_approval(
    request: &FileApprovalRequest,
    selected_choice: u8,
    width: u16,
    allocated_rows: u16,
) -> FileApprovalProjection {
    project_file_approval_with_answers(request, selected_choice, width, allocated_rows, OfferedAnswers::Every)
}

/// Selects bounded file-approval rows for exactly the answers currently offered.
#[must_use]
pub fn project_file_approval_with_answers(
    request: &FileApprovalRequest,
    selected_choice: u8,
    width: u16,
    allocated_rows: u16,
    offered: OfferedAnswers,
) -> FileApprovalProjection {
    let choice_count = usize::from(offered.count());
    let preview = request.preview();
    let preview_count = preview.lines().len().min(MAX_PREVIEW_LINES);
    let target_count = usize::from(allocated_rows).min(usize::from(file_approval_desired_rows(preview)));
    let mut result = FileApprovalProjection::new(project_file_approval_header(request, width));
    if target_count == 0 {
        return result;
    }

    let mut remaining = target_count;
    let mut choice_selected = [false; 3];
    let choice_rows = choice_count.min(remaining);
    let choice_window = picker_window(
        choice_count,
        usize::from(selected_choice).min(choice_count - 1),
        u16::try_from(choice_rows).unwrap_or(3),
    );
    for selected in &mut choice_selected[choice_window.start()..choice_window.end()] {
        *selected = true;
    }
    remaining -= choice_rows;

    let header_selected = take_row(&mut remaining);
    let question_selected = take_row(&mut remaining);
    let mut preview_selected = [false; MAX_PREVIEW_LINES];
    let mut selected_preview_count = 0;
    if remaining > 0 {
        for (index, line) in preview.lines()[..preview_count].iter().enumerate() {
            if file_approval_preview_line_qualifies(line) {
                preview_selected[index] = true;
                selected_preview_count = 1;
                remaining -= 1;
                break;
            }
        }
    }

    let mut disclosure_selected = false;
    let unselected_preview_count = preview_count - selected_preview_count;
    if unselected_preview_count <= remaining {
        for selected in &mut preview_selected[..preview_count] {
            if *selected {
                continue;
            }
            *selected = true;
            selected_preview_count += 1;
            remaining -= 1;
        }
    } else if remaining > 0 {
        disclosure_selected = true;
        remaining -= 1;
        for selected in &mut preview_selected[..preview_count] {
            if remaining == 0 {
                break;
            }
            if *selected {
                continue;
            }
            *selected = true;
            selected_preview_count += 1;
            remaining -= 1;
        }
    }

    let top_divider_selected = take_row(&mut remaining);
    let bottom_divider_selected = take_row(&mut remaining);
    let hint_selected = take_row(&mut remaining);
    let header_preview_spacer_selected = take_row(&mut remaining);
    let preview_question_spacer_selected = take_row(&mut remaining);
    let choice_hint_spacer_selected = remaining > 0;

    if top_divider_selected {
        result.rows.push(FileApprovalRowKind::TopDivider);
    }
    if header_selected {
        result.rows.push(FileApprovalRowKind::Header);
    }
    if header_preview_spacer_selected {
        result.rows.push(FileApprovalRowKind::HeaderPreviewSpacer);
    }
    for (index, selected) in preview_selected[..preview_count].iter().enumerate() {
        if !selected {
            continue;
        }
        result.rows.push(FileApprovalRowKind::Preview(index));
        let line = &preview.lines()[index];
        if file_approval_preview_line_qualifies(line) {
            result.changed_or_notice_visible = true;
        }
        result.preview_number_width = result.preview_number_width.max(preview_line_number_width(line));
    }
    if disclosure_selected {
        result.rows.push(FileApprovalRowKind::HiddenPreview);
    }
    if preview_question_spacer_selected {
        result.rows.push(FileApprovalRowKind::PreviewQuestionSpacer);
    }
    if question_selected {
        result.rows.push(FileApprovalRowKind::Question);
    }
    for (index, selected) in choice_selected.into_iter().enumerate() {
        if selected {
            result.rows.push(FileApprovalRowKind::Choice(index as u8));
        }
    }
    if choice_hint_spacer_selected {
        result.rows.push(FileApprovalRowKind::ChoiceHintSpacer);
    }
    if hint_selected {
        result.rows.push(FileApprovalRowKind::Hint);
    }
    if bottom_divider_selected {
        result.rows.push(FileApprovalRowKind::BottomDivider);
    }

    result.hidden_preview_count = preview_count - selected_preview_count;
    result.hidden_preview_disclosed = disclosure_selected;
    result.complete_basename_visible =
        header_selected && result.header.action_visible && result.header.path.complete_basename_visible;
    result.all_choice_labels_visible = choice_rows == choice_count
        && (0..offered.count())
            .all(|index| file_approval_choice_label_fits(request, file_choice_kind(offered, index), width));
    result
}

fn take_row(remaining: &mut usize) -> bool {
    if *remaining == 0 {
        return false;
    }
    *remaining -= 1;
    true
}

/// Returns whether settled committed footer geometry permits an affirmative answer.
#[must_use]
pub fn file_approval_affirmative_ready<S>(shell: &S, approval: ApprovalProjection<'_, '_>) -> bool
where
    S: SettledFileApprovalShell + CommittedFooterApprovalShell,
{
    let Some(settled) = settled_file_approval(shell, approval) else {
        return false;
    };
    let Some(allocated_rows) = committed_footer_approval_rows(shell) else {
        return false;
    };
    project_file_approval_with_answers(
        &settled.file_request,
        approval.decision().button(),
        settled.cols,
        allocated_rows,
        approval.decision().offered(),
    )
    .affirmative_eligible()
}

fn file_approval_preview_line_qualifies(line: &PreviewRow<String>) -> bool {
    match line.op() {
        PreviewOp::Addition | PreviewOp::Deletion | PreviewOp::Notice => true,
        PreviewOp::Context | PreviewOp::Elision => false,
    }
}

fn preview_line_number_width(line: &PreviewRow<String>) -> usize {
    line.new_line().or_else(|| line.old_line()).map_or(0, decimal_digits)
}

fn decimal_digits(value: u32) -> usize {
    value.checked_ilog10().map_or(1, |digits| digits as usize + 1)
}

fn file_approval_action(request: &FileApprovalRequest) -> &'static str {
    if request.intent() == FileApprovalIntent::EqualityDisclosure {
        return "Check";
    }
    match request.operation() {
        MutationOperation::Write => "Write",
        MutationOperation::Edit => "Edit",
    }
}

fn file_approval_verb(request: &FileApprovalRequest) -> &'static str {
    if request.intent() == FileApprovalIntent::EqualityDisclosure {
        "Reveal"
    } else {
        "Apply"
    }
}

fn file_approval_question(request: &FileApprovalRequest) -> &'static str {
    if request.intent() == FileApprovalIntent::EqualityDisclosure {
        "Reveal that this file already matches?"
    } else {
        "Apply this change?"
    }
}

fn project_file_approval_header(request: &FileApprovalRequest, width: u16) -> FileApprovalHeaderProjection {
    let action = file_approval_action(request);
    let action_width = visible_width(action);
    let inner_width = usize::from(width).saturating_sub(FILE_APPROVAL_LEFT_INSET + FILE_APPROVAL_RIGHT_MARGIN);
    let mut result = FileApprovalHeaderProjection {
        action,
        path: FileApprovalPathProjection::default(),
        show_stats: false,
        stats_width: 0,
        action_visible: action_width <= inner_width,
    };
    if !result.action_visible || inner_width <= action_width {
        return result;
    }

    let summary = request.preview().summary();
    let stats_visible = summary.additions > 0 || summary.deletions > 0;
    let stats_width = if stats_visible {
        4 + usize_digits(summary.additions) + usize_digits(summary.deletions)
    } else {
        0
    };
    if stats_visible {
        let fixed_width = action_width + 3 + stats_width;
        if fixed_width <= inner_width {
            let path = project_file_approval_path(request.preview(), inner_width - fixed_width);
            if path.complete_basename_visible {
                result.path = path;
                result.show_stats = true;
                result.stats_width = stats_width;
                return result;
            }
        }
    }
    result.path = project_file_approval_path(request.preview(), inner_width.saturating_sub(action_width + 1));
    result
}

fn usize_digits(value: usize) -> usize {
    value.checked_ilog10().map_or(1, |digits| digits as usize + 1)
}

fn project_file_approval_path(preview: &FileChangePreview<String>, width: usize) -> FileApprovalPathProjection {
    let path = preview.path().as_str();
    if width == 0 {
        return FileApprovalPathProjection {
            start: path.len(),
            ..Default::default()
        };
    }
    if visible_width(path) <= width {
        return FileApprovalPathProjection {
            complete_basename_visible: true,
            ..Default::default()
        };
    }
    if width <= visible_width("…") {
        return FileApprovalPathProjection {
            start: path.len(),
            ..Default::default()
        };
    }
    // A path that is not terminal safe is shown as the ellipsis alone, so
    // clipping it can never print raw text.
    let Some(escaped) = Escaped::new(path) else {
        return FileApprovalPathProjection {
            start: path.len(),
            leading_ellipsis: true,
            ..Default::default()
        };
    };
    let suffix = escaped.suffix_by_width(width - visible_width("…"));
    let start = path.len() - suffix.len();
    FileApprovalPathProjection {
        start,
        leading_ellipsis: true,
        complete_basename_visible: start <= preview.path().basename_start(),
    }
}

fn file_approval_choice_label_fits(request: &FileApprovalRequest, choice_index: u8, width: u16) -> bool {
    let outer_width = usize::from(width);
    outer_width >= FILE_APPROVAL_CHOICE_PREFIX_WIDTH
        && file_approval_choice_label_width(request, choice_index) <= outer_width - FILE_APPROVAL_CHOICE_PREFIX_WIDTH
}

fn file_approval_choice_label_width(request: &FileApprovalRequest, choice_index: u8) -> usize {
    let verb_width = visible_width(file_approval_verb(request));
    match choice_index {
        0 => verb_width + " once".len(),
        1 => verb_width + " + allow ".len() + file_approval_scope_suffix_width(request.scope()),
        2 if request.intent() == FileApprovalIntent::EqualityDisclosure => "Don't reveal".len(),
        2 => "Don't apply".len(),
        _ => 0,
    }
}

fn file_approval_scope_suffix_width(scope: &FileApprovalScope) -> usize {
    match scope {
        FileApprovalScope::WorkspaceFiles => "workspace file access for this session".len(),
        FileApprovalScope::ExternalTree(root_tail) => {
            "file changes under ".len() + visible_width(root_tail) + " for this session".len()
        }
    }
}

/// Composes one row selected by [`project_file_approval`].
#[must_use]
pub fn compose_file_approval_row(
    theme: &RenderTheme,
    request: &FileApprovalRequest,
    projection: &FileApprovalProjection,
    choice_index: u8,
    amendment: Option<ApprovalProjection<'_, '_>>,
    width: u16,
    kind: FileApprovalRowKind,
) -> String {
    match kind {
        FileApprovalRowKind::TopDivider | FileApprovalRowKind::BottomDivider => compose_divider_row(theme, width),
        FileApprovalRowKind::Header => {
            compose_file_approval_header_row(theme, request, projection.header, &RequestOrigin::ActiveSession, width)
        }
        FileApprovalRowKind::HeaderPreviewSpacer
        | FileApprovalRowKind::PreviewQuestionSpacer
        | FileApprovalRowKind::ChoiceHintSpacer => String::new(),
        FileApprovalRowKind::Preview(index) => compose_file_approval_preview_row(
            theme,
            &request.preview().lines()[index],
            projection.preview_number_width,
            width,
        ),
        FileApprovalRowKind::HiddenPreview => compose_file_approval_hidden_preview_row(
            theme,
            projection.hidden_preview_count,
            projection.preview_number_width,
            width,
        ),
        FileApprovalRowKind::Question => compose_file_approval_question_row(theme, request, projection.header, width),
        FileApprovalRowKind::Choice(index) => {
            compose_file_approval_choice_row(theme, request, projection, choice_index, index, amendment, width)
        }
        FileApprovalRowKind::Hint => compose_file_approval_hint_row(theme, amendment, width),
    }
}

fn compose_file_approval_header_row(
    theme: &RenderTheme,
    request: &FileApprovalRequest,
    projection: FileApprovalHeaderProjection,
    origin: &RequestOrigin,
    width: u16,
) -> String {
    let active_title = if request.intent() == FileApprovalIntent::EqualityDisclosure {
        "Permission needed · Review file"
    } else {
        "Permission needed · Review change"
    };
    let title = approval_title(origin, active_title);
    let title_width = visible_width(&title);
    let action_width = visible_width(projection.action);
    let stats_width = usize::from(projection.show_stats) * projection.stats_width;
    let right_width = action_width + if stats_width > 0 { 3 + stats_width } else { 0 };
    let inner_width = usize::from(width).saturating_sub(FILE_APPROVAL_LEFT_INSET + FILE_APPROVAL_RIGHT_MARGIN);

    let mut row = " ".repeat(FILE_APPROVAL_LEFT_INSET.min(usize::from(width)));
    row.push_str(BOLD_STYLE);
    let title_full = append_terminal_safe_clipped(&mut row, &title, inner_width);
    row.push_str(RESET_STYLE);
    if !title_full || title_width + right_width + 1 > inner_width {
        return row;
    }
    row.extend(std::iter::repeat_n(' ', inner_width - title_width - right_width));
    row.push_str(&theme.statusline_style);
    row.push_str(projection.action);
    row.push_str(RESET_STYLE);
    if projection.show_stats {
        let summary = request.preview().summary();
        row.push_str(" · ");
        let _ = write!(
            row,
            "{}+{}{}  {}-{}{}",
            theme.diff_added_style,
            summary.additions,
            RESET_STYLE,
            theme.diff_removed_style,
            summary.deletions,
            RESET_STYLE
        );
    }
    row.push_str(RESET_STYLE);
    row
}

fn compose_file_approval_question_row(
    _theme: &RenderTheme,
    request: &FileApprovalRequest,
    projection: FileApprovalHeaderProjection,
    width: u16,
) -> String {
    let mut row = String::new();
    let mut remaining = usize::from(width);
    append_spaces_within_width(&mut row, FILE_APPROVAL_LEFT_INSET, &mut remaining);
    let path = request.preview().path().as_str();
    if projection.path.start < path.len() && remaining > 0 {
        row.push_str(BOLD_STYLE);
        if projection.path.leading_ellipsis {
            append_terminal_safe_clipped(&mut row, "…", remaining);
            remaining = remaining.saturating_sub(1);
        }
        let visible_path = &path[projection.path.start..];
        append_terminal_safe_clipped(&mut row, visible_path, remaining);
        remaining = remaining.saturating_sub(visible_width(visible_path).min(remaining));
        row.push_str(RESET_STYLE);
    }
    if remaining > 0 {
        let separator = "  ·  ";
        append_terminal_safe_clipped(&mut row, separator, remaining);
        remaining = remaining.saturating_sub(visible_width(separator).min(remaining));
    }
    append_terminal_safe_clipped(&mut row, file_approval_question(request), remaining);
    row.push_str(RESET_STYLE);
    row
}

fn compose_file_approval_preview_row(
    theme: &RenderTheme,
    line: &PreviewRow<String>,
    number_width: usize,
    width: u16,
) -> String {
    let mut row = String::new();
    let mut remaining = usize::from(width);
    append_spaces_within_width(&mut row, FILE_APPROVAL_LEFT_INSET, &mut remaining);
    match line.op() {
        PreviewOp::Elision | PreviewOp::Notice => {
            append_spaces_within_width(&mut row, number_width + 2, &mut remaining);
            row.push_str(&theme.statusline_style);
            append_terminal_safe_clipped(&mut row, line.text(), remaining);
            row.push_str(RESET_STYLE);
            return row;
        }
        PreviewOp::Addition | PreviewOp::Deletion | PreviewOp::Context => {}
    }

    let number = line.new_line().or_else(|| line.old_line()).unwrap_or(0);
    let number_text = number.to_string();
    append_spaces_within_width(
        &mut row,
        number_width.saturating_sub(visible_width(&number_text)),
        &mut remaining,
    );
    row.push_str(&theme.statusline_style);
    append_terminal_safe_clipped(&mut row, &number_text, remaining);
    row.push_str(RESET_STYLE);
    remaining = remaining.saturating_sub(visible_width(&number_text));
    append_spaces_within_width(&mut row, 1, &mut remaining);

    let (op, style): (&str, &str) = match line.op() {
        PreviewOp::Addition => ("+", &theme.diff_added_style),
        PreviewOp::Deletion => ("-", &theme.diff_removed_style),
        PreviewOp::Context => (" ", &theme.statusline_style),
        PreviewOp::Elision | PreviewOp::Notice => {
            unreachable!("elision and notice rows returned above")
        }
    };
    row.push_str(style);
    append_terminal_safe_clipped(&mut row, op, remaining);
    remaining = remaining.saturating_sub(visible_width(op));
    append_spaces_within_width(&mut row, 1, &mut remaining);
    append_terminal_safe_clipped(&mut row, line.text(), remaining);
    row.push_str(RESET_STYLE);
    row
}

fn compose_file_approval_hidden_preview_row(
    theme: &RenderTheme,
    hidden_count: usize,
    number_width: usize,
    width: u16,
) -> String {
    let noun = if hidden_count == 1 { "row" } else { "rows" };
    let text = format!("⋯ {hidden_count} preview {noun} hidden · resize to review");
    let mut row = String::new();
    let mut remaining = usize::from(width);
    append_spaces_within_width(&mut row, FILE_APPROVAL_LEFT_INSET + number_width + 2, &mut remaining);
    row.push_str(&theme.statusline_style);
    append_terminal_safe_clipped(&mut row, &text, remaining);
    row.push_str(RESET_STYLE);
    row
}

fn compose_file_approval_choice_row(
    theme: &RenderTheme,
    request: &FileApprovalRequest,
    projection: &FileApprovalProjection,
    selected_index: u8,
    row_index: u8,
    amendment: Option<ApprovalProjection<'_, '_>>,
    width: u16,
) -> String {
    compose_file_approval_choice_row_with_blocked(
        theme,
        request,
        selected_index,
        row_index,
        amendment,
        width,
        file_offered_answers(amendment).answer_at(row_index) != trogonai_harness_permissions::PromptAnswer::Deny
            && !projection.affirmative_eligible(),
    )
}

fn compose_file_approval_choice_row_with_blocked(
    theme: &RenderTheme,
    request: &FileApprovalRequest,
    selected_index: u8,
    row_index: u8,
    amendment: Option<ApprovalProjection<'_, '_>>,
    width: u16,
    blocked: bool,
) -> String {
    if row_index >= file_offered_answers(amendment).count() {
        return String::new();
    }
    let selected = row_index == selected_index;
    let mut row = String::new();
    let mut remaining = usize::from(width);
    append_spaces_within_width(&mut row, FILE_APPROVAL_LEFT_INSET, &mut remaining);
    let row_style: &str = if blocked {
        &theme.statusline_style
    } else if selected {
        &theme.tag_style
    } else {
        ""
    };
    row.push_str(row_style);
    let marker = if selected { "❯ " } else { "  " };
    append_terminal_safe_clipped(&mut row, marker, remaining);
    remaining = remaining.saturating_sub(visible_width(marker));
    if blocked {
        append_terminal_safe_clipped(&mut row, "! ", remaining);
        remaining = remaining.saturating_sub(2);
    }
    if !blocked && !selected {
        row.push_str(&theme.statusline_style);
    }
    let number = char::from(b'1'.saturating_add(row_index));
    append_terminal_safe_clipped(&mut row, &number.to_string(), remaining);
    remaining = remaining.saturating_sub(1);
    if !blocked && !selected {
        row.push_str(RESET_STYLE);
    }
    append_spaces_within_width(&mut row, 2, &mut remaining);
    let label = file_approval_choice_label(
        theme,
        request,
        file_choice_kind(file_offered_answers(amendment), row_index),
        amendment,
        remaining,
    );
    let label_width = visible_width_ignoring_ansi(&label);
    if label_width <= remaining {
        row.push_str(&label);
    } else {
        append_terminal_safe_clipped(&mut row, &label, remaining);
    }
    if blocked && selected {
        remaining = remaining.saturating_sub(label_width.min(remaining));
        append_terminal_safe_clipped(&mut row, " · resize to review", remaining);
    }
    if !row_style.is_empty() || !selected {
        row.push_str(RESET_STYLE);
    }
    row
}

fn file_approval_choice_label(
    theme: &RenderTheme,
    request: &FileApprovalRequest,
    choice_index: u8,
    amendment: Option<ApprovalProjection<'_, '_>>,
    max_width: usize,
) -> String {
    if let Some(approval) = amendment
        && AmendedChoice::for_button(choice_index)
            .is_some_and(|choice| approval.decision().amendment().active_choice() == Some(choice))
    {
        return file_approval_amendment_label(theme, request, choice_index, approval, max_width);
    }
    match choice_index {
        0 => format!("{} once", file_approval_verb(request)),
        1 => match request.scope() {
            FileApprovalScope::WorkspaceFiles => format!(
                "{} + allow workspace file access for this session",
                file_approval_verb(request)
            ),
            FileApprovalScope::ExternalTree(root_tail) => format!(
                "{} + allow file changes under {root_tail} for this session",
                file_approval_verb(request)
            ),
        },
        2 if request.intent() == FileApprovalIntent::EqualityDisclosure => "Don't reveal".to_owned(),
        2 => "Don't apply".to_owned(),
        _ => String::new(),
    }
}

fn file_approval_amendment_label(
    theme: &RenderTheme,
    request: &FileApprovalRequest,
    choice_index: u8,
    approval: ApprovalProjection<'_, '_>,
    max_width: usize,
) -> String {
    let Some(choice) = AmendedChoice::for_button(choice_index) else {
        return String::new();
    };
    let draft = approval.note_for(choice);
    let cursor = approval.cursor_for(choice);
    let mut output = match choice_index {
        0 => format!("{} once, ", file_approval_verb(request)),
        2 => format!("{}, ", file_approval_denial_label(request)),
        _ => return String::new(),
    };
    if draft.is_empty() {
        let placeholder = if choice_index == 0 {
            "and tell trogonai what to do next"
        } else {
            "and tell trogonai what to do differently"
        };
        write_approval_placeholder(&mut output, theme, placeholder);
    } else {
        let remaining = max_width.saturating_sub(visible_width_ignoring_ansi(&output));
        write_approval_draft(&mut output, theme, draft, cursor, remaining);
    }
    output
}

fn file_approval_denial_label(request: &FileApprovalRequest) -> &'static str {
    if request.intent() == FileApprovalIntent::EqualityDisclosure {
        "Don't reveal"
    } else {
        "Don't apply"
    }
}

fn compose_file_approval_hint_row(
    theme: &RenderTheme,
    amendment: Option<ApprovalProjection<'_, '_>>,
    width: u16,
) -> String {
    let hint = widest_fitting(
        file_approval_hint_variants_for(amendment, false),
        usize::from(width).saturating_sub(FILE_APPROVAL_LEFT_INSET),
    )
    .unwrap_or(FILE_APPROVAL_HINT_MINIMAL);
    compose_file_approval_hint_row_with_text(
        theme,
        width,
        &file_approval_hint_for(file_offered_answers(amendment), hint),
    )
}

fn file_offered_answers(approval: Option<ApprovalProjection<'_, '_>>) -> OfferedAnswers {
    approval.map_or(OfferedAnswers::Every, |approval| approval.decision().offered())
}

fn file_choice_kind(offered: OfferedAnswers, index: u8) -> u8 {
    if offered == OfferedAnswers::WithoutRemembering && index == 1 {
        2
    } else {
        index
    }
}

fn file_approval_hint_for(offered: OfferedAnswers, hint: &str) -> String {
    if offered == OfferedAnswers::WithoutRemembering {
        hint.replace("1–3", "1–2")
    } else {
        hint.to_owned()
    }
}

fn file_approval_hint_variants_for(
    approval: Option<ApprovalProjection<'_, '_>>,
    document_scrollable: bool,
) -> &'static [&'static str] {
    let can_amend = approval.is_some_and(|prompt| prompt.can_amend_selected());
    match (document_scrollable, can_amend) {
        (true, true) => &FILE_APPROVAL_SCREEN_HINT_VARIANTS,
        (true, false) => &FILE_APPROVAL_NAVIGATION_SCREEN_HINT_VARIANTS,
        (false, true) => &FILE_APPROVAL_HINT_VARIANTS,
        (false, false) => &FILE_APPROVAL_NAVIGATION_HINT_VARIANTS,
    }
}

fn compose_file_approval_hint_row_with_text(theme: &RenderTheme, width: u16, hint: &str) -> String {
    let mut row = String::new();
    let mut remaining = usize::from(width);
    append_spaces_within_width(&mut row, FILE_APPROVAL_LEFT_INSET, &mut remaining);
    row.push_str(&theme.statusline_style);
    append_terminal_safe_clipped(&mut row, hint, remaining);
    row.push_str(RESET_STYLE);
    row
}

fn append_terminal_safe_clipped(out: &mut String, text: &str, width: usize) -> bool {
    if visible_width_ignoring_ansi(text) <= width {
        out.push_str(text);
        return true;
    }
    if width == 0 {
        return false;
    }
    if width <= visible_width("…") {
        out.push('…');
        return false;
    }
    let mut clipped = String::new();
    append_clipped(
        &mut clipped,
        text,
        u16::try_from(width - visible_width("…")).unwrap_or(u16::MAX),
    );
    out.push_str(&clipped);
    out.push('…');
    false
}

fn append_spaces_within_width(out: &mut String, count: usize, remaining: &mut usize) {
    let take = count.min(*remaining);
    out.extend(std::iter::repeat_n(' ', take));
    *remaining -= take;
}

/// Composes one row of a generic approval panel.
#[must_use]
pub fn compose_approval_panel_row(
    theme: &RenderTheme,
    approval: ApprovalProjection<'_, '_>,
    width: u16,
    row_index: u16,
    row_count: u16,
) -> String {
    if let Some(choice) = approval_choice_index_for_panel_row(row_index, row_count)
        && let Some(amended) = AmendedChoice::for_button(choice)
        && approval.decision().amendment().active_choice() == Some(amended)
    {
        return compose_approval_amendment_panel_row(theme, approval, choice, amended, width);
    }

    let request = approval.request();
    let label = TerminalSafe::encode(request.label().as_bytes(), usize::MAX);
    if row_index == 0 {
        return compose_approval_header_row(theme, request, label.as_str(), width);
    }
    if approval_action_row_index(row_index, row_count) {
        let preview = request
            .tool_arguments_preview()
            .map(|raw| TerminalSafe::encode(raw.as_bytes(), usize::MAX));
        let action =
            approval_action_line_for_display(label.as_str(), preview.as_ref().map(TerminalSafe::as_str), width);
        let mut row = String::new();
        if preview.is_some() {
            append_single_line_ellipsized(&mut row, &action, usize::from(width));
        } else {
            append_clipped(&mut row, &action, width);
        }
        row.push_str(RESET_STYLE);
        return row;
    }
    let line = build_approval_panel_line(theme, approval, label.as_str(), row_index, row_count, width);
    let mut row = String::new();
    append_clipped(&mut row, &line, width);
    row.push_str(RESET_STYLE);
    row
}

fn approval_action_row_index(row_index: u16, row_count: u16) -> bool {
    if row_count >= APPROVAL_PANEL_ROWS_SPACIOUS {
        row_index == 4
    } else {
        row_index == 3
    }
}

fn build_approval_panel_line(
    theme: &RenderTheme,
    approval: ApprovalProjection<'_, '_>,
    label: &str,
    row_index: u16,
    row_count: u16,
    width: u16,
) -> String {
    let request = approval.request();
    let target = approval_target(label);
    let dynamic_mcp = request.tool_arguments_preview().is_some();
    if row_count >= APPROVAL_PANEL_ROWS_SPACIOUS {
        match row_index {
            0 => "  Permission needed · Choose one".to_owned(),
            1 | 5 | 9 => String::new(),
            2 => format!("  {BOLD_STYLE}{}{RESET_STYLE}", approval_question(label, dynamic_mcp)),
            3 => approval_reason_line(theme, label, target, request.explanation(), dynamic_mcp),
            4 => approval_action_line(label, target),
            6..=8 => {
                let choice = (row_index - 6) as u8;
                approval_choice_line(
                    theme,
                    approval.decision().button() == choice,
                    &approval_choice_label(approval, choice),
                )
            }
            10 => format!(
                "  {}{}{RESET_STYLE}",
                theme.dim_style,
                approval_hint(approval, width.saturating_sub(2))
            ),
            _ => String::new(),
        }
    } else {
        match row_index {
            0 => "  Permission needed · Choose one".to_owned(),
            1 => format!("  {BOLD_STYLE}{}{RESET_STYLE}", approval_question(label, dynamic_mcp)),
            2 => approval_reason_line(theme, label, target, request.explanation(), dynamic_mcp),
            3 => approval_action_line(label, target),
            4..=6 => {
                let choice = (row_index - 4) as u8;
                approval_choice_line(
                    theme,
                    approval.decision().button() == choice,
                    &approval_choice_label(approval, choice),
                )
            }
            7 => format!(
                "  {}{}{RESET_STYLE}",
                theme.dim_style,
                approval_hint(approval, width.saturating_sub(2))
            ),
            _ => String::new(),
        }
    }
}

fn approval_choice_index_for_panel_row(row_index: u16, row_count: u16) -> Option<u8> {
    if row_count >= APPROVAL_PANEL_ROWS_SPACIOUS {
        if (6..=8).contains(&row_index) {
            Some((row_index - 6) as u8)
        } else {
            None
        }
    } else if (4..=6).contains(&row_index) {
        Some((row_index - 4) as u8)
    } else {
        None
    }
}

fn compose_approval_amendment_panel_row(
    theme: &RenderTheme,
    approval: ApprovalProjection<'_, '_>,
    choice: u8,
    amended: AmendedChoice,
    width: u16,
) -> String {
    let mut raw = String::from("  ❯ ");
    raw.push_str(&theme.tag_style);
    let prefix = approval_choice_prefix(choice);
    raw.push_str(prefix);
    let draft = approval.note_for(amended);
    if draft.is_empty() {
        write_approval_placeholder(&mut raw, theme, approval_amendment_placeholder(choice));
    } else {
        write_approval_draft(
            &mut raw,
            theme,
            draft,
            approval.cursor_for(amended),
            usize::from(width).saturating_sub(visible_width("  ❯ ") + visible_width(prefix)),
        );
    }
    raw.push_str(RESET_STYLE);
    let mut row = String::new();
    append_clipped(&mut row, &raw, width);
    row.push_str(RESET_STYLE);
    row
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ApprovalDraftWindow<'a> {
    before: &'a str,
    cursor_unit: &'a str,
    after: &'a str,
    cursor_visible: bool,
}

fn approval_draft_window(draft: &str, cursor: usize, max_width: usize) -> ApprovalDraftWindow<'_> {
    let safe_cursor = trogonai_harness_text::boundary::backward_boundary(draft, cursor.min(draft.len()));
    if max_width == 0 {
        return ApprovalDraftWindow {
            before: &draft[safe_cursor..safe_cursor],
            cursor_unit: &draft[safe_cursor..safe_cursor],
            after: &draft[safe_cursor..safe_cursor],
            cursor_visible: false,
        };
    }
    let unit = display_unit_at(draft, safe_cursor);
    let show_cursor_unit = unit.byte_len() > 0 && unit.cell_width() > 0 && unit.cell_width() <= max_width;
    let cursor_width = if show_cursor_unit { unit.cell_width() } else { 1 };
    let cursor_end = if show_cursor_unit {
        safe_cursor + unit.byte_len()
    } else {
        safe_cursor
    };

    let mut before_start = 0;
    let mut before_width = visible_width(&draft[..safe_cursor]);
    while before_start < safe_cursor && before_width + cursor_width > max_width {
        let leading = display_unit_at(draft, before_start);
        before_width = before_width.saturating_sub(leading.cell_width());
        before_start += leading.byte_len();
    }
    let after_width = max_width.saturating_sub(before_width + cursor_width);
    ApprovalDraftWindow {
        before: &draft[before_start..safe_cursor],
        cursor_unit: if show_cursor_unit {
            &draft[safe_cursor..cursor_end]
        } else {
            &draft[safe_cursor..safe_cursor]
        },
        after: prefix_by_width(&draft[cursor_end..], after_width),
        cursor_visible: true,
    }
}

fn write_approval_draft(output: &mut String, theme: &RenderTheme, draft: &str, cursor: usize, max_width: usize) {
    let window = approval_draft_window(draft, cursor, max_width);
    if !window.cursor_visible {
        return;
    }
    output.push_str(window.before);
    output.push_str("\x1b[7m");
    output.push_str(if window.cursor_unit.is_empty() {
        " "
    } else {
        window.cursor_unit
    });
    output.push_str(RESET_STYLE);
    if !window.after.is_empty() {
        output.push_str(&theme.tag_style);
        output.push_str(window.after);
    }
}

fn write_approval_placeholder(output: &mut String, theme: &RenderTheme, placeholder: &str) {
    let mut chars = placeholder.chars();
    let Some(first) = chars.next() else {
        return;
    };
    output.push_str(RESET_STYLE);
    output.push_str(&theme.statusline_style);
    output.push_str("\x1b[7m");
    output.push(first);
    output.push_str(RESET_STYLE);
    let remainder = chars.as_str();
    if !remainder.is_empty() {
        output.push_str(&theme.statusline_style);
        output.push_str(remainder);
    }
}

fn approval_choice_label(approval: ApprovalProjection<'_, '_>, choice: u8) -> String {
    let request = approval.request();
    if request.confirmation_only() {
        return match choice {
            0 => "1. Confirm".to_owned(),
            1 => "2. Cancel".to_owned(),
            _ => String::new(),
        };
    }
    if AmendedChoice::for_button(choice)
        .is_some_and(|amended| approval.decision().amendment().active_choice() == Some(amended))
    {
        return approval_amendment_label(choice).to_owned();
    }
    if request.tool_arguments_preview().is_some() {
        return match choice {
            0 => "1. Allow once".to_owned(),
            1 => approval_always_choice(approval, request.label()).to_owned(),
            2 => "3. Deny".to_owned(),
            _ => String::new(),
        };
    }
    match choice {
        0 => APPROVAL_ONCE_LABEL.to_owned(),
        1 => approval_always_choice(approval, request.label()).to_owned(),
        2 => APPROVAL_DENY_LABEL.to_owned(),
        _ => String::new(),
    }
}

fn approval_amendment_label(choice: u8) -> &'static str {
    match choice {
        0 => "1. Yes, and tell trogonai what to do next",
        2 => "3. No, and tell trogonai what to do differently",
        _ => "",
    }
}

fn approval_amendment_placeholder(choice: u8) -> &'static str {
    match choice {
        0 => "and tell trogonai what to do next",
        2 => "and tell trogonai what to do differently",
        _ => "",
    }
}

fn approval_choice_prefix(choice: u8) -> &'static str {
    match choice {
        0 => "1. Yes, ",
        2 => "3. No, ",
        _ => "",
    }
}

fn approval_hint(approval: ApprovalProjection<'_, '_>, width: u16) -> &'static str {
    if approval.request().confirmation_only() {
        const CONFIRMATION_VARIANTS: [&str; 2] = [
            "1–2 choose    enter confirm    esc cancel",
            "enter confirm    esc cancel",
        ];
        return widest_fitting(&CONFIRMATION_VARIANTS, usize::from(width)).unwrap_or(CONFIRMATION_VARIANTS[1]);
    }
    let variants = if approval.can_amend_selected() {
        &APPROVAL_AMENDMENT_HINT_VARIANTS
    } else {
        &APPROVAL_HINT_VARIANTS
    };
    widest_fitting(variants, usize::from(width)).unwrap_or(APPROVAL_HINT)
}

/// Composes the standalone inline approval hint row.
#[must_use]
pub fn compose_inline_approval_hint_row(
    theme: &RenderTheme,
    approval: ApprovalProjection<'_, '_>,
    width: u16,
) -> String {
    let mut row = String::new();
    row.push_str(&theme.dim_style);
    append_clipped(&mut row, approval_hint(approval, width), width);
    row.push_str(RESET_STYLE);
    row
}

fn approval_choice_line(theme: &RenderTheme, selected: bool, label: &str) -> String {
    let marker = if selected { "❯ " } else { "  " };
    let style: &str = if selected { &theme.tag_style } else { "" };
    let suffix = if selected { RESET_STYLE } else { "" };
    format!("  {marker}{style}{label}{suffix}")
}

fn compose_approval_header_row(theme: &RenderTheme, request: &PermissionRequest, label: &str, width: u16) -> String {
    let title = approval_title(request.origin(), "Permission needed · Choose one");
    let kind = approval_kind(label, request.tool_arguments_preview().is_some());
    let inner_width = usize::from(width).saturating_sub(4);
    let title_width = visible_width(&title);
    let kind_width = visible_width(kind);
    let mut row = " ".repeat(2.min(usize::from(width)));
    row.push_str(BOLD_STYLE);
    append_terminal_safe_clipped(&mut row, &title, inner_width);
    row.push_str(RESET_STYLE);
    if title_width + kind_width + 1 > inner_width {
        return row;
    }
    row.extend(std::iter::repeat_n(' ', inner_width - title_width - kind_width));
    row.push_str(&theme.statusline_style);
    row.push_str(kind);
    row.push_str(RESET_STYLE);
    row
}

fn approval_title(origin: &RequestOrigin, active_title: &str) -> String {
    match origin {
        RequestOrigin::ActiveSession => active_title.to_owned(),
        RequestOrigin::Subagent(child_name) => format!(
            "Subagent {} needs permission",
            TerminalSafe::encode(child_name.as_bytes(), usize::MAX).as_str()
        ),
    }
}

fn approval_kind(label: &str, dynamic_mcp: bool) -> &'static str {
    if label.starts_with("Remember ") || label.starts_with("Revoke saved-session") {
        "Permission rule"
    } else if dynamic_mcp {
        "MCP tool"
    } else if label.starts_with("shell.run ") {
        "Command"
    } else if label.starts_with("write_file ") {
        "Write file"
    } else if label.starts_with("edit_file ") {
        "Edit file"
    } else if label.starts_with("delete_file ") {
        "Delete file"
    } else if label.starts_with("rename_file ") {
        "Rename file"
    } else if label.starts_with("copy_file ") {
        "Copy file"
    } else if label.starts_with("create_folder ") {
        "Create folder"
    } else if label.starts_with("task ") {
        "Subagent"
    } else if label.starts_with("skill ") {
        "Skill"
    } else {
        "Tool"
    }
}

fn approval_question(label: &str, dynamic_mcp: bool) -> &'static str {
    if label == "Remember allow for this saved session" {
        "Remember allow for this saved session?"
    } else if label == "Remember deny for this saved session" {
        "Remember deny for this saved session?"
    } else if label == "Revoke saved-session permission rule" {
        "Revoke this saved-session permission rule?"
    } else if dynamic_mcp {
        "Allow this MCP tool call?"
    } else if label.starts_with("shell.run ") {
        "Would you like to run the following command?"
    } else if label.starts_with("write_file ") {
        "Would you like to create or update this file?"
    } else if label.starts_with("edit_file ") {
        "Would you like to edit this file?"
    } else if label.starts_with("delete_file ") {
        "Would you like to delete this file?"
    } else if label.starts_with("rename_file ") {
        "Would you like to rename this file?"
    } else if label.starts_with("copy_file ") {
        "Would you like to copy this file?"
    } else if label.starts_with("create_folder ") {
        "Would you like to create this folder?"
    } else if label.starts_with("task ") {
        "Would you like to start this subagent task?"
    } else if label.starts_with("skill ") {
        "Would you like to run this skill?"
    } else {
        "Would you like to allow this action?"
    }
}

fn approval_target(label: &str) -> &str {
    const PREFIXES: [&str; 9] = [
        "shell.run ",
        "write_file ",
        "edit_file ",
        "delete_file ",
        "rename_file ",
        "copy_file ",
        "create_folder ",
        "task ",
        "skill ",
    ];
    PREFIXES
        .iter()
        .find_map(|prefix| label.strip_prefix(prefix))
        .unwrap_or(label)
}

fn approval_reason_line(
    theme: &RenderTheme,
    label: &str,
    target: &str,
    explanation: Option<&str>,
    dynamic_mcp: bool,
) -> String {
    if let Some(text) = explanation {
        return format!("  {}{text}{RESET_STYLE}", theme.dim_style);
    }
    if let Some(annotation) = approval_annotation(target) {
        return format!("  {}Reason:{RESET_STYLE} {annotation}", theme.dim_style);
    }
    if dynamic_mcp {
        return format!(
            "  {}Reason:{RESET_STYLE} This MCP tool needs approval before trogonai can send the request.",
            theme.dim_style
        );
    }
    if label.starts_with("shell.run ") {
        return first_url_host(target).map_or_else(String::new, |host| {
            format!(
                "  {}Reason:{RESET_STYLE} This command may make a network request to {host}.",
                theme.dim_style
            )
        });
    }
    if [
        "write_file ",
        "edit_file ",
        "delete_file ",
        "rename_file ",
        "copy_file ",
        "create_folder ",
    ]
    .iter()
    .any(|prefix| label.starts_with(prefix))
    {
        return format!(
            "  {}Reason:{RESET_STYLE} This action changes files in your workspace.",
            theme.dim_style
        );
    }
    format!(
        "  {}Reason:{RESET_STYLE} This action needs approval before trogonai can continue.",
        theme.dim_style
    )
}

fn approval_action_line(label: &str, target: &str) -> String {
    let clean_target = approval_action_target(target);
    if label.starts_with("shell.run ") {
        format!("  $ {clean_target}")
    } else {
        format!("  {clean_target}")
    }
}

fn approval_action_line_for_display(label: &str, tool_arguments_preview: Option<&str>, width: u16) -> String {
    let target = approval_action_target(approval_target(label));
    if label.starts_with("shell.run ") {
        return format!("  $ {target}");
    }
    if let Some(preview) = tool_arguments_preview {
        let verbose_prefix_bytes = 2 + target.len() + " · Arguments for this request: ".len();
        if usize::from(width) < verbose_prefix_bytes + 16 {
            format!("  {target} · {preview}")
        } else {
            format!("  {target} · Arguments for this request: {preview}")
        }
    } else {
        format!("  {target}")
    }
}

/// Extracts the command target from a terminal approval label.
#[must_use]
pub fn command_target(label: &str) -> Option<&str> {
    label
        .starts_with("shell.run ")
        .then(|| approval_action_target(approval_target(label)))
}

/// The command a person is shown for a command approval, with what the
/// repository's git config would also make it run under it.
///
/// The git lines go below the command, after a blank line and a heading, so
/// that they read as notes about the command rather than as part of it: only
/// the command's first row is drawn after `$`. The lines arrive masked and
/// escaped from the request. `None` when the approval is not about a command.
#[must_use]
pub fn approval_command_display(request: &PermissionRequest) -> Option<String> {
    let command = command_target_for_approval(request.label(), request.command())?;
    Some(match request.repository_git_programs_text() {
        Some(programs) => format!("{command}\n\n{programs}"),
        None => command.to_owned(),
    })
}

/// Returns the complete command when supplied, otherwise the label target.
#[must_use]
pub fn command_target_for_approval<'a>(label: &'a str, command: Option<&'a str>) -> Option<&'a str> {
    command.or_else(|| command_target(label))
}

fn approval_always_choice(approval: ApprovalProjection<'_, '_>, label: &str) -> &'static str {
    if approval.request().tool_arguments_preview().is_some() {
        "2. Allow this MCP tool for this session"
    } else if label.starts_with("shell.run ") {
        "2. Yes, and don't ask again for this exact command"
    } else {
        "2. Yes, and don't ask again for this request"
    }
}

fn approval_action_target(target: &str) -> &str {
    approval_annotation_start(target)
        .map(|start| target[..start].trim_end_matches(' '))
        .unwrap_or(target)
}

fn approval_annotation(target: &str) -> Option<&str> {
    let annotation = &target[approval_annotation_start(target)?..];
    for prefix in [" (risk: ", " (network: "] {
        if let Some(body) = annotation.strip_prefix(prefix) {
            return Some(body.strip_suffix(')').unwrap_or(body));
        }
    }
    None
}

fn approval_annotation_start(target: &str) -> Option<usize> {
    [" (risk: ", " (network: "]
        .iter()
        .filter_map(|marker| target.find(marker))
        .min()
}

fn first_url_host(text: &str) -> Option<&str> {
    for scheme in ["https://", "http://"] {
        if let Some(index) = text.find(scheme) {
            let mut host = &text[index + scheme.len()..];
            host = host.trim_start_matches('/');
            let end = host
                .find(['/', ':', '?', '#', ' ', '\t', '\n', '\r', '\'', '"', '`'])
                .unwrap_or(host.len());
            if end > 0 {
                return Some(&host[..end]);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests;
