use super::DockerWorkerProvider;
use anyhow::{Context, ensure};
use trogon_sandbox_contract::{LeaseAttemptIdentity, TenantId};
use trogon_sandbox_providers::{DOCKER_LABEL_ATTEMPT_ID, DOCKER_LABEL_LEASE_ID, DOCKER_LABEL_OWNER};

impl DockerWorkerProvider {
    /// Cleans up a started attempt that recorded no receipt, with the lease's authority gate held.
    ///
    /// The receipt is recorded only once the container exists, so the attempt may have failed or stopped before or
    /// after making one. A registration of this attempt is torn down like a receipted one, and a registration of any
    /// other attempt is left alone. Every container this worker labelled with the lease and the attempt is then
    /// removed, and the cleanup is confirmed only when a fresh listing finds none left. The startup sweep removes
    /// every container a previous run left, so after a restart the listing proves absence on its own.
    pub(super) async fn cleanup_unreceipted(
        &self,
        identity: &LeaseAttemptIdentity,
        tenant: &TenantId,
    ) -> anyhow::Result<()> {
        let lease = &identity.lease_id;
        let deadline = super::disposal_deadline::cleanup_deadline();
        // The listing below must find the containers gone, so removal is waited for.
        tokio::time::timeout_at(
            deadline,
            self.teardown_held_locked(lease, super::deferred_removal::Removal::Confirm, |held| {
                if held.dispatch_target.as_ref() != Some(&identity.target) {
                    return Ok(false);
                }
                ensure!(
                    held.request.tenant == *tenant,
                    "Docker cleanup differs from its held tenant"
                );
                Ok(true)
            }),
        )
        .await
        .map_err(|_| {
            anyhow::anyhow!("tearing down an unreceipted attempt's held registration exceeded the cleanup budget")
        })??;
        let owner = self
            .inner
            .owner()
            .context("Docker containers carry no owner label to find an unreceipted attempt's by")?;
        let labels = [
            (DOCKER_LABEL_OWNER, owner),
            (DOCKER_LABEL_LEASE_ID, lease.as_str()),
            (DOCKER_LABEL_ATTEMPT_ID, identity.target.attempt_id.as_str()),
        ];
        let engine = self.inner.engine();
        for container in engine.list_by_labels_until(&labels, deadline).await? {
            tokio::time::timeout_at(deadline, engine.remove(&container))
                .await
                .map_err(|_| {
                    anyhow::anyhow!("removing unreceipted container {container} exceeded the cleanup budget")
                })??;
        }
        let left = engine.list_by_labels_until(&labels, deadline).await?;
        ensure!(
            left.is_empty(),
            "{} Docker containers of an unreceipted attempt remain",
            left.len()
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
