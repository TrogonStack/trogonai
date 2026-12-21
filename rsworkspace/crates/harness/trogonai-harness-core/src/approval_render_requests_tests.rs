use super::*;

#[test]
fn approval_requests_map_to_coalesced_modal_render_work() {
    let mut requests = RenderRequestState::default();

    {
        let mut approval = ApprovalRenderRequests::new(&mut requests);
        approval.request_approval_frame();
        approval.request_approval_frame();
    }

    assert!(requests.has_reason(Reason::Modal));
    assert_eq!(requests.pending_reason_count(), 1);
    assert!(!requests.has_reason(Reason::Footer));
}
