use trogonai_harness_interaction::input_approval_runtime::request_active_surface_frame;

use super::*;

#[test]
fn approval_requests_map_to_coalesced_modal_render_work() {
    let mut requests = RenderRequestState::default();

    {
        let mut approval = ApprovalRenderRequests::new(&mut requests);
        request_active_surface_frame(&mut approval);
        request_active_surface_frame(&mut approval);
    }

    assert!(requests.has_reason(Reason::Modal));
    assert_eq!(requests.pending_reason_count(), 1);
    assert!(!requests.has_reason(Reason::Footer));
}
