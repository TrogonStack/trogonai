//! Full-screen command and file approval presentation.
//!
//! The screen is a tail-anchored document made from transcript rows, a complete file review,
//! and approval chrome. Scrolling moves toward older rows.

use std::io::Write as _;

use crate::constants::{
    COMMAND_REVIEW_AMENDMENT_HINTS, COMMAND_REVIEW_NAVIGATION_HINTS, COMMAND_SCREEN_SPACED_CONTROLS_MIN_ROWS,
    COMPACT_FILE_APPROVAL_CHROME_ROWS, DOCUMENT_SCROLL_WHEEL_ROWS, DOTTED_DIVIDER_GLYPH, FILE_SCREEN_MIN_ROWS,
    FILE_SCREEN_SPACED_CONTROLS_MIN_ROWS, PROGRESSIVE_REVIEW_ROW_THRESHOLD, PROGRESSIVE_TRANSCRIPT_BYTE_THRESHOLD,
    PROGRESSIVE_TRANSCRIPT_ENTRY_THRESHOLD, REVIEW_LINE_NUMBER_MIN_WIDTH, SOLID_DIVIDER_GLYPH,
    SPACED_FILE_APPROVAL_CHROME_ROWS, TRANSCRIPT_LAYOUT_CHECKPOINT_LINES, TRANSCRIPT_REVIEW_SEPARATOR_ROWS,
};
use crate::file_approval_chrome_row::FileApprovalChromeRow;
use thiserror::Error;
use trogonai_harness_input::MouseWheel;
use trogonai_harness_permissions::approval_prompt::Projection as ApprovalProjection;
use trogonai_harness_permissions::request::{FileApprovalRequest, PermissionRequest, RequestOrigin};
use trogonai_harness_render::facade::{RESET_STYLE, RenderTheme};
use trogonai_harness_render::footer_approval_readiness::{
    SettledFileApprovalShell, screen_commit_supports_affirmative, settled_file_approval,
};
use trogonai_harness_render::footer_approval_ui::{
    CommandSegmentIterator, FileApprovalScreenRowInput, FileApprovalScreenRowKind, command_target_for_approval,
    compose_approval_panel_row, compose_file_approval_screen_row, project_command_text,
};
use trogonai_harness_render::footer_surface_frame::command_approval_fits_inline;
use trogonai_harness_render::interaction_state::{APPROVAL_PANEL_ROWS_COMPACT, ApprovalScreenState};
use trogonai_harness_render::transcript_blocks::{
    Styles, TranscriptEntry, render_entries_to_bytes, skip_visual_rows_in_line, visual_rows_for_line,
};
use trogonai_harness_render::transcript_painter::{TranscriptDocumentControlCursor, TranscriptPainterError};
use trogonai_harness_text::terminal::TerminalSafe;
use trogonai_harness_text::width::{prefix_by_width, visible_width, widest_fitting};
use trogonai_harness_text::{FileChangePreview, FileReview, PreviewOp, PreviewRow, ReviewRow};
use trogonai_harness_types::Layout;

/// Result of painting an approval screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Paint {
    /// Terminal control bytes for the frame.
    pub bytes: Vec<u8>,
    /// Whether the file identity was completely visible.
    pub file_identity_visible: bool,
    /// Whether every decision control was completely visible.
    pub all_decision_controls_visible: bool,
    /// Whether changed content or its notice was visible.
    pub changed_or_notice_visible: bool,
    /// Whether the document has rows outside the viewport.
    pub document_scrollable: bool,
    /// Whether a later frame must hydrate the complete file projection.
    pub needs_full_file_projection: bool,
}

/// Inputs consumed while painting one approval frame.
pub struct PaintInput<'a, 'p, 'r> {
    /// Approval question and current decision.
    pub approval: ApprovalProjection<'p, 'r>,
    /// Interaction state retained between frames.
    pub screen_state: &'a mut ApprovalScreenState,
    /// Transcript entries preceding a file review.
    pub entries: &'a [TranscriptEntry],
    /// Styles used to render transcript entries.
    pub transcript_styles: Styles<'a>,
    /// Current terminal geometry.
    pub layout: Layout,
    /// Whether the alternate display must be cleared before painting.
    pub clear_display: bool,
}

/// Why an approval screen could not be painted.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum ApprovalScreenError {
    /// A file approval from the active session has no complete review.
    #[error("the active file approval has no review")]
    MissingFileReview,
    /// The request does not contain a command target.
    #[error("the command approval has no command")]
    MissingCommandApprovalRequest,
    /// The terminal has no drawable rows or columns.
    #[error("the approval screen layout is empty")]
    InvalidApprovalScreenLayout,
    /// A command or review display unit cannot fit in the available width.
    #[error("approval content does not fit in the available width")]
    ContentDoesNotFit,
    /// Transcript control state could not be reconstructed at a viewport edge.
    #[error(transparent)]
    Transcript(#[from] TranscriptPainterError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ReviewPaintResult {
    changed_or_notice_visible: bool,
    painted_rows: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileDocumentWindow {
    start: usize,
    end: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TranscriptLayoutCheckpoint {
    byte_start: usize,
    visual_start: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TranscriptDocumentLayout {
    checkpoints: Vec<TranscriptLayoutCheckpoint>,
    total_rows: usize,
}

impl TranscriptDocumentLayout {
    fn new(bytes: &[u8], width: u16) -> Self {
        let physical_lines = bytes.iter().filter(|byte| **byte == b'\n').count()
            + usize::from(!bytes.is_empty() && !bytes.ends_with(b"\n"));
        let mut checkpoints = Vec::with_capacity(
            physical_lines.saturating_add(TRANSCRIPT_LAYOUT_CHECKPOINT_LINES - 1) / TRANSCRIPT_LAYOUT_CHECKPOINT_LINES,
        );
        let mut line_start = 0;
        let mut visual_start = 0;
        let mut line_index = 0;
        while line_start < bytes.len() {
            if line_index % TRANSCRIPT_LAYOUT_CHECKPOINT_LINES == 0 {
                checkpoints.push(TranscriptLayoutCheckpoint {
                    byte_start: line_start,
                    visual_start,
                });
            }
            let relative_newline = bytes[line_start..].iter().position(|byte| *byte == b'\n');
            let line_end = relative_newline.map_or(bytes.len(), |offset| line_start + offset);
            visual_start =
                visual_start.saturating_add(usize::from(visual_rows_for_line(&bytes[line_start..line_end], width)));
            line_index += 1;
            let Some(_) = relative_newline else {
                break;
            };
            line_start = line_end + 1;
        }
        Self {
            checkpoints,
            total_rows: visual_start,
        }
    }

    fn checkpoint_for_visual_row(&self, visual_row: usize) -> usize {
        self.checkpoints
            .partition_point(|checkpoint| checkpoint.visual_start <= visual_row)
            .saturating_sub(1)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileDocumentLayout {
    transcript_rows: usize,
    review_start: usize,
    chrome_start: usize,
    document_rows: usize,
    start_row: u16,
    visible_rows: u16,
    width: u16,
}

impl FileDocumentLayout {
    const fn max_scroll_rows(self) -> usize {
        self.document_rows.saturating_sub(self.visible_rows as usize)
    }

    fn visible_window(self, scroll_rows: usize) -> FileDocumentWindow {
        let tail_start = self.document_rows.saturating_sub(self.visible_rows as usize);
        let start = tail_start.saturating_sub(scroll_rows);
        FileDocumentWindow {
            start,
            end: self.document_rows.min(start.saturating_add(self.visible_rows as usize)),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct FileScreenLayout {
    document_start_row: u16,
    document_rows: u16,
    chrome_rows: &'static [FileApprovalChromeRow],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CommandScreenLayout {
    divider_row: Option<u16>,
    header_row: Option<u16>,
    question_row: Option<u16>,
    reason_row: Option<u16>,
    command_start_row: u16,
    command_rows: u16,
    choice_start_row: u16,
    choice_count: u16,
    footer_divider_row: Option<u16>,
    hint_row: Option<u16>,
}

/// How a file approval should source its transcript document.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranscriptDocumentPlan {
    /// Command approvals and undersized layouts do not use a transcript document.
    None,
    /// The first frame should paint progressively.
    Progressive(bool),
    /// The transcript should be projected before painting.
    Projected,
}

/// Chooses how a file approval should hydrate its transcript document.
///
/// # Errors
///
/// Returns [`ApprovalScreenError::MissingFileReview`] when an active-session file
/// approval has no complete review.
pub fn transcript_document_plan(
    approval: ApprovalProjection<'_, '_>,
    screen_state: &ApprovalScreenState,
    entries: &[TranscriptEntry],
    layout: Layout,
) -> Result<TranscriptDocumentPlan, ApprovalScreenError> {
    if approval.request().file().is_none() || layout.rows() < FILE_SCREEN_MIN_ROWS {
        return Ok(TranscriptDocumentPlan::None);
    }
    let review = file_review_source(approval)?;
    if !screen_state.file_document_hydrated
        && screen_state.document_scroll_rows == 0
        && file_document_needs_progressive_first_frame(entries, review)
    {
        return Ok(TranscriptDocumentPlan::Progressive(!entries.is_empty()));
    }
    Ok(TranscriptDocumentPlan::Projected)
}

/// Returns whether this approval needs the alternate full-screen surface.
#[must_use]
pub fn needs_screen(request: &PermissionRequest, layout: Layout, queued_rows: usize) -> bool {
    if request.file().is_some() {
        return true;
    }
    let Some(command) = approval_command(request) else {
        return false;
    };
    !command_approval_fits_inline(request.label(), Some(command), layout, queued_rows)
}

/// Paints one complete alternate-screen approval frame.
pub fn paint(theme: &RenderTheme, input: PaintInput<'_, '_, '_>) -> Result<Paint, ApprovalScreenError> {
    if input.approval.request().file().is_some() {
        paint_file_approval(theme, input)
    } else {
        paint_command_approval(theme, input)
    }
}

fn paint_file_approval(theme: &RenderTheme, input: PaintInput<'_, '_, '_>) -> Result<Paint, ApprovalScreenError> {
    let PaintInput {
        approval,
        screen_state,
        entries,
        transcript_styles,
        layout,
        clear_display,
    } = input;
    let request = approval.request();
    let file_request = request.file().expect("file approval dispatch checked the request");
    validate_layout(layout)?;

    let mut out = Vec::new();
    out.extend_from_slice(b"\x1b[?25l\x1b[H");
    if clear_display || layout.rows() < FILE_SCREEN_MIN_ROWS {
        out.extend_from_slice(b"\x1b[2J");
    }
    if layout.rows() < FILE_SCREEN_MIN_ROWS {
        paint_compact_file_approval(&mut out, theme, approval, file_request, layout.rows(), layout.cols());
        return Ok(Paint {
            bytes: out,
            file_identity_visible: false,
            all_decision_controls_visible: false,
            changed_or_notice_visible: false,
            document_scrollable: false,
            needs_full_file_projection: false,
        });
    }

    let source = file_review_source(approval)?;
    let screen_layout = file_screen_layout(layout.rows());
    let progressive_present = match transcript_document_plan(approval, screen_state, entries, layout)? {
        TranscriptDocumentPlan::Progressive(present) => Some(present),
        _ => None,
    };
    let result = if let Some(present) = progressive_present {
        write_progressive_file_document_rows(
            &mut out,
            theme,
            present,
            source,
            file_request,
            approval,
            screen_state.changed_or_notice_observed,
            screen_layout,
            layout.cols(),
        )?
    } else {
        let transcript = render_entries_to_bytes(entries, layout.cols(), transcript_styles);
        let transcript_layout = TranscriptDocumentLayout::new(&transcript, layout.cols());
        let document_layout = file_document_layout(
            transcript_layout.total_rows,
            source,
            screen_layout.chrome_rows.len(),
            screen_layout.document_start_row,
            screen_layout.document_rows,
            layout.cols(),
        )?;
        screen_state.clamp_document_scroll(document_layout.max_scroll_rows());
        write_document_rows(
            &mut out,
            theme,
            &transcript,
            &transcript_layout,
            source,
            file_request,
            approval,
            screen_state.changed_or_notice_observed,
            screen_layout.chrome_rows,
            screen_state.document_scroll_rows,
            document_layout,
        )?
    };
    if progressive_present.is_some() {
        screen_state.mark_file_document_hydrated();
    } else {
        screen_state.clamp_document_scroll(result.max_scroll_rows);
    }
    Ok(Paint {
        bytes: out,
        file_identity_visible: result.file_identity_visible,
        all_decision_controls_visible: result.all_decision_controls_visible,
        changed_or_notice_visible: result.changed_or_notice_visible,
        document_scrollable: result.max_scroll_rows > 0,
        needs_full_file_projection: progressive_present.is_some(),
    })
}

fn paint_command_approval(theme: &RenderTheme, input: PaintInput<'_, '_, '_>) -> Result<Paint, ApprovalScreenError> {
    validate_layout(input.layout)?;
    let command =
        approval_command(input.approval.request()).ok_or(ApprovalScreenError::MissingCommandApprovalRequest)?;
    let encoded = project_command_text(command);
    let screen_layout = command_screen_layout(input.layout.rows());
    let mut out = Vec::new();
    out.extend_from_slice(b"\x1b[?25l\x1b[H");
    if input.clear_display {
        out.extend_from_slice(b"\x1b[2J");
    }
    if let Some(row) = screen_layout.divider_row {
        write_command_divider(&mut out, theme, row, input.layout.cols());
    }
    for (row, panel_row) in [
        (screen_layout.header_row, 0),
        (screen_layout.question_row, 1),
        (screen_layout.reason_row, 2),
    ] {
        if let Some(row) = row {
            write_approval_panel_screen_row(&mut out, theme, input.approval, input.layout.cols(), row, panel_row);
        }
    }
    let max_scroll_rows = write_command_rows(
        &mut out,
        theme,
        encoded.as_str(),
        input.screen_state.document_scroll_rows,
        screen_layout.command_start_row,
        screen_layout.command_rows,
        input.layout.cols(),
    )?;
    input.screen_state.clamp_document_scroll(max_scroll_rows);
    for choice in 0..screen_layout.choice_count {
        write_approval_panel_screen_row(
            &mut out,
            theme,
            input.approval,
            input.layout.cols(),
            screen_layout.choice_start_row + choice,
            4 + choice,
        );
    }
    if let Some(row) = screen_layout.footer_divider_row {
        write_command_divider(&mut out, theme, row, input.layout.cols());
    }
    if let Some(row) = screen_layout.hint_row {
        write_command_review_hint(
            &mut out,
            theme,
            row,
            input.layout.cols(),
            input.approval.can_amend_selected(),
        );
    }
    Ok(Paint {
        bytes: out,
        file_identity_visible: false,
        all_decision_controls_visible: screen_layout.choice_count == 3,
        changed_or_notice_visible: false,
        document_scrollable: max_scroll_rows > 0,
        needs_full_file_projection: false,
    })
}

fn validate_layout(layout: Layout) -> Result<(), ApprovalScreenError> {
    if layout.rows() == 0 || layout.cols() == 0 {
        Err(ApprovalScreenError::InvalidApprovalScreenLayout)
    } else {
        Ok(())
    }
}

fn approval_command(request: &PermissionRequest) -> Option<&str> {
    command_target_for_approval(request.label(), request.command())
}

const fn command_screen_layout(rows: u16) -> CommandScreenLayout {
    if rows >= COMMAND_SCREEN_SPACED_CONTROLS_MIN_ROWS {
        let choice_start_row = rows - 5;
        CommandScreenLayout {
            divider_row: Some(1),
            header_row: Some(2),
            question_row: Some(3),
            reason_row: Some(4),
            command_start_row: 6,
            command_rows: choice_start_row - 6,
            choice_start_row,
            choice_count: 3,
            footer_divider_row: Some(rows - 1),
            hint_row: Some(rows),
        }
    } else {
        let choice_count = if rows < 3 { rows } else { 3 };
        let choice_start_row = rows - choice_count + 1;
        CommandScreenLayout {
            divider_row: None,
            header_row: None,
            question_row: None,
            reason_row: None,
            command_start_row: 1,
            command_rows: choice_start_row - 1,
            choice_start_row,
            choice_count,
            footer_divider_row: None,
            hint_row: None,
        }
    }
}

fn write_command_divider(out: &mut Vec<u8>, theme: &RenderTheme, row: u16, width: u16) {
    move_to(out, row);
    push_str(out, &theme.divider_style);
    for _ in 0..width {
        push_str(out, SOLID_DIVIDER_GLYPH);
    }
    push_str(out, RESET_STYLE);
    out.extend_from_slice(b"\x1b[K");
}

fn write_approval_panel_screen_row(
    out: &mut Vec<u8>,
    theme: &RenderTheme,
    approval: ApprovalProjection<'_, '_>,
    width: u16,
    row: u16,
    panel_row: u16,
) {
    let composed = compose_approval_panel_row(theme, approval, width, panel_row, APPROVAL_PANEL_ROWS_COMPACT);
    write_composed_row(out, row, composed.as_bytes());
}

fn write_command_rows(
    out: &mut Vec<u8>,
    theme: &RenderTheme,
    command: &str,
    scroll_rows: usize,
    start_row: u16,
    row_count: u16,
    width: u16,
) -> Result<usize, ApprovalScreenError> {
    let content_width = usize::from(width).saturating_sub(visible_width("  $ ") + 1);
    if row_count == 0 || content_width == 0 {
        return Ok(0);
    }
    let max_scroll_rows = command_max_scroll_rows(command, content_width, row_count)?;
    let clamped_scroll_rows = scroll_rows.min(max_scroll_rows);
    let mut segments = CommandSegmentIterator::with_content_width(command, content_width);
    let mut visual_row = 0;
    let mut painted_rows = 0;
    while let Some(segment) = segments
        .next_segment()
        .map_err(|_| ApprovalScreenError::ContentDoesNotFit)?
    {
        if visual_row >= clamped_scroll_rows && painted_rows < row_count {
            move_to(out, start_row + painted_rows);
            push_str(out, &theme.tag_style);
            push_str(out, if visual_row == 0 { "  $ " } else { "    " });
            push_str(out, segment);
            push_str(out, RESET_STYLE);
            out.extend_from_slice(b"\x1b[K");
            painted_rows += 1;
        }
        visual_row += 1;
    }
    clear_rows(out, start_row + painted_rows, row_count - painted_rows);
    Ok(max_scroll_rows)
}

fn command_max_scroll_rows(command: &str, content_width: usize, row_count: u16) -> Result<usize, ApprovalScreenError> {
    let mut segments = CommandSegmentIterator::with_content_width(command, content_width);
    let mut visual_rows = 0usize;
    while segments
        .next_segment()
        .map_err(|_| ApprovalScreenError::ContentDoesNotFit)?
        .is_some()
    {
        visual_rows += 1;
    }
    Ok(visual_rows.saturating_sub(row_count as usize))
}

fn write_command_review_hint(
    out: &mut Vec<u8>,
    theme: &RenderTheme,
    row: u16,
    width: u16,
    can_amend_selected_choice: bool,
) {
    let variants = if can_amend_selected_choice {
        &COMMAND_REVIEW_AMENDMENT_HINTS
    } else {
        &COMMAND_REVIEW_NAVIGATION_HINTS
    };
    let hint = widest_fitting(variants, usize::from(width).saturating_sub(2)).unwrap_or("");
    let line = format!("  {hint}");
    let clipped = prefix_by_width(&line, width as usize);
    move_to(out, row);
    push_str(out, &theme.dim_style);
    push_str(out, clipped);
    push_str(out, RESET_STYLE);
    out.extend_from_slice(b"\x1b[K");
}

/// Returns whether the latest committed file screen permits affirmation.
#[must_use]
pub fn file_approval_affirmative_ready(
    shell: &impl SettledFileApprovalShell,
    approval: ApprovalProjection<'_, '_>,
    screen_state: &ApprovalScreenState,
) -> bool {
    settled_file_approval(shell, approval)
        .is_some_and(|settled| screen_commit_supports_affirmative(&settled, screen_state))
}

/// Converts one wheel event to a document-scroll delta.
#[must_use]
pub const fn document_wheel_delta(direction: MouseWheel) -> i32 {
    match direction {
        MouseWheel::Up => DOCUMENT_SCROLL_WHEEL_ROWS,
        MouseWheel::Down => -DOCUMENT_SCROLL_WHEEL_ROWS,
    }
}

const fn file_screen_layout(rows: u16) -> FileScreenLayout {
    FileScreenLayout {
        document_start_row: 1,
        document_rows: rows,
        chrome_rows: if rows >= FILE_SCREEN_SPACED_CONTROLS_MIN_ROWS {
            &SPACED_FILE_APPROVAL_CHROME_ROWS
        } else {
            &COMPACT_FILE_APPROVAL_CHROME_ROWS
        },
    }
}

fn file_document_layout(
    transcript_rows: usize,
    review: FileReviewSource<'_>,
    chrome_row_count: usize,
    start_row: u16,
    visible_rows: u16,
    width: u16,
) -> Result<FileDocumentLayout, ApprovalScreenError> {
    let review_rows = review_visual_row_count(review, width)?;
    let review_start =
        transcript_rows.saturating_add(transcript_review_separator_row_count(transcript_rows, review_rows));
    let chrome_start = review_start.saturating_add(review_rows);
    Ok(FileDocumentLayout {
        transcript_rows,
        review_start,
        chrome_start,
        document_rows: chrome_start.saturating_add(chrome_row_count),
        start_row,
        visible_rows,
        width,
    })
}

fn file_document_needs_progressive_first_frame(entries: &[TranscriptEntry], review: FileReviewSource<'_>) -> bool {
    if entries.len() > PROGRESSIVE_TRANSCRIPT_ENTRY_THRESHOLD || review.row_count() > PROGRESSIVE_REVIEW_ROW_THRESHOLD {
        return true;
    }
    entries.iter().any(|entry| match entry {
        TranscriptEntry::RawBytes { bytes, .. } => bytes.len() > PROGRESSIVE_TRANSCRIPT_BYTE_THRESHOLD,
        TranscriptEntry::SemanticNotice { topic, body, .. } => {
            topic.len().saturating_add(body.len()) > PROGRESSIVE_TRANSCRIPT_BYTE_THRESHOLD
        }
        TranscriptEntry::UserTurn { turn, .. } => turn.text.len() > PROGRESSIVE_TRANSCRIPT_BYTE_THRESHOLD,
        TranscriptEntry::AssistantTurn { segments, .. } => segments.text.len() > PROGRESSIVE_TRANSCRIPT_BYTE_THRESHOLD,
        TranscriptEntry::AssistantTable { .. }
        | TranscriptEntry::AssistantCodeBlock { .. }
        | TranscriptEntry::AssistantThematicRule { .. } => false,
    })
}

fn paint_compact_file_approval(
    out: &mut Vec<u8>,
    theme: &RenderTheme,
    approval: ApprovalProjection<'_, '_>,
    request: &FileApprovalRequest,
    rows: u16,
    width: u16,
) {
    for index in 0..rows.min(u16::from(approval.decision().offered().count())) {
        let _ = write_file_chrome_row(
            out,
            theme,
            request,
            approval,
            width,
            index + 1,
            FileApprovalScreenRowKind::Choice(index as u8),
            false,
            false,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn write_file_chrome_row(
    out: &mut Vec<u8>,
    theme: &RenderTheme,
    request: &FileApprovalRequest,
    approval: ApprovalProjection<'_, '_>,
    width: u16,
    row: u16,
    kind: FileApprovalScreenRowKind,
    affirmative_visible: bool,
    document_scrollable: bool,
) -> bool {
    let composed = compose_file_approval_screen_row(
        theme,
        request,
        kind,
        FileApprovalScreenRowInput {
            origin: approval.request().origin(),
            selected_choice: approval.decision().button(),
            width,
            affirmative_visible,
            document_scrollable,
            amendment: Some(approval),
        },
    );
    write_composed_row(out, row, composed.text.as_bytes());
    composed.complete
}

#[derive(Clone, Copy)]
enum FileReviewSource<'a> {
    Full(&'a FileReview<'a>),
    Preview(&'a FileChangePreview<String>),
}

fn file_review_source<'a>(approval: ApprovalProjection<'a, 'a>) -> Result<FileReviewSource<'a>, ApprovalScreenError> {
    if let Some(review) = approval.review() {
        return Ok(FileReviewSource::Full(review));
    }
    let file_request = approval
        .request()
        .file()
        .expect("file approval dispatch checked the request");
    match approval.request().origin() {
        RequestOrigin::ActiveSession => Err(ApprovalScreenError::MissingFileReview),
        RequestOrigin::Subagent(_) => Ok(FileReviewSource::Preview(file_request.preview())),
    }
}

impl FileReviewSource<'_> {
    fn row_count(self) -> usize {
        match self {
            Self::Full(review) => review.row_count(),
            Self::Preview(preview) => preview.lines().len().max(1),
        }
    }

    fn rows(self, start_row: usize, max_rows: usize) -> Vec<ReviewRowData> {
        match self {
            Self::Full(review) => review
                .viewport(start_row, max_rows)
                .rows()
                .iter()
                .map(ReviewRowData::from_review)
                .collect(),
            Self::Preview(preview) => {
                let total = preview.lines().len().max(1);
                let start = start_row.min(total);
                let count = max_rows.min(total - start);
                if preview.lines().is_empty() {
                    return (count == 1)
                        .then(|| ReviewRowData::notice(b"No content changes"))
                        .into_iter()
                        .collect();
                }
                preview.lines()[start..start + count]
                    .iter()
                    .map(ReviewRowData::from_preview)
                    .collect()
            }
        }
    }
}

#[derive(Clone, Debug)]
struct ReviewRowData {
    op: PreviewOp,
    old_line: Option<u32>,
    new_line: Option<u32>,
    text: Vec<u8>,
    elision_count: usize,
}

impl ReviewRowData {
    fn from_review(row: &ReviewRow<'_>) -> Self {
        Self {
            op: row.op(),
            old_line: row.old_line(),
            new_line: row.new_line(),
            text: row.text().to_vec(),
            elision_count: row.elided(),
        }
    }

    fn from_preview(row: &PreviewRow<String>) -> Self {
        let op = match row.op() {
            PreviewOp::Elision => PreviewOp::Notice,
            PreviewOp::Context => PreviewOp::Context,
            PreviewOp::Addition => PreviewOp::Addition,
            PreviewOp::Deletion => PreviewOp::Deletion,
            PreviewOp::Notice => PreviewOp::Notice,
        };
        Self {
            op,
            old_line: row.old_line(),
            new_line: row.new_line(),
            text: row.bytes().to_vec(),
            elision_count: 0,
        }
    }

    fn notice(text: &[u8]) -> Self {
        Self {
            op: PreviewOp::Notice,
            old_line: None,
            new_line: None,
            text: text.to_vec(),
            elision_count: 0,
        }
    }
}

#[derive(Clone, Debug)]
struct VisualReviewRow {
    line: ReviewRowData,
    segment: String,
    first_segment: bool,
}

fn walk_review_rows(review: FileReviewSource<'_>, width: u16) -> Result<Vec<VisualReviewRow>, ApprovalScreenError> {
    walk_review_rows_range(review, 0, review.row_count(), width)
}

fn walk_review_rows_range(
    review: FileReviewSource<'_>,
    first_logical_row: usize,
    logical_row_count: usize,
    width: u16,
) -> Result<Vec<VisualReviewRow>, ApprovalScreenError> {
    let logical_start = first_logical_row.min(review.row_count());
    let logical_end = review.row_count().min(logical_start.saturating_add(logical_row_count));
    let mut output = Vec::new();
    let mut cursor = logical_start;
    while cursor < logical_end {
        let logical_count = 64.min(logical_end - cursor);
        let rows = review.rows(cursor, logical_count);
        cursor += rows.len();
        for line in rows {
            let text = review_line_text(&line);
            let encoded = TerminalSafe::encode(text.as_bytes(), usize::MAX);
            if encoded.was_truncated() {
                return Err(ApprovalScreenError::ContentDoesNotFit);
            }
            let mut encoded_offset = 0;
            let mut first_segment = true;
            while first_segment || encoded_offset < encoded.as_str().len() {
                let available_width = usize::from(width).saturating_sub(review_prefix_width(&line, first_segment));
                let remaining = &encoded.as_str()[encoded_offset..];
                let segment = TerminalSafe::encode(remaining.as_bytes(), usize::MAX);
                let segment = trogonai_harness_text::terminal::Escaped::new(segment.as_str())
                    .expect("terminal-safe text")
                    .prefix_by_width(available_width);
                if !remaining.is_empty() && segment.is_empty() {
                    return Err(ApprovalScreenError::ContentDoesNotFit);
                }
                output.push(VisualReviewRow {
                    line: line.clone(),
                    segment: segment.to_owned(),
                    first_segment,
                });
                encoded_offset += segment.len();
                first_segment = false;
            }
        }
    }
    Ok(output)
}

fn review_visual_row_count(review: FileReviewSource<'_>, width: u16) -> Result<usize, ApprovalScreenError> {
    Ok(walk_review_rows(review, width)?.len())
}

fn review_visual_row_count_range(
    review: FileReviewSource<'_>,
    first_logical_row: usize,
    logical_row_count: usize,
    width: u16,
) -> Result<usize, ApprovalScreenError> {
    Ok(walk_review_rows_range(review, first_logical_row, logical_row_count, width)?.len())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DocumentPaintResult {
    file_identity_visible: bool,
    all_decision_controls_visible: bool,
    changed_or_notice_visible: bool,
    max_scroll_rows: usize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct ChromePaintResult {
    file_identity_visible: bool,
    all_decision_controls_visible: bool,
    painted_rows: u16,
}

#[allow(clippy::too_many_arguments)]
fn write_progressive_file_document_rows(
    out: &mut Vec<u8>,
    theme: &RenderTheme,
    transcript_present: bool,
    review: FileReviewSource<'_>,
    request: &FileApprovalRequest,
    approval: ApprovalProjection<'_, '_>,
    changed_or_notice_observed: bool,
    screen_layout: FileScreenLayout,
    width: u16,
) -> Result<DocumentPaintResult, ApprovalScreenError> {
    let visible_rows = screen_layout.document_rows as usize;
    let chrome_visible_rows = screen_layout.chrome_rows.len().min(visible_rows);
    let available_review_rows = visible_rows - chrome_visible_rows;
    let review_logical_rows = review.row_count().min(available_review_rows);
    let review_logical_start = review.row_count() - review_logical_rows;
    let review_visual_rows = review_visual_row_count_range(review, review_logical_start, review_logical_rows, width)?;
    let review_visible_rows = review_visual_rows.min(available_review_rows);
    let leading_blank_rows = available_review_rows - review_visible_rows;
    let document_scrollable =
        transcript_present || review_logical_start > 0 || review_visual_rows > review_visible_rows;
    clear_rows(out, screen_layout.document_start_row, leading_blank_rows as u16);
    let review_result = write_review_rows_range(
        out,
        theme,
        review,
        review_logical_start,
        review_logical_rows,
        review_visual_rows - review_visible_rows,
        screen_layout.document_start_row + leading_blank_rows as u16,
        review_visible_rows,
        width,
    )?;
    let chrome_start_offset = screen_layout.chrome_rows.len() - chrome_visible_rows;
    let chrome_result = write_file_chrome_rows(
        out,
        theme,
        request,
        approval,
        changed_or_notice_observed,
        screen_layout.chrome_rows,
        chrome_start_offset,
        screen_layout.chrome_rows.len(),
        screen_layout.document_start_row + leading_blank_rows as u16 + review_result.painted_rows,
        width,
        review_result.changed_or_notice_visible,
        document_scrollable,
    );
    Ok(DocumentPaintResult {
        file_identity_visible: chrome_result.file_identity_visible,
        all_decision_controls_visible: chrome_result.all_decision_controls_visible,
        changed_or_notice_visible: review_result.changed_or_notice_visible,
        max_scroll_rows: usize::from(document_scrollable),
    })
}

#[allow(clippy::too_many_arguments)]
fn write_document_rows(
    out: &mut Vec<u8>,
    theme: &RenderTheme,
    transcript: &[u8],
    transcript_layout: &TranscriptDocumentLayout,
    review: FileReviewSource<'_>,
    request: &FileApprovalRequest,
    approval: ApprovalProjection<'_, '_>,
    changed_or_notice_observed: bool,
    chrome_rows: &[FileApprovalChromeRow],
    scroll_rows: usize,
    document_layout: FileDocumentLayout,
) -> Result<DocumentPaintResult, ApprovalScreenError> {
    if document_layout.visible_rows == 0 {
        return Ok(DocumentPaintResult {
            file_identity_visible: false,
            all_decision_controls_visible: false,
            changed_or_notice_visible: false,
            max_scroll_rows: 0,
        });
    }
    let window = document_layout.visible_window(scroll_rows);
    let max_scroll_rows = document_layout.max_scroll_rows();
    let mut painted_rows = 0;
    if window.start < document_layout.transcript_rows {
        painted_rows = write_transcript_rows(
            out,
            transcript,
            transcript_layout,
            window.start,
            window.end.min(document_layout.transcript_rows),
            document_layout.start_row,
            document_layout.width,
        )?;
    }
    let mut changed_or_notice_visible = false;
    if window.end > document_layout.transcript_rows && window.start < document_layout.review_start {
        let separator_start = window.start.saturating_sub(document_layout.transcript_rows);
        let separator_end = window.end.min(document_layout.review_start) - document_layout.transcript_rows;
        painted_rows += write_transcript_review_separator_rows(
            out,
            theme,
            separator_start,
            separator_end,
            document_layout.start_row + painted_rows,
            document_layout.width,
        );
    }
    if window.end > document_layout.review_start && window.start < document_layout.chrome_start {
        let review_start = window.start.saturating_sub(document_layout.review_start);
        let review_end = window.end.min(document_layout.chrome_start) - document_layout.review_start;
        let result = write_review_rows(
            out,
            theme,
            review,
            review_start,
            document_layout.start_row + painted_rows,
            review_end - review_start,
            document_layout.width,
        )?;
        painted_rows += result.painted_rows;
        changed_or_notice_visible = result.changed_or_notice_visible;
    }
    let mut chrome_result = ChromePaintResult::default();
    if window.end > document_layout.chrome_start {
        chrome_result = write_file_chrome_rows(
            out,
            theme,
            request,
            approval,
            changed_or_notice_observed,
            chrome_rows,
            window.start.saturating_sub(document_layout.chrome_start),
            window.end - document_layout.chrome_start,
            document_layout.start_row + painted_rows,
            document_layout.width,
            changed_or_notice_visible,
            max_scroll_rows > 0,
        );
        painted_rows += chrome_result.painted_rows;
    }
    clear_rows(
        out,
        document_layout.start_row + painted_rows,
        document_layout.visible_rows - painted_rows,
    );
    Ok(DocumentPaintResult {
        file_identity_visible: chrome_result.file_identity_visible,
        all_decision_controls_visible: chrome_result.all_decision_controls_visible,
        changed_or_notice_visible,
        max_scroll_rows,
    })
}

const fn transcript_review_separator_row_count(transcript_rows: usize, review_rows: usize) -> usize {
    if transcript_rows > 0 && review_rows > 0 {
        TRANSCRIPT_REVIEW_SEPARATOR_ROWS
    } else {
        0
    }
}

fn write_transcript_review_separator_rows(
    out: &mut Vec<u8>,
    theme: &RenderTheme,
    start_offset: usize,
    end_offset: usize,
    start_row: u16,
    width: u16,
) -> u16 {
    let mut painted_rows = 0;
    for offset in start_offset..end_offset {
        if offset == 0 {
            write_composed_row(out, start_row + painted_rows, b"");
        } else {
            write_document_divider_row(out, theme, start_row + painted_rows, width, SOLID_DIVIDER_GLYPH);
        }
        painted_rows += 1;
    }
    painted_rows
}

#[allow(clippy::too_many_arguments)]
fn write_file_chrome_rows(
    out: &mut Vec<u8>,
    theme: &RenderTheme,
    request: &FileApprovalRequest,
    approval: ApprovalProjection<'_, '_>,
    changed_or_notice_observed: bool,
    chrome_rows: &[FileApprovalChromeRow],
    start_offset: usize,
    end_offset: usize,
    start_row: u16,
    width: u16,
    changed_or_notice_visible: bool,
    document_scrollable: bool,
) -> ChromePaintResult {
    let mut result = ChromePaintResult::default();
    let mut choices_visible = 0;
    let mut choices_complete = true;
    let mut affirmative_visible = false;
    for chrome_row in &chrome_rows[start_offset..end_offset] {
        let row = start_row + result.painted_rows;
        match chrome_row {
            FileApprovalChromeRow::Spacer => write_composed_row(out, row, b""),
            FileApprovalChromeRow::DottedDivider => {
                write_document_divider_row(out, theme, row, width, DOTTED_DIVIDER_GLYPH);
            }
            FileApprovalChromeRow::Row(kind) => {
                let complete = write_file_chrome_row(
                    out,
                    theme,
                    request,
                    approval,
                    width,
                    row,
                    *kind,
                    affirmative_visible,
                    document_scrollable,
                );
                match kind {
                    FileApprovalScreenRowKind::Header => {
                        result.file_identity_visible = complete;
                        affirmative_visible = complete && (changed_or_notice_visible || changed_or_notice_observed);
                    }
                    FileApprovalScreenRowKind::Choice(index) => {
                        if *index < approval.decision().offered().count() {
                            choices_visible += 1;
                            choices_complete &= complete;
                        }
                    }
                    FileApprovalScreenRowKind::Divider
                    | FileApprovalScreenRowKind::Question
                    | FileApprovalScreenRowKind::Hint => {}
                }
            }
        }
        result.painted_rows += 1;
    }
    result.all_decision_controls_visible = choices_visible == approval.decision().offered().count() && choices_complete;
    result
}

fn write_transcript_rows(
    out: &mut Vec<u8>,
    bytes: &[u8],
    transcript_layout: &TranscriptDocumentLayout,
    document_start: usize,
    document_end: usize,
    start_row: u16,
    width: u16,
) -> Result<u16, ApprovalScreenError> {
    if transcript_layout.checkpoints.is_empty() {
        return Ok(0);
    }
    let mut painted_rows = 0;
    let mut control_cursor = TranscriptDocumentControlCursor::new(bytes, width)?;
    let checkpoint = transcript_layout.checkpoints[transcript_layout.checkpoint_for_visual_row(document_start)];
    let mut line_start = checkpoint.byte_start;
    let mut line_visual_start = checkpoint.visual_start;
    while line_start < bytes.len() && line_visual_start < document_end {
        let relative_newline = bytes[line_start..].iter().position(|byte| *byte == b'\n');
        let line_end = relative_newline.map_or(bytes.len(), |offset| line_start + offset);
        let line = &bytes[line_start..line_end];
        let line_visual_rows = visual_rows_for_line(line, width);
        let line_visual_end = line_visual_start.saturating_add(usize::from(line_visual_rows));
        let local_start = document_start.saturating_sub(line_visual_start);
        let local_end = document_end.min(line_visual_end) - line_visual_start;
        for local_row in local_start..local_end {
            let raw_start = line_start + skip_visual_rows_in_line(line, width, local_row as u16);
            let raw_end = line_start + skip_visual_rows_in_line(line, width, (local_row + 1) as u16);
            let prepared = control_cursor.prepare_append_bytes(raw_start, raw_end, true)?;
            let row_bytes = if prepared.is_empty() {
                &bytes[raw_start..raw_end]
            } else {
                &prepared
            };
            write_composed_row(out, start_row + painted_rows, row_bytes);
            painted_rows += 1;
        }
        line_visual_start = line_visual_end;
        let Some(_) = relative_newline else {
            break;
        };
        line_start = line_end + 1;
    }
    Ok(painted_rows)
}

fn write_review_rows(
    out: &mut Vec<u8>,
    theme: &RenderTheme,
    review: FileReviewSource<'_>,
    scroll_rows: usize,
    start_row: u16,
    max_rows: usize,
    width: u16,
) -> Result<ReviewPaintResult, ApprovalScreenError> {
    write_review_rows_range(
        out,
        theme,
        review,
        0,
        review.row_count(),
        scroll_rows,
        start_row,
        max_rows,
        width,
    )
}

#[allow(clippy::too_many_arguments)]
fn write_review_rows_range(
    out: &mut Vec<u8>,
    theme: &RenderTheme,
    review: FileReviewSource<'_>,
    first_logical_row: usize,
    logical_row_count: usize,
    scroll_rows: usize,
    start_row: u16,
    max_rows: usize,
    width: u16,
) -> Result<ReviewPaintResult, ApprovalScreenError> {
    if max_rows == 0 {
        return Ok(ReviewPaintResult {
            changed_or_notice_visible: false,
            painted_rows: 0,
        });
    }
    let rows = walk_review_rows_range(review, first_logical_row, logical_row_count, width)?;
    let mut result = ReviewPaintResult {
        changed_or_notice_visible: false,
        painted_rows: 0,
    };
    for row in rows.iter().skip(scroll_rows).take(max_rows) {
        let mut line = Vec::new();
        append_review_prefix(&mut line, theme, &row.line, row.first_segment);
        push_str(&mut line, review_style(theme, row.line.op));
        push_str(&mut line, &row.segment);
        write_composed_row(out, start_row + result.painted_rows, &line);
        if review_line_qualifies(row.line.op) {
            result.changed_or_notice_visible = true;
        }
        result.painted_rows += 1;
    }
    Ok(result)
}

fn write_composed_row(out: &mut Vec<u8>, row: u16, text: &[u8]) {
    move_to(out, row);
    push_str(out, RESET_STYLE);
    out.extend_from_slice(b"\x1b[K");
    out.extend_from_slice(text);
    push_str(out, RESET_STYLE);
}

fn write_document_divider_row(out: &mut Vec<u8>, theme: &RenderTheme, row: u16, width: u16, glyph: &str) {
    move_to(out, row);
    push_str(out, RESET_STYLE);
    out.extend_from_slice(b"\x1b[K");
    push_str(out, &theme.divider_style);
    for _ in 0..width {
        push_str(out, glyph);
    }
    push_str(out, RESET_STYLE);
}

fn clear_rows(out: &mut Vec<u8>, start_row: u16, count: u16) {
    for offset in 0..count {
        write_composed_row(out, start_row + offset, b"");
    }
}

fn review_prefix_width(line: &ReviewRowData, first_segment: bool) -> usize {
    if !first_segment {
        return REVIEW_LINE_NUMBER_MIN_WIDTH + 5;
    }
    if line.op == PreviewOp::Notice {
        return REVIEW_LINE_NUMBER_MIN_WIDTH + 4;
    }
    review_number_width(line) + 5
}

fn review_line_text(line: &ReviewRowData) -> String {
    if line.op == PreviewOp::Elision {
        format!("{} unchanged lines ⋯", line.elision_count)
    } else {
        String::from_utf8_lossy(&line.text).into_owned()
    }
}

fn review_number_width(line: &ReviewRowData) -> usize {
    line.new_line
        .or(line.old_line)
        .map_or(REVIEW_LINE_NUMBER_MIN_WIDTH, |number| {
            REVIEW_LINE_NUMBER_MIN_WIDTH.max(decimal_digits(number))
        })
}

const fn decimal_digits(mut value: u32) -> usize {
    let mut digits = 1;
    while value >= 10 {
        value /= 10;
        digits += 1;
    }
    digits
}

fn append_review_prefix(out: &mut Vec<u8>, theme: &RenderTheme, line: &ReviewRowData, first_segment: bool) {
    if !first_segment {
        write_spaces(out, REVIEW_LINE_NUMBER_MIN_WIDTH + 5);
        return;
    }
    write_spaces(out, 2);
    if line.op == PreviewOp::Notice {
        write_spaces(out, REVIEW_LINE_NUMBER_MIN_WIDTH + 2);
        return;
    }
    let number_text = line
        .new_line
        .or(line.old_line)
        .map_or_else(String::new, |n| n.to_string());
    write_spaces(
        out,
        review_number_width(line).saturating_sub(visible_width(&number_text)),
    );
    let marker_style = review_marker_style(theme, line.op);
    push_str(
        out,
        if marker_style.is_empty() {
            &theme.statusline_style
        } else {
            marker_style
        },
    );
    push_str(out, &number_text);
    push_str(out, RESET_STYLE);
    push_str(out, " ");
    let op = match line.op {
        PreviewOp::Addition => "+",
        PreviewOp::Deletion => "-",
        PreviewOp::Context => " ",
        PreviewOp::Elision => "⋯",
        PreviewOp::Notice => unreachable!("notice rows have no marker"),
    };
    push_str(
        out,
        if marker_style.is_empty() {
            review_style(theme, line.op)
        } else {
            marker_style
        },
    );
    push_str(out, op);
    push_str(out, RESET_STYLE);
    push_str(out, " ");
}

fn write_spaces(out: &mut Vec<u8>, count: usize) {
    out.extend(std::iter::repeat_n(b' ', count));
}

fn review_style(theme: &RenderTheme, op: PreviewOp) -> &str {
    match op {
        PreviewOp::Addition => &theme.diff_added_style,
        PreviewOp::Deletion => &theme.diff_removed_style,
        PreviewOp::Notice | PreviewOp::Context | PreviewOp::Elision => &theme.dim_style,
    }
}

fn review_marker_style(theme: &RenderTheme, op: PreviewOp) -> &str {
    match op {
        PreviewOp::Addition => &theme.diff_added_marker_style,
        PreviewOp::Deletion => &theme.diff_removed_marker_style,
        PreviewOp::Notice | PreviewOp::Context | PreviewOp::Elision => "",
    }
}

const fn review_line_qualifies(op: PreviewOp) -> bool {
    match op {
        PreviewOp::Addition | PreviewOp::Deletion | PreviewOp::Notice => true,
        PreviewOp::Context | PreviewOp::Elision => false,
    }
}

fn move_to(out: &mut Vec<u8>, row: u16) {
    write!(out, "\x1b[{row};1H").expect("writing to a vector cannot fail");
}

fn push_str(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(text.as_bytes());
}

#[cfg(test)]
#[path = "approval_screen_tests.rs"]
mod tests;
