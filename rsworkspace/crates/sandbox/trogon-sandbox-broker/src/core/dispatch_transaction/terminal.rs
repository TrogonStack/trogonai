use futures::{StreamExt as _, stream};
use trogon_sandbox_contract::{LeaseAttemptIdentity, LeaseDispatchAttempt};
use trogon_sandbox_protocol::terminal_receipt::{TerminalQuery, TerminalReceipt, TerminalTrust};

use super::*;

impl BrokerCore {
    pub fn with_terminal_trust(mut self, trust: Option<TerminalTrust>) -> Self {
        self.terminal_trust = trust;
        self
    }

    pub(super) async fn reconcile_worker_terminal_receipts(&self, indexed: &[LeaseRecord]) {
        let Some(trust) = &self.terminal_trust else { return };
        let mut records: Vec<_> = indexed
            .iter()
            .filter(|r| {
                r.status == LeaseStatus::Running
                    && r.provider == ProviderKind::DarwinVm
                    && r.worker_id.as_ref().is_some_and(|worker| trust.enrolled(worker))
                    && r.epoch.is_some()
                    && r.dispatch_attempt.as_ref().is_some_and(|a| a.epoch == r.epoch)
            })
            .collect();
        if records.is_empty() {
            return;
        }
        records.sort_unstable_by(|a, b| a.lease_id.as_str().cmp(b.lease_id.as_str()));
        {
            let mut cursor = lock(&self.terminal_cursor);
            let start = records.partition_point(|r| r.lease_id.as_str() <= cursor.as_str()) % records.len();
            records.rotate_left(start);
            records.truncate(16);
            if let Some(last) = records.last() {
                *cursor = last.lease_id.as_str().to_owned();
            }
        }
        stream::iter(records).for_each_concurrent(4, |record| async move {
            if let Err(error) = self.poll_terminal_receipt(trust, record).await {
                tracing::debug!(%error, lease_id = %record.lease_id, "terminal receipt reconciliation remains pending");
            }
        }).await;
    }

    async fn poll_terminal_receipt(&self, trust: &TerminalTrust, record: &LeaseRecord) -> anyhow::Result<()> {
        let Some(attempt) = &record.dispatch_attempt else {
            return Ok(());
        };
        let Some(worker) = &record.worker_id else { return Ok(()) };
        let query = TerminalQuery {
            tenant: record.tenant.clone(),
            identity: LeaseAttemptIdentity {
                provider: record.provider,
                lease_id: record.lease_id.clone(),
                target: DispatchTarget {
                    worker_id: worker.clone(),
                    attempt_id: attempt.id.clone(),
                    epoch: attempt.epoch,
                },
            },
        };
        let reply = self
            .bus
            .request_with_timeout(
                &subjects::worker_terminal_status(worker),
                Bytes::from(serde_json::to_vec(&query)?),
                Duration::from_secs(2),
            )
            .await?;
        if reply.len() > 1024 {
            return Ok(());
        }
        let Some(receipt) = serde_json::from_slice::<Option<TerminalReceipt>>(&reply)? else {
            return Ok(());
        };
        let Some(reason) = trust.verify(&query, receipt) else {
            return Ok(());
        };
        let Some(durable) = self
            .idempotency
            .get_attempt(&record.tenant, &attempt.idempotency_key)
            .await?
        else {
            return Ok(());
        };
        if durable.status != LeaseStatus::Running || !same_assignment(record, &durable) {
            return Ok(());
        }
        self.cancel_targeted(&durable, CancelIntent::Release, reason.released())
            .await?;
        Ok(())
    }
}

pub(in crate::core) fn same_assignment(left: &LeaseRecord, right: &LeaseRecord) -> bool {
    let same_attempt = |a: &LeaseDispatchAttempt, b: &LeaseDispatchAttempt| {
        a.id == b.id && a.epoch == b.epoch && a.idempotency_key == b.idempotency_key && a.accounting == b.accounting
    };
    left.tenant == right.tenant
        && left.lease_id == right.lease_id
        && left.provider == right.provider
        && left.worker_id == right.worker_id
        && left.epoch == right.epoch
        && left
            .dispatch_attempt
            .as_ref()
            .zip(right.dispatch_attempt.as_ref())
            .is_some_and(|(a, b)| same_attempt(a, b))
}
