//! Correlating an outbound ACP request with the client's eventual answer.
//!
//! A permission ask or an elicitation is a request the runtime sends to the client
//! while the client's own request (the prompt) is still open, so the answer
//! comes back on the same connection the question went out on. This is the
//! rendezvous: whoever is waiting for an answer awaits here, and the dispatch
//! loop that reads the client's response wakes it.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use futures_channel::oneshot;
use trogonai_harness_permissions::PromptAnswer;

use crate::jsonrpc::{Message, RequestId};
use crate::wire::v1::requests::parse_permission_decision;

mod constants;
use constants::LOCK_POISONED;
pub use constants::MAX_PENDING_OUTBOUND;

/// Which kind of outbound request a correlation id was reserved for.
///
/// [`OutboundRequests::await_response`] checks this against the kind the
/// waiter expects, so a permission id and an elicitation id can never be
/// confused even if a caller mixes them up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutboundKind {
    /// A tool permission question sent to the client.
    Permission,
    /// An MCP elicitation forwarded to the client.
    Elicitation,
    /// A host-provided tool call forwarded to the client.
    HostTool,
    /// A hosted turn checking for corrections before a model or tool call.
    HostedCheckpoint,
}

/// How a permission question ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionReply {
    /// The client chose an answer.
    Answered(PromptAnswer),
    /// The question was cancelled before the client answered.
    Cancelled,
    /// The client replied with an error or something unreadable.
    Failed,
}

impl PermissionReply {
    /// What the reply grants: anything but a clear yes is a refusal.
    #[must_use]
    pub const fn answer(self) -> PromptAnswer {
        match self {
            Self::Answered(answer) => answer,
            Self::Cancelled | Self::Failed => PromptAnswer::Deny,
        }
    }
}

/// What came back for an outbound request, or why nothing will.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OutboundResponse {
    /// The client's `result`, when it answered normally.
    pub result_json: Option<serde_json::Value>,
    /// The client's `error`, when it answered with one.
    pub error_json: Option<serde_json::Value>,
    /// Whether this was resolved by cancellation rather than an answer.
    pub cancelled: bool,
}

struct Pending {
    kind: OutboundKind,
    sender: Option<oneshot::Sender<OutboundResponse>>,
    receiver: Option<oneshot::Receiver<OutboundResponse>>,
}

/// A dropped waiter cannot collect an answer, even when the client sends it later.
struct Waiting<'a> {
    requests: &'a OutboundRequests,
    id: u64,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.requests.lock().pending.remove(&self.id);
    }
}

#[derive(Default)]
struct Inner {
    next_id: u64,
    pending: HashMap<u64, Pending>,
}

/// The correlation table for outbound requests still awaiting an answer.
pub struct OutboundRequests {
    inner: Mutex<Inner>,
}

impl Default for OutboundRequests {
    fn default() -> Self {
        Self::new()
    }
}

impl OutboundRequests {
    /// A table with no requests outstanding.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                next_id: 1,
                pending: HashMap::new(),
            }),
        }
    }

    #[expect(
        clippy::expect_used,
        reason = "a poisoned lock means another thread already panicked mid-update"
    )]
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().expect(LOCK_POISONED)
    }

    /// Reserves a correlation id for a new outbound request of `kind`.
    ///
    /// `None` when the table is already at [`MAX_PENDING_OUTBOUND`], or in the
    /// practically unreachable case that every `u64` up to `i64::MAX` has
    /// already been handed out.
    pub fn begin(&self, kind: OutboundKind) -> Option<u64> {
        let mut inner = self.lock();
        if inner.pending.len() >= MAX_PENDING_OUTBOUND || inner.next_id > i64::MAX as u64 {
            return None;
        }
        let id = inner.next_id;
        inner.next_id += 1;
        let (sender, receiver) = oneshot::channel();
        inner.pending.insert(
            id,
            Pending {
                kind,
                sender: Some(sender),
                receiver: Some(receiver),
            },
        );
        Some(id)
    }

    /// Awaits `id`'s answer, then removes and returns it.
    ///
    /// `None` when `id` is not outstanding (never reserved, already awaited
    /// by another caller, or reserved for a different [`OutboundKind`]), or
    /// when whoever held the sending half was dropped without answering.
    pub async fn await_response(&self, id: u64, kind: OutboundKind) -> Option<OutboundResponse> {
        let receiver = {
            let mut inner = self.lock();
            match inner.pending.get_mut(&id) {
                None => return None,
                Some(pending) if pending.kind != kind => return None,
                Some(pending) => pending.receiver.take()?,
            }
        };
        let _waiting = Waiting { requests: self, id };
        receiver.await.ok()
    }

    /// Records the client's answer to `id`, if something is still waiting on it.
    ///
    /// Returns `false`, delivering nothing, when `id` is unknown or already
    /// has an answer - the same request must not be answered twice.
    pub fn deliver(
        &self,
        id: u64,
        result_json: Option<serde_json::Value>,
        error_json: Option<serde_json::Value>,
    ) -> bool {
        let Some(sender) = self
            .lock()
            .pending
            .get_mut(&id)
            .and_then(|pending| pending.sender.take())
        else {
            return false;
        };
        let _ = sender.send(OutboundResponse {
            result_json,
            error_json,
            cancelled: false,
        });
        true
    }

    /// Resolves `id` as cancelled, unless it already has an answer.
    pub fn cancel(&self, id: u64) {
        Self::cancel_locked(&mut self.lock(), id);
    }

    fn cancel_locked(inner: &mut Inner, id: u64) {
        if let Some(sender) = inner.pending.get_mut(&id).and_then(|pending| pending.sender.take()) {
            let _ = sender.send(OutboundResponse {
                cancelled: true,
                ..OutboundResponse::default()
            });
        }
    }

    /// The ids of every request that has no answer yet, lowest first.
    #[must_use]
    pub fn pending_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self.lock().pending.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// Resolves every request that has no answer yet as cancelled.
    ///
    /// What a shutdown or a prompt cancellation does to release any waiter
    /// parked in [`Self::await_response`].
    pub fn cancel_all(&self) {
        let mut inner = self.lock();
        let ids: Vec<u64> = inner.pending.keys().copied().collect();
        for id in ids {
            Self::cancel_locked(&mut inner, id);
        }
    }

    /// Reserves a correlation id for a permission question sent to the client.
    pub fn begin_permission_request(&self) -> Option<u64> {
        self.begin(OutboundKind::Permission)
    }

    /// Awaits `id`'s permission question, then reads the answer.
    ///
    /// Every way this can fail to produce a clean answer - the id was
    /// cancelled, the client answered with an error, the client's `result`
    /// does not parse as one of the three permission answers - reads as
    /// [`PromptAnswer::Deny`], because a permission the runtime cannot make sense of
    /// is not one it can grant.
    #[must_use]
    pub async fn await_permission_decision(&self, id: u64) -> PromptAnswer {
        self.await_permission_reply(id).await.answer()
    }

    /// Waits for `id`'s permission answer and says how the wait ended, so a
    /// refusal can be told from a cancelled or unreadable reply.
    pub async fn await_permission_reply(&self, id: u64) -> PermissionReply {
        let Some(response) = self.await_response(id, OutboundKind::Permission).await else {
            return PermissionReply::Failed;
        };
        if response.cancelled {
            return PermissionReply::Cancelled;
        }
        if response.error_json.is_some() {
            return PermissionReply::Failed;
        }
        let Some(result) = response.result_json.as_ref() else {
            return PermissionReply::Failed;
        };
        if result.pointer("/outcome/outcome").and_then(serde_json::Value::as_str) == Some("cancelled") {
            return PermissionReply::Cancelled;
        }
        parse_permission_decision(result).map_or(PermissionReply::Failed, PermissionReply::Answered)
    }

    /// Resolves `id`'s permission question as cancelled.
    pub fn cancel_permission_request(&self, id: u64) {
        self.cancel(id);
    }

    /// Delivers the client's answer, when `msg` is one addressed to a
    /// numbered request rather than a request or notification of its own.
    pub fn deliver_client_response(&self, msg: &Message) -> bool {
        let Some(RequestId::Integer(value)) = &msg.id else {
            return false;
        };
        let Ok(id) = u64::try_from(*value) else {
            return false;
        };
        if id == 0 {
            return false;
        }
        self.deliver(id, msg.result.clone(), msg.error.clone())
    }
}

#[cfg(test)]
mod tests;
