use trogonai_harness_contracts::{FileApprovalIntent, FileApprovalScope, MutationOperation};
use trogonai_harness_host::Tracer;
use trogonai_harness_permissions::approval_prompt::ApprovalPrompt;
use trogonai_harness_permissions::request::{FileApprovalRequest, PermissionRequest};
use trogonai_harness_text::{FileChangePreview, PreviewPath, PreviewRow, PreviewSummary};

use super::*;

struct TestShell {
    render_requests: RenderRequestState,
    layout: Layout,
    pending_resize_observation: Option<ResizeObservation>,
    terminal_dimensions_invalid: bool,
    footer_viewport: FooterViewport,
}

impl TestShell {
    fn settled(layout: Layout) -> Self {
        Self {
            render_requests: RenderRequestState::default(),
            layout,
            pending_resize_observation: None,
            terminal_dimensions_invalid: false,
            footer_viewport: FooterViewport::default(),
        }
    }
}

impl SettledFileApprovalShell for TestShell {
    fn render_requests(&self) -> &RenderRequestState {
        &self.render_requests
    }

    fn layout(&self) -> Layout {
        self.layout
    }

    fn pending_resize_observation(&self) -> Option<ResizeObservation> {
        self.pending_resize_observation
    }

    fn terminal_dimensions_invalid(&self) -> bool {
        self.terminal_dimensions_invalid
    }
}

impl CommittedFooterApprovalShell for TestShell {
    fn layout(&self) -> Layout {
        self.layout
    }

    fn footer_viewport(&self) -> &FooterViewport {
        &self.footer_viewport
    }
}

fn sample_file_request() -> FileApprovalRequest {
    let preview = FileChangePreview::new(
        PreviewPath::new("note.txt".to_owned(), 0, false).expect("a path"),
        vec![PreviewRow::Addition {
            new_line: Some(1),
            text: "after".to_owned(),
        }],
        PreviewSummary {
            additions: 1,
            deletions: 0,
            truncated: false,
        },
    )
    .expect("a preview");
    FileApprovalRequest::new(
        MutationOperation::Edit,
        FileApprovalIntent::Mutation,
        preview,
        FileApprovalScope::WorkspaceFiles,
    )
}

fn file_permission_request(id: u64) -> PermissionRequest {
    PermissionRequest::new(id, "edit_file note.txt")
        .expect("a request")
        .about_a_file(sample_file_request())
        .expect("a file request")
}

fn command_permission_request(id: u64) -> PermissionRequest {
    PermissionRequest::new(id, "shell.run npm test")
        .expect("a request")
        .about_a_command("npm test")
}

use crate::interaction_state::ApprovalScreenCommit;

fn with_file_projection<R>(request: PermissionRequest, f: impl for<'p> FnOnce(ApprovalProjection<'p, 'p>) -> R) -> R {
    let tracer = Tracer::disabled();
    let mut prompt = ApprovalPrompt::new();
    assert!(prompt.sync_request(&tracer, Some(request)));
    let approval = prompt.projection().expect("a projection");
    f(approval)
}

fn settled_approval(layout: Layout, request_id: u64) -> SettledFileApproval {
    SettledFileApproval {
        request_id,
        file_request: sample_file_request(),
        rows: layout.rows(),
        cols: layout.cols(),
    }
}

fn matching_commit(request_id: u64, layout: Layout) -> ApprovalScreenCommit {
    ApprovalScreenCommit {
        request_id,
        rows: layout.rows(),
        cols: layout.cols(),
        file_identity_visible: true,
        all_decision_controls_visible: true,
        changed_or_notice_visible: true,
        document_scrollable: false,
    }
}

#[test]
fn non_file_requests_never_settle() {
    let layout = Layout::from_size(24, 80, 3).expect("a layout");
    let shell = TestShell::settled(layout);
    let request = command_permission_request(7);

    assert_eq!(
        None,
        with_file_projection(request, |approval| settled_file_approval(&shell, approval))
    );
}

#[test]
fn unsettled_render_requests_block_settlement() {
    let layout = Layout::from_size(24, 80, 3).expect("a layout");
    let mut shell = TestShell::settled(layout);
    shell.render_requests.request(crate::render_request::Reason::Modal);
    let request = file_permission_request(7);

    assert_eq!(
        None,
        with_file_projection(request, |approval| settled_file_approval(&shell, approval))
    );
}

#[test]
fn footer_work_does_not_block_settlement_but_a_pending_modal_does() {
    let layout = Layout::from_size(24, 80, 3).expect("a layout");
    let mut shell = TestShell::settled(layout);
    shell.render_requests.request(crate::render_request::Reason::Footer);
    assert!(
        with_file_projection(file_permission_request(7), |approval| {
            settled_file_approval(&shell, approval)
        })
        .is_some()
    );

    shell.render_requests.request(crate::render_request::Reason::Modal);
    assert_eq!(
        None,
        with_file_projection(file_permission_request(7), |approval| {
            settled_file_approval(&shell, approval)
        })
    );
}

#[test]
fn pending_resize_lifecycle_blocks_settlement() {
    let layout = Layout::from_size(24, 80, 3).expect("a layout");
    let mut shell = TestShell::settled(layout);
    shell.render_requests.resize_dirty = true;
    let request = file_permission_request(7);

    assert_eq!(
        None,
        with_file_projection(request, |approval| settled_file_approval(&shell, approval))
    );
}

#[test]
fn pending_resize_observation_blocks_settlement() {
    let layout = Layout::from_size(24, 80, 3).expect("a layout");
    let mut shell = TestShell::settled(layout);
    shell.pending_resize_observation = Some(ResizeObservation {
        layout,
        apply_after_ms: 0,
        expected_row: None,
        result: crate::transcript_runtime::ResizeObservationResult::Awaiting,
        phase: crate::transcript_runtime::ResizeObservationPhase::Live,
    });
    let request = file_permission_request(7);

    assert_eq!(
        None,
        with_file_projection(request, |approval| settled_file_approval(&shell, approval))
    );
}

#[test]
fn invalid_terminal_dimensions_block_settlement() {
    let layout = Layout::from_size(24, 80, 3).expect("a layout");
    let mut shell = TestShell::settled(layout);
    shell.terminal_dimensions_invalid = true;
    let request = file_permission_request(7);

    assert_eq!(
        None,
        with_file_projection(request, |approval| settled_file_approval(&shell, approval))
    );
}

#[test]
fn zero_layout_dimensions_block_settlement() {
    let request = file_permission_request(7);

    let zero_rows = Layout::from_geometry(0, 80, 0, 0, 0, 0, 0);
    let shell = TestShell::settled(zero_rows);
    assert_eq!(
        None,
        with_file_projection(request.clone(), |approval| { settled_file_approval(&shell, approval) })
    );

    let zero_cols = Layout::from_geometry(24, 0, 20, 21, 22, 23, 24);
    let shell = TestShell::settled(zero_cols);
    assert_eq!(
        None,
        with_file_projection(request, |approval| settled_file_approval(&shell, approval))
    );
}

#[test]
fn idle_file_approval_settles_with_current_layout() {
    let layout = Layout::from_size(24, 80, 3).expect("a layout");
    let shell = TestShell::settled(layout);
    let request = file_permission_request(9);

    assert_eq!(
        Some(SettledFileApproval {
            request_id: 9,
            file_request: sample_file_request(),
            rows: layout.rows(),
            cols: layout.cols(),
        }),
        with_file_projection(request, |approval| settled_file_approval(&shell, approval))
    );
}

#[test]
fn committed_footer_rows_require_a_valid_committed_frame() {
    let layout = Layout::from_size(24, 80, 3).expect("a layout");
    let shell = TestShell::settled(layout);

    assert_eq!(None, committed_footer_approval_rows(&shell));
}

#[test]
fn externally_invalidated_footer_rows_are_not_committed() {
    let layout = Layout::from_size(24, 80, 3).expect("a layout");
    let mut shell = TestShell::settled(layout);
    shell.footer_viewport.has_frame = true;
    shell.footer_viewport.externally_invalidated = true;
    shell.footer_viewport.geometry.top_divider = 20;
    shell.footer_viewport.geometry.hint = 22;

    assert_eq!(None, committed_footer_approval_rows(&shell));
}

#[test]
fn committed_footer_rows_reject_invalid_geometry() {
    let layout = Layout::from_size(24, 80, 3).expect("a layout");
    let mut shell = TestShell::settled(layout);
    shell.footer_viewport.has_frame = true;
    shell.footer_viewport.geometry.top_divider = 0;
    shell.footer_viewport.geometry.hint = 22;

    assert_eq!(None, committed_footer_approval_rows(&shell));

    shell.footer_viewport.geometry.top_divider = 25;
    shell.footer_viewport.geometry.hint = 22;
    assert_eq!(None, committed_footer_approval_rows(&shell));

    shell.footer_viewport.geometry.top_divider = 20;
    shell.footer_viewport.geometry.hint = 30;
    assert_eq!(None, committed_footer_approval_rows(&shell));
}

#[test]
fn committed_footer_rows_count_from_top_divider_through_hint() {
    let layout = Layout::from_size(24, 80, 3).expect("a layout");
    let mut shell = TestShell::settled(layout);
    shell.footer_viewport.has_frame = true;
    shell.footer_viewport.geometry.top_divider = 20;
    shell.footer_viewport.geometry.hint = 22;

    assert_eq!(Some(3), committed_footer_approval_rows(&shell));
}

#[test]
fn screen_commit_must_match_settled_request_and_layout() {
    let layout = Layout::from_size(24, 80, 3).expect("a layout");
    let settled = settled_approval(layout, 9);
    let mut state = ApprovalScreenState::default();
    state.record_screen_commit(9, matching_commit(8, layout));

    assert!(!screen_commit_supports_affirmative(&settled, &state));

    state.record_screen_commit(
        9,
        ApprovalScreenCommit {
            rows: layout.rows() - 1,
            ..matching_commit(9, layout)
        },
    );
    assert!(!screen_commit_supports_affirmative(&settled, &state));
}

#[test]
fn screen_commit_requires_visible_identity_and_controls() {
    let layout = Layout::from_size(24, 80, 3).expect("a layout");
    let settled = settled_approval(layout, 9);
    let mut state = ApprovalScreenState::default();

    state.record_screen_commit(
        9,
        ApprovalScreenCommit {
            file_identity_visible: false,
            ..matching_commit(9, layout)
        },
    );
    assert!(!screen_commit_supports_affirmative(&settled, &state));

    state.record_screen_commit(
        9,
        ApprovalScreenCommit {
            all_decision_controls_visible: false,
            ..matching_commit(9, layout)
        },
    );
    assert!(!screen_commit_supports_affirmative(&settled, &state));
}

#[test]
fn sticky_changed_or_notice_observation_supports_affirmative_without_current_visibility() {
    let layout = Layout::from_size(24, 80, 3).expect("a layout");
    let settled = settled_approval(layout, 9);
    let mut state = ApprovalScreenState::default();

    state.record_screen_commit(9, matching_commit(9, layout));
    assert!(screen_commit_supports_affirmative(&settled, &state));

    state.record_screen_commit(
        9,
        ApprovalScreenCommit {
            changed_or_notice_visible: false,
            ..matching_commit(9, layout)
        },
    );
    assert!(screen_commit_supports_affirmative(&settled, &state));
}

#[test]
fn affirmative_requires_changed_or_notice_visibility_or_prior_observation() {
    let layout = Layout::from_size(24, 80, 3).expect("a layout");
    let settled = settled_approval(layout, 9);
    let mut state = ApprovalScreenState::default();
    state.record_screen_commit(
        9,
        ApprovalScreenCommit {
            changed_or_notice_visible: false,
            ..matching_commit(9, layout)
        },
    );

    assert!(!screen_commit_supports_affirmative(&settled, &state));
}
