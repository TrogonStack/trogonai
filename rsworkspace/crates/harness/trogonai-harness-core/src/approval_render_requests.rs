//! Composition of approval input with renderer frame requests.

use trogonai_harness_interaction::input_approval_runtime::ApprovalFrameRequester;
use trogonai_harness_render::render_request::{Reason, RenderRequestState};

/// Renderer-backed approval-frame requester.
pub struct ApprovalRenderRequests<'requests> {
    requests: &'requests mut RenderRequestState,
}

impl<'requests> ApprovalRenderRequests<'requests> {
    /// Binds approval input to the application's render-request state.
    #[must_use]
    pub const fn new(requests: &'requests mut RenderRequestState) -> Self {
        Self { requests }
    }
}

impl ApprovalFrameRequester for ApprovalRenderRequests<'_> {
    fn request_approval_frame(&mut self) {
        self.requests.request(Reason::Modal);
    }
}

#[cfg(test)]
#[path = "approval_render_requests_tests.rs"]
mod tests;
