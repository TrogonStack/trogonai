//! Presentation hook for approval input.

/// Presentation effect required after approval input changes visible state.
pub trait ApprovalFrameRequester {
    /// Requests a frame for whichever approval surface currently owns input.
    fn request_approval_frame(&mut self);
}
