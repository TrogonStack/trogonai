use trogon_sandbox_contract::{LeaseAttemptIdentity, LostLeaseOutcome, WorkerId};

use super::*;

impl BrokerCore {
    /// Ends the lease `worker` reports it lost with `identity`, when the durable journal still runs exactly that
    /// attempt on that worker. A live attempt moves to Cancelling with reason Failed and is returned, for
    /// [`BrokerCore::finish_lost_lease`] to clean up once the worker has its answer. A suspended attempt is ended too:
    /// a wake goes to the same worker, which no longer holds the sandbox to wake.
    ///
    /// Nothing here is fenced: like the reconciler, every write is a compare-and-swap on the attempt journal, so a
    /// verb racing the report fails on the changed journal, and a report racing a verb answers `Retry`.
    pub async fn report_lost_lease(
        &self,
        worker: &WorkerId,
        identity: &LeaseAttemptIdentity,
    ) -> (LostLeaseOutcome, Option<LeaseRecord>) {
        let _reporting = self.attempt_lock(&identity.lease_id).lock_owned().await;
        let indexed = match self.active_leases.get(&identity.lease_id).await {
            Ok(Some(indexed)) => indexed,
            Ok(None) => return (LostLeaseOutcome::Unknown, None),
            Err(error) => {
                warn!(lease_id = %identity.lease_id, %error, "lost lease index unavailable");
                return (LostLeaseOutcome::Retry, None);
            }
        };
        let Some(key) = indexed
            .dispatch_attempt
            .as_ref()
            .map(|attempt| attempt.idempotency_key.clone())
        else {
            return (LostLeaseOutcome::Ended, None);
        };
        let record = match self.idempotency.get_attempt(&indexed.tenant, &key).await {
            Ok(Some(record)) => record,
            Ok(None) => return (LostLeaseOutcome::Unknown, None),
            Err(error) => {
                warn!(lease_id = %identity.lease_id, %error, "lost lease journal unavailable");
                return (LostLeaseOutcome::Retry, None);
            }
        };
        let exact = record.lease_id == identity.lease_id
            && record.provider == identity.provider
            && record.worker_id.as_ref() == Some(worker)
            && identity.target.worker_id == *worker
            && record.dispatch_attempt.as_ref().is_some_and(|attempt| {
                attempt.idempotency_key == key
                    && attempt.id == identity.target.attempt_id
                    && attempt.epoch == identity.target.epoch
            });
        if !exact {
            return (LostLeaseOutcome::Ended, None);
        }
        match record.status {
            LeaseStatus::Released | LeaseStatus::Failed => (LostLeaseOutcome::Ended, None),
            LeaseStatus::Suspending | LeaseStatus::Waking => (LostLeaseOutcome::Retry, None),
            LeaseStatus::Cancelling => {
                if record
                    .dispatch_attempt
                    .as_ref()
                    .is_some_and(|attempt| attempt.sandbox_lost)
                {
                    // An earlier report may have stopped between its move and the stamp.
                    self.stamp_lost(&record).await;
                }
                (LostLeaseOutcome::Releasing, None)
            }
            LeaseStatus::Pending | LeaseStatus::Running | LeaseStatus::Paused | LeaseStatus::Suspended => {
                match self
                    .journal_cancelling(&record, &key, LeaseReleasedReason::Failed, true)
                    .await
                {
                    Ok(cancelling) => {
                        if let Err(error) = self.active_leases.put(&cancelling).await {
                            warn!(lease_id = %identity.lease_id, %error, "lost lease index write failed");
                        }
                        self.stamp_lost(&cancelling).await;
                        (LostLeaseOutcome::Releasing, Some(cancelling))
                    }
                    Err(error) => {
                        warn!(lease_id = %identity.lease_id, %error, "lost lease could not start its release");
                        (LostLeaseOutcome::Retry, None)
                    }
                }
            }
        }
    }

    /// Stops the usage figures of a lost lease. A lease already stamped keeps its first stamp.
    async fn stamp_lost(&self, record: &LeaseRecord) {
        if let Err(error) = self.usage.finish(record, SystemTime::now()).await {
            warn!(lease_id = %record.lease_id, %error, "usage final stamp failed");
        }
    }

    /// Runs the signed cleanup of a lease [`BrokerCore::report_lost_lease`] moved to Cancelling. The worker confirms
    /// it from its ledger and the lease ends Released with reason Failed. A cleanup that fails stays Cancelling for
    /// the reconciler to retry.
    pub async fn finish_lost_lease(&self, record: LeaseRecord) {
        if let Err(error) = self
            .cancel_targeted(&record, CancelIntent::Release, LeaseReleasedReason::Failed)
            .await
        {
            warn!(lease_id = %record.lease_id, %error, "lost lease cleanup remains pending");
        }
    }
}
