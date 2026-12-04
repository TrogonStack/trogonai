//! State and display constants for approval interactions.

mod constants;
pub use constants::{
    APPROVAL_AMENDMENT_HINT, APPROVAL_AMENDMENT_HINT_VARIANTS, APPROVAL_CHROME_ROWS, APPROVAL_DENY_LABEL,
    APPROVAL_HINT, APPROVAL_HINT_COMPACT, APPROVAL_HINT_MINIMAL, APPROVAL_HINT_VARIANTS, APPROVAL_ONCE_LABEL,
    APPROVAL_PANEL_ROWS_COMPACT, APPROVAL_PANEL_ROWS_SPACIOUS, APPROVAL_SPACIOUS_MIN_TERMINAL_ROWS,
};

/// The approval details committed by the most recent rendered frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ApprovalScreenCommit {
    /// Identifier of the approval request that was rendered.
    pub request_id: u64,
    /// Terminal rows available to the frame.
    pub rows: u16,
    /// Terminal columns available to the frame.
    pub cols: u16,
    /// Whether the file identity was visible.
    pub file_identity_visible: bool,
    /// Whether every decision control was visible.
    pub all_decision_controls_visible: bool,
    /// Whether changed content or its notice was visible.
    pub changed_or_notice_visible: bool,
    /// Whether the rendered document could be scrolled.
    pub document_scrollable: bool,
}

/// Mutable interaction state retained across approval frame renders.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ApprovalScreenState {
    /// Current document scroll offset in rows.
    pub document_scroll_rows: usize,
    /// Details committed by the most recent matching frame.
    pub screen_commit: Option<ApprovalScreenCommit>,
    /// Whether changed content or its notice has ever been observed.
    pub changed_or_notice_observed: bool,
    /// Whether the file document has been hydrated.
    pub file_document_hydrated: bool,
}

impl ApprovalScreenState {
    /// Restores the initial interaction state.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Moves the document scroll offset with saturation at both bounds.
    pub fn scroll_document(&mut self, delta: i32) {
        if delta < 0 {
            self.document_scroll_rows = self.document_scroll_rows.saturating_sub(delta.unsigned_abs() as usize);
        } else {
            self.document_scroll_rows = self.document_scroll_rows.saturating_add(delta as usize);
        }
    }

    /// Clamps the document scroll offset to the current document limit.
    pub fn clamp_document_scroll(&mut self, max_scroll_rows: usize) {
        self.document_scroll_rows = self.document_scroll_rows.min(max_scroll_rows);
    }

    /// Discards the most recent screen commit.
    pub fn invalidate_screen_commit(&mut self) {
        self.screen_commit = None;
    }

    /// Marks the file document as hydrated.
    pub fn mark_file_document_hydrated(&mut self) {
        self.file_document_hydrated = true;
    }

    /// Records a commit when it belongs to the active request.
    pub fn record_screen_commit(&mut self, request_id: u64, commit: ApprovalScreenCommit) {
        if request_id != commit.request_id {
            return;
        }

        self.screen_commit = Some(commit);
        self.changed_or_notice_observed |= commit.changed_or_notice_visible;
    }
}

#[cfg(test)]
mod tests;
