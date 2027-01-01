//! Asking a person, without knowing what does the asking.
//!
//! What is offered is a [`SessionGrant`], not a path beside a tool name. The
//! reference passes a permission name and a target string, and the target is a
//! pattern rather than a path: a directory tree for a file change, and a command
//! identity for the call. Naming it as the grant it would become is what
//! keeps a transport from writing an approval broader than the one shown.

use async_trait::async_trait;
use trogonai_harness_text::FileReview;
use trogonai_harness_types::ToolCall;

use crate::grant::SessionGrant;
use crate::prompt::PromptResponse;
use crate::request::PermissionRequest;

/// Why no answer came back.
///
/// Those are the two arms, because they are the two things a caller does about it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PromptFailedError {
    /// Nothing can show the question at the moment, so the call is refused for
    /// want of a permission rather than for anything the person said.
    #[error("no prompt can be shown right now")]
    Unavailable,
    /// The transport broke while asking.
    #[error("the prompt was not answered: {0}")]
    Broken(String),
}

/// The former name of [`PromptFailedError`].
pub type PromptFailed = PromptFailedError;

/// Shows a permission question and brings back the answer.
///
/// Object-safe, because admission holds one of these or none and must not know
/// which transport it is.
///
/// `?Send`, and no `Send + Sync` of its own, because the transport a child's
/// turn asks through holds that turn's runtime through an [`Rc`]. Requiring
/// either would put the runtime behind a lock that exists only to satisfy a
/// bound: nothing here is ever moved between threads, since the whole executor
/// is single-threaded.
///
/// [`Rc`]: std::rc::Rc
#[async_trait(?Send)]
pub trait Prompter {
    /// Asks, and waits for the answer.
    ///
    /// `review` is the diff a file change is shown beside, and `grant_offer` the
    /// rules a remembered answer would write. Both are context for the person,
    /// not inputs to the decision: a transport that cannot draw a diff or list
    /// grants ignores them and still returns a valid answer.
    async fn request(
        &self,
        request: PermissionRequest,
        call: &ToolCall,
        review: Option<&FileReview<'_>>,
        grant_offer: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailedError>;

    /// Asks about a file when the host may require another decision before saving a grant.
    ///
    /// Transports that commit grants before returning must check an Always answer first.
    /// If the check requests escalation, retire the question without saving its grant and
    /// return the answer to the ladder for the follow-up prompt.
    async fn request_with_grant_check(
        &self,
        request: PermissionRequest,
        call: &ToolCall,
        review: Option<&FileReview<'_>>,
        grant_offer: &[SessionGrant],
        _requires_escalation: &dyn Fn() -> bool,
    ) -> Result<PromptResponse, PromptFailedError> {
        self.request(request, call, review, grant_offer).await
    }

    /// Keeps a grant in whatever state the transport owns, if it owns any.
    ///
    /// A transport that does keep them is the one place a grant can outlive a single call
    /// without being written to a config file.
    async fn retain_grant(&self, grant: &SessionGrant) -> Result<bool, PromptFailedError> {
        let _ = grant;
        Ok(false)
    }
}

#[cfg(test)]
mod tests;
