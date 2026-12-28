//! An inbox presentation can settle the sender outbox before the last claim
//! expires. Inspect retained private requests independently of delivery retries.
use std::num::NonZeroU64;

use super::{Error, Host, Member, PrivateWorkFailure, WorkPhase, datetime_from_timestamp, work};
use crate::handoff::{constants::MESSAGE_LIMIT, directory::Directory};
use trogon_decider_runtime::PrincipalKind;
use trogon_team::{CancelWork, PRIVATE_WORK_ATTEMPT_LIMIT, UnixMillis};
use trogonai_proto::peers::v1alpha1::MessageMetadata;

impl Host {
    pub(in crate::handoff) async fn reconcile_private_work(
        &self,
        directory: &Directory,
        sender: &Member,
        round: usize,
    ) -> Result<(), Error> {
        if self.coordination.is_none() {
            return Ok(());
        }
        let requests: Vec<_> = sender
            .history
            .state()
            .outbox
            .iter()
            .filter(|entry| entry.private_role.is_set())
            .collect();
        if requests.is_empty() {
            return Ok(());
        }
        let start = round.wrapping_mul(MESSAGE_LIMIT) % requests.len();
        let mut result = Ok(());
        for entry in requests
            .iter()
            .cycle()
            .skip(start)
            .take(MESSAGE_LIMIT.min(requests.len()))
        {
            let message = entry.message.as_option().ok_or(Error::InvalidHistory)?;
            let target = message.recipient_peer_id.as_deref().ok_or(Error::InvalidHistory)?;
            let Some(recipient) = directory.target(target) else {
                continue;
            };
            if let Err(error) = self.close_private_work(sender, recipient, message).await {
                result = Err(error);
            }
        }
        result
    }

    async fn close_private_work(
        &self,
        sender: &Member,
        recipient: &Member,
        message: &MessageMetadata,
    ) -> Result<(), Error> {
        let owner = self.coordination.as_ref().ok_or(Error::InvalidHistory)?;
        if sender.binding.team != recipient.binding.team
            || sender.binding.collaboration != recipient.binding.collaboration
            || message.sender_peer_id.as_deref() != Some(sender.id().as_str())
            || message.reply_to_message_id.is_some()
        {
            return Err(Error::InvalidHistory);
        }
        let id = message.message_id.as_deref().ok_or(Error::InvalidHistory)?;
        let Some(view) = self.verified_work(recipient, id).await? else {
            return Ok(());
        };
        let observed = chrono::Utc::now();
        let now = UnixMillis::new(observed.timestamp_millis().try_into().map_err(|_| Error::Unavailable)?);
        let expires = datetime_from_timestamp(message.expires_at.as_option().ok_or(Error::InvalidHistory)?)
            .map_err(|_| Error::InvalidHistory)?;
        let revision = view.revision().and_then(NonZeroU64::new).ok_or(Error::InvalidHistory)?;
        let exhausted = matches!(view.phase(), WorkPhase::Claimed { fencing_token, expires_at, .. }
            if fencing_token.get() >= PRIVATE_WORK_ATTEMPT_LIMIT && *expires_at <= now);
        // Terminal Peer receipts are immutable. A blocked route, missing grant,
        // operator pause or a transient read failure is not a delivery failure.
        let failure = if exhausted {
            PrivateWorkFailure::RetriesExhausted
        } else if delivery_failed(recipient.delivery_status(id), observed, expires) {
            PrivateWorkFailure::DeliveryFailed
        } else {
            return Ok(());
        };
        let command = match view.phase() {
            WorkPhase::Offered { .. } => CancelWork::offered(view.stream.clone(), revision, now),
            WorkPhase::Claimed {
                fencing_token, caller, ..
            } => CancelWork::claimed(view.stream.clone(), revision, *fencing_token, caller.clone(), now),
            WorkPhase::Cancelled { .. } | WorkPhase::Completed { .. } => return Ok(()),
            WorkPhase::Missing => return Err(Error::InvalidHistory),
        };
        // A concurrent completion or renewal wins via the stream revision.
        // Recheck identity under admission before appending a service decision.
        let _guard = owner.admission.lock().await;
        if self.binding(sender.binding.identity.owner()).await? != sender.binding
            || self.binding(recipient.binding.identity.owner()).await? != recipient.binding
        {
            return Err(Error::Denied);
        }
        owner
            .tasks
            .clone()
            .with_headers(super::super::audit(PrincipalKind::Service, "team-private-offers")?)
            .cancel(command.with_private_failure(failure))
            .await
            .map_err(work::rejected)?;
        Ok(())
    }
}

fn delivery_failed(status: &str, now: chrono::DateTime<chrono::Utc>, deadline: chrono::DateTime<chrono::Utc>) -> bool {
    matches!(status, "expired" | "unavailable") || now >= deadline
}

#[cfg(test)]
mod tests;
