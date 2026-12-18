use std::collections::HashMap;

use trogon_sandbox_contract::{
    DispatchTarget, DriveId, DriveRecord, LeaseAccounting, LeaseDispatchAttempt, LeaseRequestKey,
    ProviderCleanupRequest, ProviderCleanupResponse,
};

use super::dispatch_transaction_error::DispatchTransactionError;
use super::lock::lock;
use super::*;
use crate::quota::{AttemptQuotaReservation, QuotaLimits};

/// How a re-sent dispatch ended. See [`BrokerCore::send_stored_dispatch`].
pub(super) enum StoredDispatchOutcome {
    /// The worker answered with the attempt's receipt and Running is committed.
    Granted(LeaseGranted),
    /// The provider refused the dispatch; the attempt's teardown was started.
    Refused(LeaseError),
    /// No verdict yet, or the commit did not land; the attempt stays Pending.
    Unresolved(LeaseError),
}

pub(super) struct TargetedAdmission {
    pub entity_id: Option<trogon_sandbox_contract::SandboxEntityId>,
    pub lease_id: LeaseId,
    pub provider: ProviderKind,
    pub target: DispatchTarget,
    pub request: LeaseRequest,
    pub dispatch: LeaseRequest,
    pub drive_records: HashMap<DriveId, DriveRecord>,
    pub correlation_id: CorrelationId,
    pub deadline: SystemTime,
    /// Set when a durable operation drives this create: the payload is stored
    /// on it before the send so a re-drive can resend it.
    pub operation: Option<super::create_operation::OperationHandle>,
    /// The pick of `target`'s worker, settled once the dispatch reached it.
    pub reservation: Option<crate::worker_registry::WorkerReservation>,
    /// Told the lease id once the attempt is journaled.
    pub journaled: Option<tokio::sync::oneshot::Sender<LeaseId>>,
    /// The quota receipt this create already holds under the attempt id.
    /// The attempt takes it over instead of reserving a second one.
    pub held_quota: Option<AttemptQuotaReservation>,
}

mod cancel;
mod dispatch;
mod preparation;
mod reconciliation;
mod redrive;
mod reply;
mod report_lost_lease;
mod terminal;
pub(super) use terminal::same_assignment;

impl BrokerCore {
    pub(super) fn attempt_lock(&self, lease: &LeaseId) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = lock(&self.attempt_locks);
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(lease.as_str()).and_then(std::sync::Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(lease.as_str().to_owned(), Arc::downgrade(&lock));
        lock
    }

    pub(super) fn quota_limits(&self) -> QuotaLimits {
        QuotaLimits {
            cpu: self.config.default_cpu_cap,
            wall: self.config.default_wall_cap,
            active: self.config.default_active_lease_cap,
            prewarm_count: self.config.default_prewarm_count_cap,
            prewarm_cpu: self.config.default_prewarm_cpu_cap,
            snapshot: self.config.default_snapshot_caps,
            max_lease_lifetime_seconds: self.lifetime.max_lease_lifetime_seconds,
        }
    }

    pub(super) fn pending_redrives(&self) -> std::sync::MutexGuard<'_, HashMap<String, PendingRedrive>> {
        lock(&self.pending_redrives)
    }

    pub(super) fn attempt_reservation(
        record: &LeaseRecord,
    ) -> Result<AttemptQuotaReservation, DispatchTransactionError> {
        let attempt = record
            .dispatch_attempt
            .as_ref()
            .ok_or(DispatchTransactionError::MissingAttempt)?;
        Ok(AttemptQuotaReservation {
            tenant: record.tenant.clone(),
            attempt_id: attempt.id.clone(),
            created_at: record.created_at,
            cpu_seconds: record.cpu_seconds_consumed,
            wall_seconds: record.wall_seconds_consumed,
            accounting: attempt.accounting,
        })
    }

    pub(super) async fn update_record(
        &self,
        original: &LeaseRecord,
        updated: &LeaseRecord,
    ) -> Result<(), DispatchTransactionError> {
        if !super::operation_fence::claim_held().await {
            return Err(DispatchTransactionError::OperationClaimLost);
        }
        if let Some(attempt) = &original.dispatch_attempt {
            let replaced = self
                .idempotency
                .replace_attempt(&original.tenant, &attempt.idempotency_key, original, updated)
                .await?;
            if !replaced {
                return Err(DispatchTransactionError::LeaseChanged);
            }
        }
        self.active_leases.put(updated).await?;
        Ok(())
    }

    pub(super) async fn refund_initial_quota(
        &self,
        reserved: bool,
        tenant: &TenantId,
        cpu: u32,
        wall: u32,
        ctx: &mut CreateCtx,
    ) {
        if reserved {
            if ctx.quota_reservation.is_some() {
                if ctx.dispatch_unknown || ctx.quota_retry {
                    return;
                }
                ctx.quota_release_requested = true;
            } else {
                let _ = self.quota.release(tenant, cpu, wall).await;
            }
        }
    }

    /// Answers a repeated request from the grant it was first given: the
    /// grant while its lease lives, or `IdempotencyKeyLeaseEnded` once the
    /// lease was released or expired. Both the legacy grant cache and a
    /// finished create operation are written after the active record, so a
    /// missing record means the lease is gone. The live lease's record is left
    /// in `replayed`, for the capabilities step to reuse instead of reading
    /// the active record again.
    pub(super) async fn replay_cached_grant(
        &self,
        cached: LeaseGranted,
        replayed: &mut Option<LeaseRecord>,
    ) -> LeaseResponse {
        match self.active_leases.get(&cached.lease_id).await {
            Ok(Some(record)) if !lease_ended(&record, SystemTime::now()) => {
                *replayed = Some(record);
                LeaseResponse::Granted(LeaseGranted {
                    created: LeaseCreation::Existing,
                    ..cached
                })
            }
            Ok(_) => key_lease_ended(cached.lease_id),
            Err(error) => LeaseResponse::Denied(backend(format!(
                "active lease lookup for a cached grant failed: {error}"
            ))),
        }
    }

    pub(super) async fn attempt_response(&self, record: LeaseRecord) -> LeaseResponse {
        // Only a journaled dispatch is re-sent until it settles; one that never
        // got that far waits for its deadline, so it is not "launching". The
        // launch keeps the index itself, so a repeat writes nothing: a stale
        // Pending put could land after the launch stored Running.
        if record.status == LeaseStatus::Pending && dispatch_journaled(&record) {
            return launching(record.lease_id);
        }
        // An ended attempt is never put back in the index: a repeat of its
        // request learns that its key is spent.
        if lease_stopped(&record) {
            return key_lease_ended(record.lease_id);
        }
        let current = async {
            match self.active_leases.get(&record.lease_id).await? {
                Some(current) => Ok(Some(current)),
                None if record.deadline <= SystemTime::now() => Ok(None),
                None => self.active_leases.get_or_insert(&record).await.map(Some),
            }
        }
        .await;
        let current = match current {
            Ok(Some(current)) => current,
            Ok(None) => return key_lease_ended(record.lease_id),
            Err(error) => {
                return LeaseResponse::Denied(LeaseError::Backend {
                    message: format!("dispatch journal index recovery failed: {error}"),
                });
            }
        };
        let same_admission = record
            .dispatch_attempt
            .as_ref()
            .zip(current.dispatch_attempt.as_ref())
            .is_some_and(|(journal, indexed)| journal.required_cpu_time_limit == indexed.required_cpu_time_limit);
        if !same_assignment(&record, &current) || !same_admission || record.sandbox_id != current.sandbox_id {
            return LeaseResponse::Denied(LeaseError::Backend {
                message: DispatchTransactionError::LeaseChanged.to_string(),
            });
        }
        let now = SystemTime::now();
        if lease_ended(&current, now) {
            return key_lease_ended(current.lease_id);
        }
        // A paused or suspended lease past its reap time is not running, but
        // its key's lease has not ended either.
        if current.deadline <= now {
            return LeaseResponse::Denied(LeaseError::LeaseNotRunning {
                lease_id: current.lease_id,
            });
        }
        let live = |record: &LeaseRecord| {
            record.status == LeaseStatus::Running
                && !lease_stopped(record)
                && record
                    .dispatch_attempt
                    .as_ref()
                    .is_some_and(|attempt| !attempt.sandbox_lost)
        };
        if live(&record) && live(&current) {
            let record = current;
            return LeaseResponse::Granted(LeaseGranted {
                entity_id: record.entity_id.clone(),
                operation_id: None,
                lease_id: record.lease_id.clone(),
                provider: record.provider,
                sandbox_id: record.sandbox_id,
                evidence_subject: subjects::evidence_subject(&record.lease_id),
                deadline: record.deadline,
                created: LeaseCreation::Existing,
                capabilities: Vec::new(),
            });
        }
        LeaseResponse::Denied(LeaseError::Backend {
            message: format!(
                "dispatch attempt for lease {} cannot be replayed (journal: {:?}, active: {:?}); inspect or cancel that lease before retrying",
                record.lease_id.as_str(),
                record.status,
                current.status
            ),
        })
    }
}
