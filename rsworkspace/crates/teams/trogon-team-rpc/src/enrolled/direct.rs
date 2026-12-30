//! Authenticated one-shot direct assignment from a trusted enrolled Peer.

#[cfg(test)]
mod tests;

use trogon_peer::{CollaborationRef, IdempotencyKey, MessageId, PeerId};
use trogon_peer_context::MAX_MESSAGE_BYTES;
use trogon_peer_nats::PeerRpcClient;
use trogon_team_nats::TrustedTeamSessionRuntime;
use trogonai_proto::peers::v1alpha1::{
    AttachmentRef, MessageStatus, SendRequest, SendResponse, StatusRequest, StatusResponse,
};

use super::{TrustedPeerRun, TrustedPeerRunError, enrollment_identity};
use crate::connector::{ExpectedAssignment, ExpectedReply};

/// Identify a prior direct send without retaining its private text.
///
/// Carries the reviewer binding, request key and exact content size only.
/// Never holds assignment text.
#[derive(Clone)]
pub struct DirectRecovery {
    reviewer: PeerId,
    tenant: String,
    team: String,
    collaboration: String,
    key: IdempotencyKey,
    content_size_bytes: usize,
}

impl std::fmt::Debug for DirectRecovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectRecovery").finish_non_exhaustive()
    }
}

impl DirectRecovery {
    /// Use the reviewer's authenticated runtime assignment without assignment
    /// text. The Team service checks both live bindings and current
    /// authorization when status is resolved.
    pub fn for_session(
        target: &TrustedTeamSessionRuntime,
        request_key: &str,
        content_size_bytes: usize,
    ) -> Result<Self, TrustedPeerRunError> {
        if !(1..=MAX_MESSAGE_BYTES).contains(&content_size_bytes) {
            return Err(TrustedPeerRunError::Assignment);
        }
        target.validate().map_err(|_| TrustedPeerRunError::Assignment)?;
        let identity = enrollment_identity(target).map_err(|_| TrustedPeerRunError::Assignment)?;
        let key = IdempotencyKey::new(request_key).map_err(|_| TrustedPeerRunError::Assignment)?;
        require_direct_key(&key)?;
        Ok(Self {
            reviewer: identity.peer_id().clone(),
            tenant: target.tenant_id.clone(),
            team: target.team_id.clone(),
            collaboration: target.collaboration_ref.clone(),
            key,
            content_size_bytes,
        })
    }

    /// Original request key for protected owner storage. Never log this value.
    pub fn request_key(&self) -> &str {
        self.key.as_str()
    }

    /// UTF-8 length to check against the original receipt.
    pub fn content_size_bytes(&self) -> usize {
        self.content_size_bytes
    }

    /// Peer identity derived from the authenticated reviewer mapping.
    pub fn reviewer(&self) -> &PeerId {
        &self.reviewer
    }

    pub(super) fn require_scope(&self, run: &TrustedPeerRun) -> Result<(), TrustedPeerRunError> {
        if run.identity.owner().tenant().as_str() != self.tenant
            || run.team.value.as_deref() != Some(&self.team)
            || run.collaboration.as_str() != self.collaboration
        {
            return Err(TrustedPeerRunError::Assignment);
        }
        Ok(())
    }

    /// Resolve a prior direct send from Peer status without sending again.
    ///
    /// Looks up the assignment key only. Never waits for enrollment or calls
    /// `send`. Accepts only an exact direct request receipt that still has a
    /// pending, unacknowledged managed reply.
    pub(super) async fn recovery_pin(
        &self,
        rpc: &PeerRpcClient,
        attachment: &AttachmentRef,
    ) -> Result<(ExpectedReply, MessageId), TrustedPeerRunError> {
        let status = rpc
            .status(&StatusRequest {
                attachment_ref: attachment.clone().into(),
                idempotency_key: Some(self.key.as_str().to_owned()),
            })
            .await
            .map_err(|_| TrustedPeerRunError::Run)?;
        accept_recovery_receipt(
            attachment,
            &self.reviewer,
            &self.collaboration,
            self.content_size_bytes,
            &status,
        )
    }
}

/// One directed request to an independently assigned reviewer. Only the
/// owner resolves the mapping. Never use a display name or an inbound prompt.
#[derive(Clone)]
pub struct DirectAssignment {
    recovery: DirectRecovery,
    wait_for_enrollment: bool,
    text: String,
}

impl std::fmt::Debug for DirectAssignment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectAssignment").finish_non_exhaustive()
    }
}

impl DirectAssignment {
    /// Use the reviewer's authenticated runtime assignment. The Team service
    /// checks both live bindings and current authorization at send time.
    pub fn for_session(
        target: &TrustedTeamSessionRuntime,
        request_key: &str,
        text: String,
    ) -> Result<Self, TrustedPeerRunError> {
        let text = require_assignment_text(text)?;
        Ok(Self {
            recovery: DirectRecovery::for_session(target, request_key, text.len())?,
            wait_for_enrollment: false,
            text,
        })
    }

    /// Retain the request coordinates before sending this assignment.
    #[must_use]
    pub fn recovery(&self) -> DirectRecovery {
        self.recovery.clone()
    }

    /// Start the sender concurrently with a fresh receiver. Poll only the
    /// exact enrolled Peer until it advertises autonomous delivery. The send
    /// still requires current service authorization.
    #[must_use]
    pub fn when_enrolled(mut self) -> Self {
        self.wait_for_enrollment = true;
        self
    }

    /// Check only the common scope and distinct destination and source pins.
    /// This cannot prove either pin matches its intended worker. Compare
    /// [`TrustedPeerRun::handoff_route`] on both sides after resolving inventory.
    pub fn shares_route_with(&self, expected: &ExpectedAssignment) -> bool {
        self.recovery.tenant == expected.tenant
            && self.recovery.team == expected.team
            && self.recovery.collaboration == expected.collaboration
            && self.recovery.reviewer != expected.sender
    }

    pub(super) fn require_scope(&self, run: &TrustedPeerRun) -> Result<(), TrustedPeerRunError> {
        self.recovery.require_scope(run)
    }
}

/// Opaque directed route for comparing two verified enrollment mappings.
/// Contains no assignment text, request key or connection credentials.
#[derive(Clone, Eq, PartialEq)]
pub struct HandoffRoute {
    sender: PeerId,
    recipient: PeerId,
    tenant: String,
    team: String,
    collaboration: CollaborationRef,
}

impl TrustedPeerRun {
    /// Derive both endpoints from this run's verified identity and its
    /// opposite pin. A recovery or an unpinned run cannot start a pair.
    pub fn handoff_route(&self) -> Result<HandoffRoute, TrustedPeerRunError> {
        let own = self.identity.peer_id();
        let (sender, recipient) = match (&self.sender, &self.assignment) {
            (Some(Sender::Direct(request)), None) => (own, request.recovery.reviewer()),
            (None, Some(expected)) => (&expected.sender, own),
            _ => return Err(TrustedPeerRunError::Assignment),
        };
        Ok(HandoffRoute {
            sender: sender.clone(),
            recipient: recipient.clone(),
            tenant: self.identity.owner().tenant().as_str().to_owned(),
            team: self.team.value.clone().ok_or(TrustedPeerRunError::Assignment)?,
            collaboration: self.collaboration.clone(),
        })
    }
}

#[derive(Clone, Debug)]
pub(super) enum Sender {
    Accepted(ExpectedReply),
    Direct(DirectAssignment),
}

impl Sender {
    pub(super) fn reviewer(&self) -> &PeerId {
        match self {
            Self::Accepted(pin) => &pin.reviewer,
            Self::Direct(assignment) => assignment.recovery.reviewer(),
        }
    }

    pub(super) async fn pin(
        &self,
        rpc: &PeerRpcClient,
        attachment: &AttachmentRef,
    ) -> Result<ExpectedReply, TrustedPeerRunError> {
        let request = match self {
            Self::Accepted(pin) => return Ok(pin.clone()),
            Self::Direct(request) => request,
        };
        if request.wait_for_enrollment {
            crate::connector::await_receiver(rpc, attachment, request.recovery.reviewer())
                .await
                .map_err(|_| TrustedPeerRunError::Run)?;
        }
        let wire = SendRequest {
            attachment_ref: attachment.clone().into(),
            recipient_peer_id: Some(request.recovery.reviewer.as_str().to_owned()),
            idempotency_key: Some(request.recovery.key.as_str().to_owned()),
            text: Some(request.text.clone()),
            ..Default::default()
        };
        let response = rpc.send(&wire).await.map_err(|_| TrustedPeerRunError::Run)?;
        let pin = accept_direct_receipt(
            attachment,
            request.recovery.reviewer(),
            &request.recovery.collaboration,
            request.text.len(),
            &response,
        )?;
        // A repeated request key can return the original acceptance even
        // after its reply was consumed. Do not wait on an empty inbox.
        let status = rpc
            .status(&StatusRequest {
                attachment_ref: attachment.clone().into(),
                idempotency_key: wire.idempotency_key,
            })
            .await
            .map_err(|_| TrustedPeerRunError::Run)?;
        require_pending(&response, &status)?;
        Ok(pin)
    }
}

fn require_assignment_text(text: String) -> Result<String, TrustedPeerRunError> {
    if text.trim().is_empty() || text.len() > MAX_MESSAGE_BYTES {
        return Err(TrustedPeerRunError::Assignment);
    }
    Ok(text)
}

fn require_direct_key(key: &IdempotencyKey) -> Result<(), TrustedPeerRunError> {
    if key.as_str().starts_with("managed-reply-") {
        return Err(TrustedPeerRunError::Assignment);
    }
    Ok(())
}

/// Accept only an immediate direct receipt for this sender and reviewer.
fn accept_direct_receipt(
    attachment: &AttachmentRef,
    reviewer: &PeerId,
    collaboration: &str,
    bytes: usize,
    response: &SendResponse,
) -> Result<ExpectedReply, TrustedPeerRunError> {
    if response.queued_until_ms.is_some() {
        return Err(TrustedPeerRunError::Run);
    }
    let message = response.message.as_option().ok_or(TrustedPeerRunError::Run)?;
    if message.recipient_peer_id.as_deref() != Some(reviewer.as_str())
        || message.sender_peer_id != attachment.peer_id
        || attachment.peer_id.as_deref().is_none_or(str::is_empty)
        || message.reply_to_message_id.is_some()
        || message.collaboration_ref.as_deref() != Some(collaboration)
        || message.content_size_bytes.map(|len| len as usize) != Some(bytes)
    {
        return Err(TrustedPeerRunError::Run);
    }
    let original = message
        .message_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or(TrustedPeerRunError::Run)?;
    let original = MessageId::new(original).map_err(|_| TrustedPeerRunError::Run)?;
    Ok(ExpectedReply {
        original,
        reviewer: reviewer.clone(),
    })
}

/// Accept a status lookup that still has an unacked managed reply for this
/// exact direct request. Never invents a send.
fn accept_recovery_receipt(
    attachment: &AttachmentRef,
    reviewer: &PeerId,
    collaboration: &str,
    bytes: usize,
    status: &StatusResponse,
) -> Result<(ExpectedReply, MessageId), TrustedPeerRunError> {
    let sent = SendResponse {
        message: status.message.clone(),
        queued_until_ms: status.queued_until_ms,
    };
    let pin = accept_direct_receipt(attachment, reviewer, collaboration, bytes, &sent)?;
    let reply = require_managed_reply_progress(&sent, status)?.ok_or(TrustedPeerRunError::Run)?;
    Ok((pin, reply))
}

fn require_pending(sent: &SendResponse, status: &StatusResponse) -> Result<(), TrustedPeerRunError> {
    require_managed_reply_progress(sent, status).map(|_| ())
}

/// Shared status shape for a live direct request. `None` means no managed
/// reply has been recorded yet; `Some` is a pending unacknowledged reply id.
fn require_managed_reply_progress(
    sent: &SendResponse,
    status: &StatusResponse,
) -> Result<Option<MessageId>, TrustedPeerRunError> {
    if !sent.message.is_set()
        || status.message != sent.message
        || status.queued_until_ms.is_some()
        || status.work_status.is_some()
        || status.request_batch.is_set()
        || !matches!(
            status.status.and_then(|s| s.as_known()),
            Some(
                MessageStatus::MESSAGE_STATUS_ACCEPTED
                    | MessageStatus::MESSAGE_STATUS_INTAKE_RECORDED
                    | MessageStatus::MESSAGE_STATUS_BATCH_PREPARED
                    | MessageStatus::MESSAGE_STATUS_APPLICATION_ACKNOWLEDGED
            )
        )
    {
        return Err(TrustedPeerRunError::Run);
    }
    match (status.managed_reply_id.as_deref(), status.managed_reply_acknowledged) {
        (None, None) => Ok(None),
        (Some(id), Some(false)) => Ok(Some(MessageId::new(id).map_err(|_| TrustedPeerRunError::Run)?)),
        (Some(id), Some(true)) => {
            MessageId::new(id).map_err(|_| TrustedPeerRunError::Run)?;
            Err(TrustedPeerRunError::ReplyAcknowledged)
        }
        _ => Err(TrustedPeerRunError::Run),
    }
}
