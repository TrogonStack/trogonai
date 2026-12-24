use super::*;

impl BrokerCore {
    /// Durably moves `record`, the current journal entry under `key`, to Cancelling for `reason`, leaving the index to
    /// the caller, which holds the attempt lock. A `sandbox_lost` move stays marked on the attempt, so its release
    /// announces nothing to capture. A journal that changed meanwhile fails with `CleanupTransitionLost`.
    pub(in crate::core) async fn journal_cancelling(
        &self,
        record: &LeaseRecord,
        key: &LeaseRequestKey,
        reason: LeaseReleasedReason,
        sandbox_lost: bool,
    ) -> Result<LeaseRecord, DispatchTransactionError> {
        let mut cancelling = record.clone();
        cancelling.status = LeaseStatus::Cancelling;
        let cancelling_attempt = cancelling
            .dispatch_attempt
            .as_mut()
            .ok_or(DispatchTransactionError::MissingAttempt)?;
        cancelling_attempt.cleanup_reason = Some(reason);
        cancelling_attempt.sandbox_lost |= sandbox_lost;
        cancelling_attempt
            .cleanup_started_at
            .get_or_insert_with(SystemTime::now);
        // The journaled dispatch only serves redispatch, which a cancelled
        // or refused attempt never gets; it can hold the request's spec.
        cancelling_attempt.pending_dispatch = None;
        let transitioned = self
            .idempotency
            .replace_attempt(&record.tenant, key, record, &cancelling)
            .await?;
        if !transitioned {
            return Err(DispatchTransactionError::CleanupTransitionLost);
        }
        Ok(cancelling)
    }

    pub(in crate::core) async fn cancel_targeted(
        &self,
        original: &LeaseRecord,
        intent: CancelIntent,
        reason: LeaseReleasedReason,
    ) -> Result<(), DispatchTransactionError> {
        let _cancelling = self.attempt_lock(&original.lease_id).lock_owned().await;
        let attempt = original
            .dispatch_attempt
            .as_ref()
            .ok_or(DispatchTransactionError::MissingAttempt)?;
        let key = &attempt.idempotency_key;
        let mut record = self
            .idempotency
            .get_attempt(&original.tenant, key)
            .await?
            .unwrap_or_else(|| original.clone());
        if !super::terminal::same_assignment(original, &record) {
            return Err(DispatchTransactionError::CleanupIdentityChanged);
        }
        let was_running = !record.sandbox_id.is_empty();
        let already_released = record.status == LeaseStatus::Released;
        let persisted_reason = record
            .dispatch_attempt
            .as_ref()
            .and_then(|attempt| attempt.cleanup_reason);
        let reason = persisted_reason.unwrap_or(reason);
        if !already_released
            && record.status != LeaseStatus::Cancelling
            && persisted_reason.is_none()
            && matches!(reason, LeaseReleasedReason::Expired | LeaseReleasedReason::IdleTimeout)
        {
            let Some(indexed) = self.active_leases.get(&record.lease_id).await? else {
                return Ok(());
            };
            if !super::terminal::same_assignment(&record, &indexed) || indexed.status != record.status {
                return Ok(());
            }
            let mut observed = record.clone();
            observed.last_activity_at = observed.last_activity_at.max(indexed.last_activity_at);
            let now = SystemTime::now();
            let due = match reason {
                LeaseReleasedReason::Expired => observed.deadline <= now,
                LeaseReleasedReason::IdleTimeout => {
                    crate::idle::next_idle_action(&observed, now, false) == Some(crate::idle::IdleAction::Release)
                }
                _ => true,
            };
            if !due {
                return Ok(());
            }
        }
        if !already_released
            && (record.status != LeaseStatus::Cancelling
                || persisted_reason.is_none()
                || record
                    .dispatch_attempt
                    .as_ref()
                    .is_none_or(|current| current.cleanup_started_at.is_none()))
        {
            record = self.journal_cancelling(&record, key, reason, false).await?;
            self.active_leases.put(&record).await?;
        }
        let identity = trogon_sandbox_contract::LeaseAttemptIdentity {
            lease_id: record.lease_id.clone(),
            provider: record.provider,
            target: DispatchTarget {
                worker_id: record
                    .worker_id
                    .clone()
                    .ok_or(DispatchTransactionError::MissingTargetWorker)?,
                attempt_id: attempt.id.clone(),
                epoch: attempt.epoch,
            },
        };
        let request = ProviderCleanupRequest {
            identity: identity.clone(),
            intent,
        };
        let payload = Bytes::from(serde_json::to_vec(&request)?);
        let timeout = match record.provider {
            ProviderKind::Celesto => trogon_sandbox_protocol::CELESTO_CLEANUP_REPLY_TIMEOUT,
            ProviderKind::Virtax => trogon_sandbox_protocol::VIRTAX_CLEANUP_REPLY_TIMEOUT,
            _ => trogon_sandbox_protocol::WORKER_CLEANUP_REPLY_TIMEOUT,
        };
        let reply = self
            .bus
            .request_with_timeout(
                &subjects::worker_cleanup(record.provider, &identity.target.worker_id),
                payload,
                timeout,
            )
            .await
            .map_err(DispatchTransactionError::bus)?;
        // A refusal replaces the cleanup response, so decode it first; otherwise it surfaces as a missing `outcome`.
        if let Some(refusal) = trogon_sandbox_protocol::DispatchAuthRefusal::from_reply(&reply) {
            return Err(DispatchTransactionError::CleanupRefused {
                code: refusal.code().to_owned(),
                message: refusal.message().to_owned(),
            });
        }
        let receipt: ProviderCleanupResponse = serde_json::from_slice(&reply)?;
        // A failure the worker reports for this attempt carries its reason; any other mismatch stays unconfirmed.
        if let ProviderCleanupResponse::Failed {
            identity: ref failed,
            ref message,
        } = receipt
            && failed == &identity
        {
            return Err(DispatchTransactionError::CleanupFailed {
                message: message.clone(),
            });
        }
        let confirmed = matches!(
            receipt,
            ProviderCleanupResponse::Cleaned { identity: ref confirmed, intent: confirmed_intent }
                if confirmed == &identity && confirmed_intent == intent
        );
        if !confirmed {
            return Err(DispatchTransactionError::TeardownUnconfirmed);
        }
        self.finish_targeted_usage(&record).await?;
        for mount in record.spec.drives() {
            self.drive_store
                .release_claim(&mount.drive_id, &record.lease_id)
                .await?;
        }
        let refunded = if already_released {
            false
        } else {
            self.quota
                .release_attempt(&Self::attempt_reservation(&record)?, &self.quota_limits())
                .await?
        };
        self.snapshot_pins
            .unpin(&record.lease_id)
            .await
            .map_err(DispatchTransactionError::snapshot_pin)?;
        self.resolved_digests.clear(&record.lease_id).await?;
        // Every path that ends a targeted lease lands here, including the
        // reconciler's deadline and idle expiry, so its launch keys and
        // unmonitored history go with it.
        self.purge_lease_command_state(&record).await;
        // Before the early return, so a cancel retried after a failed revoke
        // or a crash still deletes the released lease's policy.
        self.try_revoke_credential_policy(&record.tenant, &record.lease_id)
            .await?;
        if already_released {
            return Ok(());
        }
        self.entity_run_ended(&record, &format!("{reason:?}")).await;
        let sandbox_lost = record
            .dispatch_attempt
            .as_ref()
            .is_some_and(|attempt| attempt.sandbox_lost);
        let event = LeaseReleased {
            lease_id: record.lease_id.clone(),
            tenant: record.tenant.clone(),
            reason,
            snapshot_out: if was_running && intent == CancelIntent::Release && !sandbox_lost {
                record.spec.snapshot_out().cloned()
            } else {
                None
            },
            worker_id: record.worker_id.clone(),
            correlation_id: record.correlation_id.clone(),
            restored_from: record.restored_from.clone(),
            released_at: record
                .dispatch_attempt
                .as_ref()
                .and_then(|attempt| attempt.cleanup_started_at),
        };
        self.bus
            .publish_with_msg_id(
                &subjects::lease_released(&record.lease_id),
                &super::lease_released_msg_id(&record.lease_id),
                Bytes::from(serde_json::to_vec(&event)?),
            )
            .await
            .map_err(DispatchTransactionError::bus)?;
        let mut released = record.clone();
        released.status = LeaseStatus::Released;
        let completed = self
            .idempotency
            .replace_attempt(&record.tenant, key, &record, &released)
            .await?;
        if !completed {
            return Err(DispatchTransactionError::CleanupCompletionLost);
        }
        self.active_leases.put(&released).await?;
        if refunded && was_running {
            self.metrics.dec_active_leases(record.tenant.as_str());
        }
        Ok(())
    }

    pub(super) async fn finish_targeted_usage(&self, record: &LeaseRecord) -> Result<(), DispatchTransactionError> {
        let ended_at = record
            .dispatch_attempt
            .as_ref()
            .and_then(|attempt| attempt.cleanup_started_at)
            .unwrap_or_else(SystemTime::now);
        self.usage.finish(record, ended_at).await?;
        Ok(())
    }
}
