use tokio::time::{MissedTickBehavior, interval};
use trogon_peer::MessageId;
use trogon_peer_service::WorkLimit;
use trogon_team_service::TeamServiceError as Error;

use super::{
    Host,
    constants::{MESSAGE_LIMIT, RECONCILE_INTERVAL},
    directory::{Directory, Member},
};

impl Host {
    pub(crate) async fn run(&self) {
        let mut ticks = interval(RECONCILE_INTERVAL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut round = 0_usize;
        loop {
            ticks.tick().await;
            if self.reconcile(round).await.is_err() {
                tracing::warn!("peer reconciliation incomplete, retrying durable obligations");
            }
            round = round.wrapping_add(1);
        }
    }

    pub(crate) async fn reconcile(&self, round: usize) -> Result<(), Error> {
        let directory = self.directory(None).await?;
        let mut result = self.reconcile_roles(&directory).await;
        for member in &directory.0 {
            if let Err(error) = self.reconcile_private_work(&directory, member, round).await {
                result = Err(error);
            }
            if let Err(error) = self.reconcile_sender(&directory, member, round).await {
                result = Err(error);
            }
        }
        result
    }

    async fn reconcile_sender(&self, directory: &Directory, member: &Member, round: usize) -> Result<(), Error> {
        let pending: Vec<_> = member
            .history
            .state()
            .outbox
            .iter()
            .filter(|entry| !entry.settlement.is_set())
            .collect();
        if pending.is_empty() {
            return Ok(());
        }
        let owner = member.binding.identity.owner();
        let service = self.application(directory.policy(&member.binding)?);
        let app = service.application();
        let mut result = Ok(());
        // This offset is only a fairness hint. On restart every outstanding obligation
        // comes from the sender history again, including accepted but unobserved writes.
        let start = round.wrapping_mul(MESSAGE_LIMIT) % pending.len();
        for entry in pending
            .iter()
            .cycle()
            .skip(start)
            .take(MESSAGE_LIMIT.min(pending.len()))
        {
            let target = entry
                .message
                .recipient_peer_id
                .as_deref()
                .ok_or(Error::InvalidHistory)?;
            let Some(recipient) = directory.target(target) else {
                continue;
            };
            if member.binding.team != recipient.binding.team
                || member.binding.collaboration != recipient.binding.collaboration
            {
                return Err(Error::InvalidHistory);
            }
            let id = MessageId::new(entry.message.message_id.as_deref().ok_or(Error::InvalidHistory)?)
                .map_err(|_| Error::InvalidHistory)?;
            // Serialize policy-backed offers with grant changes and claims.
            // Keep the same preparation guard from the human control check
            // through offer and delivery, including a pause or resume race.
            let _admission = match &self.coordination {
                Some(owner) if entry.private_role.is_set() && self.automatic_offers() => {
                    Some(owner.admission.lock().await)
                }
                _ => None,
            };
            let _gate = self.preparation.read().await;
            if self.binding(owner).await? != member.binding
                || self.binding(recipient.binding.identity.owner()).await? != recipient.binding
            {
                return Err(Error::Denied);
            }
            let control = self
                .controls
                .read(&self.project.value, &member.binding.team, id.as_str())
                .await
                .map_err(|_| Error::Unavailable)?;
            let delivered = match control.status.as_str() {
                "paused" | "awaiting_review" => continue,
                "cancelled" => app.cancel_pending(owner, member.id(), &id).await.map(|_| ()),
                // A blocked route suspends delivery. Cancellation above must still
                // settle the obligation without opening the encrypted message.
                "active" if !self.direct_allowed(&member.binding, &recipient.binding).await? => continue,
                "active" => {
                    if let Err(error) = self.offer_by_policy(member, recipient, entry).await {
                        // Retry from the outbox before settling delivery.
                        result = Err(error);
                        continue;
                    }
                    app.reconcile(
                        owner,
                        member.id(),
                        &[id],
                        WorkLimit::new(1).map_err(|_| Error::InvalidInput)?,
                    )
                    .await
                    .map(|_| ())
                }
                _ => return Err(Error::InvalidHistory),
            };
            if delivered.is_err() {
                result = Err(Error::Unavailable);
            }
        }
        result
    }
}
