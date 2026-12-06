use trogon_sandbox_contract::LeaseId;
use trogon_sandbox_providers::{ConfirmedK8sLease, K8sResourceReceipt};

use crate::{K8sWorkerError, K8sWorkerProvider};

#[derive(Default)]
pub(super) struct PendingCleanup {
    pub(super) resources: Vec<K8sResourceReceipt>,
    /// An interrupted Job must still be at its observed revision before cleanup can begin.
    preparing: Option<(K8sResourceReceipt, String)>,
}

impl PendingCleanup {
    pub(super) fn observe(&mut self, found: &ConfirmedK8sLease) -> bool {
        if !self.resources.is_empty() && !self.resources.contains(&found.owner) {
            // A fresh inventory can revisit this owner after the earlier incarnation is released.
            return false;
        }
        if self.resources.is_empty() || self.preparing.is_some() {
            self.preparing = found
                .preparing_revision
                .as_ref()
                .map(|revision| (found.owner.clone(), revision.clone()));
        }
        self.include(&found.resources);
        true
    }

    pub(super) fn include(&mut self, resources: &[K8sResourceReceipt]) {
        for receipt in resources {
            if !self.resources.contains(receipt) {
                self.resources.push(receipt.clone());
            }
        }
    }
}

impl K8sWorkerProvider {
    /// Called under the lease gate by every cleanup path. A failed API request keeps both
    /// the capacity reservation and the revision check for the next retry.
    pub(super) async fn confirmed_cleanup(
        &self,
        lease: &LeaseId,
    ) -> Result<Option<Vec<K8sResourceReceipt>>, K8sWorkerError> {
        let (owner, revision) = {
            let cleanup = self.cleanup.lock().await;
            let Some(pending) = cleanup.get(lease) else {
                return Ok(None);
            };
            let Some(check) = &pending.preparing else {
                return Ok(Some(pending.resources.clone()));
            };
            check.clone()
        };
        if !self.inner.discard_preparing_job(&owner, &revision).await? {
            self.cleanup.lock().await.remove(lease);
            return Ok(None);
        }
        let mut cleanup = self.cleanup.lock().await;
        Ok(cleanup.get_mut(lease).map(|pending| {
            pending.preparing = None;
            pending.resources.clone()
        }))
    }
}
