//! The live permission gate, lent to a host that walks a search root.
//!
//! The gate admits a search by the root the call names. A rule can still deny
//! something below that root (`{"*":"allow","private/**":"deny"}`), and the
//! native search asks the gate about every file it opens for exactly that
//! reason. A host search walks in its own process or thread, away from the
//! gate, so it gets this handle instead: each file it is about to read is sent
//! back to the call that holds the gate, judged there as the native search
//! judges it, and the answer returned.
//!
//! The gate is borrowed for the length of one call, so it cannot travel with
//! the invocation itself. The handle is a channel instead, and the call answers
//! it while it waits on the host. A handle whose call has ended denies
//! everything, so a judge that outlives its gate fails closed.

use std::future::Future;

use futures_channel::{mpsc, oneshot};
use futures_util::StreamExt as _;
use trogonai_harness_contracts::{
    PermissionGate, ToolContext, ToolSpec,
    permission::{ResolvedReadDecision, ResolvedReadTarget},
};

use crate::read_access::ReadRootAuthorization;

mod constants;
use constants::QUESTION_BUFFER;

/// Asks the call's live permission gate whether one file below an admitted
/// search root may be read.
#[derive(Clone)]
pub struct SearchReadJudge {
    requests: mpsc::Sender<Question>,
}

struct Question {
    target: ResolvedReadTarget,
    answer: oneshot::Sender<bool>,
}

impl std::fmt::Debug for SearchReadJudge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SearchReadJudge")
            .field("open", &!self.requests.is_closed())
            .finish()
    }
}

impl SearchReadJudge {
    /// A judge for one call, and the work that answers it.
    ///
    /// `authorization` is what the admitted root settled for its descendants:
    /// a file that only needs approval may be read when the root's own
    /// approval covers it, as natively. The returned future never completes;
    /// the call runs it beside the host call and drops it when that ends.
    pub fn serve<'a>(
        gate: &'a dyn PermissionGate,
        spec: &'a ToolSpec,
        context: &'a ToolContext,
        authorization: ReadRootAuthorization,
    ) -> (Self, impl Future<Output = std::convert::Infallible> + 'a) {
        let (requests, mut questions) = mpsc::channel::<Question>(QUESTION_BUFFER);
        let answering = async move {
            while let Some(question) = questions.next().await {
                let permitted = permits(gate.resolved_read(spec, &question.target, context), authorization);
                // A host that stopped waiting has nothing to be told.
                let _ = question.answer.send(permitted);
            }
            std::future::pending().await
        };
        (Self { requests }, answering)
    }

    /// Whether the file the host holds may be read.
    ///
    /// Anything but a clear answer is a refusal: a judge whose call has ended,
    /// or a question the call dropped, denies.
    pub async fn permits(&self, target: ResolvedReadTarget) -> bool {
        let (answer, answered) = oneshot::channel();
        let mut requests = self.requests.clone();
        if std::future::poll_fn(|context| requests.poll_ready(context))
            .await
            .is_err()
        {
            return false;
        }
        if requests.try_send(Question { target, answer }).is_err() {
            return false;
        }
        answered.await.unwrap_or(false)
    }
}

/// The native search's answer for a file inside the admitted root.
fn permits(decision: ResolvedReadDecision, authorization: ReadRootAuthorization) -> bool {
    match decision {
        ResolvedReadDecision::Allow | ResolvedReadDecision::Unspecified => true,
        ResolvedReadDecision::NeedsApproval => authorization == ReadRootAuthorization::Descendants,
        ResolvedReadDecision::Deny | ResolvedReadDecision::Unsupported => false,
    }
}

#[cfg(test)]
mod tests;
