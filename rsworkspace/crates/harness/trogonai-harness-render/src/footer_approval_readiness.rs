//! When a file approval is settled enough to affirm or commit footer rows.

pub use trogonai_harness_permissions::approval_prompt::Projection as ApprovalProjection;
use trogonai_harness_permissions::request::FileApprovalRequest;
use trogonai_harness_types::Layout;

use crate::footer_viewport::FooterViewport;
use crate::interaction_state::ApprovalScreenState;
use crate::render_request::RenderRequestState;
use crate::transcript_runtime::ResizeObservation;

/// File approval geometry and request identity once render and resize are idle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettledFileApproval {
    /// Identifier of the settled approval request.
    pub request_id: u64,
    /// File mutation the approval is about.
    pub file_request: FileApprovalRequest,
    /// Terminal rows available when the approval settled.
    pub rows: u16,
    /// Terminal columns available when the approval settled.
    pub cols: u16,
}

/// Shell state consulted by [`settled_file_approval`].
pub trait SettledFileApprovalShell {
    /// Render-request scheduling state.
    fn render_requests(&self) -> &RenderRequestState;
    /// Current terminal layout.
    fn layout(&self) -> Layout;
    /// Pending resize observation, when one exists.
    fn pending_resize_observation(&self) -> Option<ResizeObservation>;
    /// Whether terminal dimensions are currently invalid.
    fn terminal_dimensions_invalid(&self) -> bool;
}

/// Shell state consulted by [`committed_footer_approval_rows`].
pub trait CommittedFooterApprovalShell {
    /// Current terminal layout.
    fn layout(&self) -> Layout;
    /// Committed footer viewport.
    fn footer_viewport(&self) -> &FooterViewport;
}

/// Returns settled file approval geometry once render and resize are idle.
#[must_use]
pub fn settled_file_approval(
    shell: &impl SettledFileApprovalShell,
    approval: ApprovalProjection<'_, '_>,
) -> Option<SettledFileApproval> {
    let request = approval.request();
    let file_request = request.file()?.clone();
    if !shell.render_requests().settled_for_approval() {
        return None;
    }
    if !resize_lifecycle_idle(shell) {
        return None;
    }
    let layout = shell.layout();
    if layout.rows() == 0 || layout.cols() == 0 {
        return None;
    }
    Some(SettledFileApproval {
        request_id: request.id(),
        file_request,
        rows: layout.rows(),
        cols: layout.cols(),
    })
}

/// Returns committed footer approval rows when geometry is valid.
#[must_use]
pub fn committed_footer_approval_rows(shell: &impl CommittedFooterApprovalShell) -> Option<u16> {
    let footer_viewport = shell.footer_viewport();
    if !footer_viewport.has_frame || footer_viewport.externally_invalidated {
        return None;
    }

    let geometry = footer_viewport.geometry;
    let layout_rows = shell.layout().rows();
    if geometry.top_divider == 0 || geometry.hint < geometry.top_divider || geometry.hint > layout_rows {
        return None;
    }
    Some(geometry.hint - geometry.top_divider + 1)
}

/// Returns whether the latest screen commit supports an affirmative answer.
#[must_use]
pub fn screen_commit_supports_affirmative(settled: &SettledFileApproval, screen_state: &ApprovalScreenState) -> bool {
    let Some(commit) = screen_state.screen_commit else {
        return false;
    };
    if commit.request_id != settled.request_id {
        return false;
    }
    if commit.rows != settled.rows || commit.cols != settled.cols {
        return false;
    }
    commit.file_identity_visible
        && commit.all_decision_controls_visible
        && (commit.changed_or_notice_visible || screen_state.changed_or_notice_observed)
}

fn resize_lifecycle_idle(shell: &impl SettledFileApprovalShell) -> bool {
    !shell.render_requests().resize_lifecycle_pending()
        && shell.pending_resize_observation().is_none()
        && !shell.terminal_dimensions_invalid()
}

#[cfg(test)]
mod tests;
