use crate::{
    peer_access::PeerAccess,
    peer_application::{ApplicationResult, PeerApplication},
    peer_application_error::PeerApplicationError,
    peer_clock::PeerClock,
    peer_operation::PeerOperation,
    scoped_peer_store::ScopedPeerStore,
};
use trogon_decider_runtime::{CommandAuthorizer, CommandError, StreamAppend, StreamRead};
use trogon_peer::{
    AcceptedMessage, AuthoritativeReceipt, DisposeMessage, MessageError, MessageId, PeerId, SettleMessage,
    TerminalDisposition, TrustedPeerOwner,
};
use trogonai_proto::peers::v1alpha1 as proto;

impl<S, P, C, Content, Cache, Ids, Catalog> PeerApplication<S, P, C, Content, Cache, Ids, Catalog>
where
    S: StreamRead<PeerId> + StreamAppend<PeerId> + ScopedPeerStore,
    P: CommandAuthorizer<PeerAccess>
        + CommandAuthorizer<DisposeMessage>
        + CommandAuthorizer<SettleMessage>
        + Send
        + Sync,
    C: PeerClock,
{
    /// Settles a trusted managed-human cancellation for one sender obligation.
    ///
    /// The parent host must verify durable cancellation and scope before invoking this.
    /// Cancellation never opens message content and does not require a live recipient.
    pub async fn cancel_pending(
        &self,
        owner: &TrustedPeerOwner,
        sender: &PeerId,
        id: &MessageId,
    ) -> ApplicationResult<(), S> {
        self.authorize(owner, sender, PeerOperation::Cancel)?;
        let history = self.load(owner, sender).await?;
        if history.enrollment.caller_id.as_deref() != Some(owner.caller().as_str()) {
            return Err(PeerApplicationError::Scope);
        }
        if let Some(entry) = history
            .outbox
            .iter()
            .find(|entry| entry.message.message_id.as_deref() == Some(id.as_str()))
        {
            if let Some(settlement) = entry.settlement.as_option() {
                return match settlement.outcome.and_then(|outcome| outcome.as_known()) {
                    Some(proto::PreparationOutcome::PREPARATION_OUTCOME_CANCELLED) => Ok(()),
                    Some(proto::PreparationOutcome::PREPARATION_OUTCOME_BATCH_PREPARED) => {
                        Err(PeerApplicationError::Scope)
                    }
                    _ => Err(PeerApplicationError::Scope),
                };
            }
        }
        let evidence = AcceptedMessage::from_sender_history(&history, id)?;
        let recipient = evidence.recipient().clone();
        self.authorize(owner, &recipient, PeerOperation::ReadPeer)?;
        let target = self.load(owner, &recipient).await?;
        if target.collaboration() != history.collaboration() {
            return Err(PeerApplicationError::Scope);
        }
        if let Some(receipt) = target
            .dispositions
            .iter()
            .find(|receipt| receipt.message_id.as_deref() == Some(id.as_str()))
        {
            match receipt.outcome.and_then(|outcome| outcome.as_known()) {
                Some(proto::PreparationOutcome::PREPARATION_OUTCOME_CANCELLED) => {}
                Some(proto::PreparationOutcome::PREPARATION_OUTCOME_BATCH_PREPARED) => {
                    return Err(PeerApplicationError::Scope);
                }
                _ => return Err(PeerApplicationError::Scope),
            }
        } else {
            let observed_at = self.clock.now();
            match self
                .execute_message(
                    owner,
                    &DisposeMessage::new(evidence, TerminalDisposition::Cancelled, observed_at),
                )
                .await
            {
                Ok(_) => {}
                Err(PeerApplicationError::Message(CommandError::Decide(MessageError::AlreadyDisposed(receipt)))) => {
                    match receipt.outcome.and_then(|outcome| outcome.as_known()) {
                        Some(proto::PreparationOutcome::PREPARATION_OUTCOME_CANCELLED) => {}
                        Some(proto::PreparationOutcome::PREPARATION_OUTCOME_BATCH_PREPARED) => {
                            return Err(PeerApplicationError::Scope);
                        }
                        _ => return Err(PeerApplicationError::Scope),
                    }
                }
                Err(error) => return Err(error),
            }
        }
        let winner = self.load(owner, &recipient).await?;
        let receipt = AuthoritativeReceipt::from_recipient_history(&winner, id)?;
        match self
            .execute_message(owner, &SettleMessage::new(sender.clone(), receipt))
            .await
        {
            Ok(_) | Err(PeerApplicationError::Message(CommandError::Decide(MessageError::AlreadySettled(_)))) => Ok(()),
            Err(error) => Err(error),
        }
    }
}
