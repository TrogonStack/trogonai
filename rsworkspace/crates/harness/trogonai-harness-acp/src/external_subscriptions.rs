//! Host-bound subscription admission, independent of worker execution lifetime.

use std::sync::Arc;

use trogonai_harness_agent::external_subscription::{
    ProducerGeneration, SubscriptionAction, SubscriptionChange, SubscriptionDrain, SubscriptionDrainLimit,
    SubscriptionError, SubscriptionEvent, SubscriptionGeneration, SubscriptionId, SubscriptionReceipt,
    SubscriptionRegistration, SubscriptionState,
};
use trogonai_harness_agent::external_work::ProducerId;
use trogonai_harness_agent::portable_journal::{Journal, JournalEvent};
use trogonai_harness_host::handoff::{HandoffError, HandoffStore, WorkerClaim};
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_types::UnixMillis;

use crate::worker_handoff::WorkerAuthority;

/// A configured producer binding cannot acquire scope from callback fields.
#[derive(Clone)]
pub struct SubscriptionInbox {
    store: Arc<dyn HandoffStore>,
    journal: JournalId,
    producer: ProducerId,
    producer_generation: ProducerGeneration,
}

impl SubscriptionInbox {
    /// Retains host capabilities without retaining an execution resource.
    #[must_use]
    pub fn new(
        store: Arc<dyn HandoffStore>,
        journal: JournalId,
        producer: ProducerId,
        producer_generation: ProducerGeneration,
    ) -> Self {
        Self {
            store,
            journal,
            producer,
            producer_generation,
        }
    }

    async fn claimed(&self, claim: &WorkerClaim) -> Result<Journal, SubscriptionError> {
        if claim.journal_id() != &self.journal {
            return Err(HandoffError::Invalid.into());
        }
        self.store.check(claim)?;
        Ok(Journal::open(
            Arc::new(WorkerAuthority {
                store: self.store.clone(),
                claim: claim.clone(),
            }),
            self.journal.clone(),
        )
        .await?)
    }

    async fn change(
        &self,
        journal: &mut Journal,
        action: SubscriptionAction,
        now: UnixMillis,
    ) -> Result<(), SubscriptionError> {
        let change = SubscriptionChange {
            producer: self.producer.clone(),
            binding: self.producer_generation,
            now,
            action,
        };
        let next = journal.state().subscription_transition(&change)?;
        if next == *journal.state().subscriptions() {
            return Ok(());
        }
        journal.append(JournalEvent::SubscriptionChanged(change)).await?;
        Ok(())
    }

    /// Binds establishment to the exact previously registered operation.
    pub async fn establish(
        &self,
        claim: &WorkerClaim,
        registration: SubscriptionRegistration,
        now: UnixMillis,
    ) -> Result<(), SubscriptionError> {
        self.change(
            &mut self.claimed(claim).await?,
            SubscriptionAction::Establish { registration },
            now,
        )
        .await
    }

    /// Activates only after the initial operation's result was durably applied.
    pub async fn activate(
        &self,
        claim: &WorkerClaim,
        subscription: &SubscriptionId,
        now: UnixMillis,
    ) -> Result<(), SubscriptionError> {
        self.change(
            &mut self.claimed(claim).await?,
            SubscriptionAction::Activate {
                subscription: subscription.clone(),
            },
            now,
        )
        .await
    }

    /// Acknowledges exact delivery bytes only after durable acceptance.
    pub async fn accept(
        &self,
        event: SubscriptionEvent,
        now: UnixMillis,
    ) -> Result<SubscriptionReceipt, SubscriptionError> {
        let mut journal = Journal::open(self.store.clone(), self.journal.clone()).await?;
        self.change(&mut journal, SubscriptionAction::Accept { event: event.clone() }, now)
            .await?;
        journal
            .state()
            .subscriptions()
            .receipt(&self.producer, &event)?
            .cloned()
            .ok_or(SubscriptionError::Invalid)
    }

    /// Reconstructs retained lifecycle and remote cleanup evidence.
    pub async fn inspect(&self, subscription: &SubscriptionId) -> Result<SubscriptionState, SubscriptionError> {
        Ok(Journal::open(self.store.clone(), self.journal.clone())
            .await?
            .state()
            .subscriptions()
            .inspect(&self.producer, subscription)?
            .clone())
    }

    /// Reloads exact unapplied data without invoking a provider or a tool.
    pub async fn pending(&self) -> Result<Vec<SubscriptionReceipt>, SubscriptionError> {
        Ok(Journal::open(self.store.clone(), self.journal.clone())
            .await?
            .state()
            .subscriptions()
            .pending(&self.producer))
    }

    pub(crate) async fn has_ready_observation(&self, now: UnixMillis) -> Result<bool, SubscriptionError> {
        let journal = Journal::open(self.store.clone(), self.journal.clone()).await?;
        let safe = journal
            .state()
            .open_turn()
            .is_some_and(|open| open.ambiguous_calls().next().is_none());
        Ok(safe
            && journal
                .state()
                .subscriptions()
                .has_ready_observation(&self.producer, self.producer_generation, now))
    }

    /// Applies bounded data at a safe claimed provider boundary, preserving gaps.
    pub async fn apply_ready(
        &self,
        claim: &WorkerClaim,
        limit: SubscriptionDrainLimit,
        now: UnixMillis,
    ) -> Result<SubscriptionDrain, SubscriptionError> {
        let mut journal = self.claimed(claim).await?;
        let safe = journal
            .state()
            .open_turn()
            .is_some_and(|open| open.ambiguous_calls().next().is_none());
        let applied = journal.state().subscriptions().ready_for_binding(
            &self.producer,
            self.producer_generation,
            limit,
            safe,
            now,
        );
        if !applied.is_empty() {
            self.change(
                &mut journal,
                SubscriptionAction::Apply {
                    receipts: applied.clone(),
                },
                now,
            )
            .await?;
        }
        Ok(SubscriptionDrain {
            applied,
            deferred: journal.state().subscriptions().pending(&self.producer).len(),
        })
    }

    /// Rotates active lifecycle and credential generations without reviving closure.
    pub async fn renew(
        &self,
        claim: &WorkerClaim,
        subscription: &SubscriptionId,
        previous: SubscriptionGeneration,
        next: SubscriptionGeneration,
        expires_at: UnixMillis,
        now: UnixMillis,
    ) -> Result<(), SubscriptionError> {
        self.change(
            &mut self.claimed(claim).await?,
            SubscriptionAction::Renew {
                subscription: subscription.clone(),
                previous,
                next,
                expires_at,
            },
            now,
        )
        .await
    }

    /// Immediately revokes local work while retaining remote cleanup uncertainty.
    pub async fn cancel(&self, claim: &WorkerClaim, subscription: &SubscriptionId) -> Result<(), SubscriptionError> {
        self.change(
            &mut self.claimed(claim).await?,
            SubscriptionAction::Cancel {
                subscription: subscription.clone(),
            },
            UnixMillis::new(0),
        )
        .await
    }

    /// Evaluates host time without a portable system-clock dependency.
    pub async fn expire(&self, subscription: &SubscriptionId, now: UnixMillis) -> Result<(), SubscriptionError> {
        let mut journal = Journal::open(self.store.clone(), self.journal.clone()).await?;
        self.change(
            &mut journal,
            SubscriptionAction::Expire {
                subscription: subscription.clone(),
            },
            now,
        )
        .await
    }

    /// Records trusted transport evidence independently of local revocation.
    pub async fn confirm_remote_closed(
        &self,
        claim: &WorkerClaim,
        subscription: &SubscriptionId,
    ) -> Result<(), SubscriptionError> {
        self.change(
            &mut self.claimed(claim).await?,
            SubscriptionAction::RemoteClosed {
                subscription: subscription.clone(),
            },
            UnixMillis::new(0),
        )
        .await
    }
}
