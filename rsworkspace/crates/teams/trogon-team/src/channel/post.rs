use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::domain::{ChannelPrincipal, ChannelStreamId, IdempotencyKey, MessageId, SealedPayloadRef};
use super::events::{ChannelEvent, MessagePosted};
use super::state::HistoryAdmission;
use super::{ChannelError, ChannelState};

/// Appends an immutable sealed payload reference from a stable sender.
#[derive(Debug, Clone)]
pub struct PostToChannel {
    channel: ChannelStreamId,
    expected_revision: NonZeroU64,
    sender: ChannelPrincipal,
    message_id: MessageId,
    dedup_key: IdempotencyKey,
    payload: SealedPayloadRef,
    reply_to: Option<MessageId>,
    mentions: Vec<ChannelPrincipal>,
}

impl PostToChannel {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        channel: ChannelStreamId,
        expected_revision: NonZeroU64,
        sender: ChannelPrincipal,
        message_id: MessageId,
        dedup_key: IdempotencyKey,
        payload: SealedPayloadRef,
        reply_to: Option<MessageId>,
        mentions: Vec<ChannelPrincipal>,
    ) -> Self {
        Self {
            channel,
            expected_revision,
            sender,
            message_id,
            dedup_key,
            payload,
            reply_to,
            mentions,
        }
    }

    pub fn channel(&self) -> &ChannelStreamId {
        &self.channel
    }

    pub fn sender(&self) -> &ChannelPrincipal {
        &self.sender
    }

    pub fn message_id(&self) -> &MessageId {
        &self.message_id
    }

    pub fn dedup_key(&self) -> &IdempotencyKey {
        &self.dedup_key
    }

    pub fn payload(&self) -> &SealedPayloadRef {
        &self.payload
    }

    pub fn reply_to(&self) -> Option<&MessageId> {
        self.reply_to.as_ref()
    }

    pub fn mentions(&self) -> &[ChannelPrincipal] {
        &self.mentions
    }

    pub fn expected_revision(&self) -> NonZeroU64 {
        self.expected_revision
    }

    /// Shared history-capacity decision for a prospective post.
    ///
    /// Hosts call this before sealing durable plaintext so a known reserve breach
    /// never writes vault content. [`Decider::decide`] uses the same check on commit.
    pub fn admit(
        state: &ChannelState,
        channel: &ChannelStreamId,
        expected_revision: NonZeroU64,
    ) -> Result<u64, ChannelError> {
        state.next_revision(channel, expected_revision, HistoryAdmission::Post)
    }
}

impl Decider for PostToChannel {
    type StreamId = ChannelStreamId;
    type State = ChannelState;
    type Event = ChannelEvent;
    type DecideError = ChannelError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.channel
    }

    fn decide(state: &ChannelState, command: &Self) -> Result<Decision<Self>, ChannelError> {
        state.require_open(&command.channel)?;
        state.prepare_post(
            &command.sender,
            &command.message_id,
            &command.dedup_key,
            &command.payload,
            command.reply_to.as_ref(),
            &command.mentions,
        )?;
        let revision = Self::admit(state, &command.channel, command.expected_revision)?;
        Ok(Decision::event(ChannelEvent::Posted(MessagePosted {
            scope: command.channel.scope().clone(),
            revision,
            message_id: command.message_id.clone(),
            sender: command.sender.clone(),
            payload: command.payload.clone(),
            reply_to: command.reply_to.clone(),
            mentions: command.mentions.clone(),
            dedup_key: command.dedup_key.clone(),
        })))
    }
}
