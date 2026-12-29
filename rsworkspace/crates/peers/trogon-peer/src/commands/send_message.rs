use super::domain::*;
use super::state::PeerState;
use super::{EvolveError, MessageError, state};
use chrono::{DateTime, Utc};
use trogon_decider::{Decider, Decision, WritePrecondition};
use trogonai_proto::peers::v1alpha1::PeerEvent;
#[derive(Debug, Clone)]
pub struct SendMessage {
    pub(crate) owner: TrustedPeerOwner,
    pub(crate) attachment: AttachmentRef,
    pub(crate) key: IdempotencyKey,
    pub(crate) message_id: MessageId,
    pub(crate) recipient: PeerId,
    pub(crate) collaboration: CollaborationRef,
    pub(crate) content: TrustedContent,
    pub(crate) reply_to: Option<MessageId>,
    pub(crate) private_role: Option<PrivateRoleTarget>,
    pub(crate) now: DateTime<Utc>,
    retry_fingerprint: Option<(u32, ContentSemanticFingerprint)>,
}
impl SendMessage {
    pub fn owner(&self) -> &TrustedPeerOwner {
        &self.owner
    }
    pub fn attachment(&self) -> &AttachmentRef {
        &self.attachment
    }
    pub fn recipient(&self) -> &PeerId {
        &self.recipient
    }
    pub fn collaboration(&self) -> &CollaborationRef {
        &self.collaboration
    }
    pub fn content(&self) -> &TrustedContent {
        &self.content
    }
    pub fn private_role(&self) -> Option<&PrivateRoleTarget> {
        self.private_role.as_ref()
    }
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        owner: TrustedPeerOwner,
        attachment: AttachmentRef,
        key: IdempotencyKey,
        message_id: MessageId,
        recipient: PeerId,
        collaboration: CollaborationRef,
        content: TrustedContent,
        reply_to: Option<MessageId>,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            owner,
            attachment,
            key,
            message_id,
            recipient,
            collaboration,
            content,
            reply_to,
            private_role: None,
            now,
            retry_fingerprint: None,
        }
    }
    pub fn with_private_role(mut self, private_role: PrivateRoleTarget) -> Self {
        self.private_role = Some(private_role);
        self
    }
    /// Compare a resubmission with accepted content. A missing key cannot create a new message.
    pub fn with_retry_fingerprint(mut self, size: u32, fingerprint: ContentSemanticFingerprint) -> Self {
        self.retry_fingerprint = Some((size, fingerprint));
        self
    }

    /// Check a new message against the sender's current limits before sealing.
    /// The decision checks them again after any concurrent writes.
    pub fn check_sender_limits(state: &PeerState, submitted_size: u32, now: DateTime<Utc>) -> Result<(), MessageError> {
        let mut bytes = u64::from(submitted_size);
        let mut pending = 0;
        for entry in state.outbox.iter().filter(|entry| !entry.settlement.is_set()) {
            pending += 1;
            bytes += u64::from(entry.message.content_size_bytes.unwrap_or(0));
        }
        if pending >= 16 || bytes > 32768 {
            return Err(MessageError::SenderCapacity);
        }
        let mut recent = 0;
        for entry in &state.outbox {
            let accepted = state::read_time(entry.message.accepted_at.as_option(), "accepted_at")?;
            if accepted > now {
                return Err(MessageError::Guard(super::HeartbeatError::ClockRegression));
            }
            if now - accepted < chrono::Duration::seconds(60) {
                recent += 1;
            }
        }
        if recent >= 10 {
            return Err(MessageError::RateLimited);
        }
        Ok(())
    }
}
impl Decider for SendMessage {
    type StreamId = PeerId;
    type State = PeerState;
    type Event = PeerEvent;
    type DecideError = MessageError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &PeerId {
        self.attachment.peer_id()
    }
    fn decide(state: &PeerState, command: &Self) -> Result<Decision<Self>, MessageError> {
        super::heartbeat::guard_live_attachment(state, &command.owner, &command.attachment, command.now)?;
        let enrollment = state.enrollment.as_option().ok_or(EvolveError::MissingEnrollment)?;
        if state.replies_to_retired(command.key.as_str(), command.reply_to.as_ref().map(MessageId::as_str)) {
            return Err(MessageError::AlreadyRetired);
        }
        if command.private_role.is_some() && command.reply_to.is_some() {
            return Err(MessageError::InvalidTransition);
        }
        if let Some((size, fingerprint)) = &command.retry_fingerprint
            && (*size != command.content.size || fingerprint != &command.content.semantic_fingerprint)
        {
            return Err(MessageError::Conflict);
        }
        let mut message = trogonai_proto::peers::v1alpha1::MessageMetadata {
            message_id: Some(command.message_id.as_str().to_owned()),
            sender_peer_id: Some(command.attachment.peer_id().to_string()),
            recipient_peer_id: Some(command.recipient.to_string()),
            collaboration_ref: Some(command.collaboration.as_str().to_owned()),
            content_ref: command.content.reference.to_claim_check().into(),
            content_size_bytes: Some(command.content.size),
            semantic_fingerprint: command.content.semantic_fingerprint.to_wire().into(),
            reply_to_message_id: command.reply_to.as_ref().map(|id| id.as_str().to_owned()),
            ..Default::default()
        };
        let digest = super::message_rules::semantic_digest(&message)?;
        for old in &state.outbox {
            let parsed = super::message_rules::outbox_entry(old)?;
            if old.idempotency_key.as_deref() == Some(command.key.as_str()) {
                if parsed.private_role.as_ref() != command.private_role.as_ref() {
                    return Err(MessageError::Conflict);
                }
                return if old.semantic_digest.as_deref() == Some(digest.as_slice()) {
                    Err(MessageError::AlreadyAccepted(Box::new(old.clone())))
                } else {
                    Err(MessageError::Conflict)
                };
            }
        }
        if command.retry_fingerprint.is_some() {
            return Err(MessageError::Conflict);
        }
        if enrollment.collaboration_ref.as_deref() != Some(command.collaboration.as_str()) {
            return Err(MessageError::CollaborationMismatch);
        }
        let expires = command
            .now
            .checked_add_signed(chrono::Duration::hours(1))
            .ok_or(EvolveError::InvalidMessageTransition)?;
        if command.now.timestamp_subsec_nanos() >= 1_000_000_000 {
            return Err(EvolveError::TimestampRange { field: "accepted_at" }.into());
        }
        message.accepted_at = buffa::MessageField::some(trogonai_proto::convert::timestamp_from_datetime(&command.now));
        message.expires_at = buffa::MessageField::some(trogonai_proto::convert::timestamp_from_datetime(&expires));
        super::message_rules::metadata(&message)?;
        if state
            .outbox
            .iter()
            .any(|old| old.message.message_id == message.message_id)
        {
            return Err(MessageError::Conflict);
        }
        Self::check_sender_limits(state, command.content.size, command.now)?;
        Ok(Decision::event(PeerEvent {
            event: Some(
                trogonai_proto::peers::v1alpha1::PeerMessageAccepted {
                    entry: buffa::MessageField::some(trogonai_proto::peers::v1alpha1::OutboxEntry {
                        idempotency_key: Some(command.key.as_str().to_owned()),
                        semantic_digest: Some(digest),
                        message: buffa::MessageField::some(message),
                        private_role: command
                            .private_role
                            .as_ref()
                            .map(|role| buffa::MessageField::some(role.to_proto()))
                            .unwrap_or_default(),
                        ..Default::default()
                    }),
                }
                .into(),
            ),
        }))
    }
}
