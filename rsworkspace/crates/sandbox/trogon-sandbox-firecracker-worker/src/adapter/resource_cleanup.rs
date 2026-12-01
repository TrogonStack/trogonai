use super::*;

impl FirecrackerProvider {
    pub(super) async fn cleanup_resource(&self, state: trogon_sandbox_protocol::CleanupState) -> anyhow::Result<()> {
        let lease = &state.identity.lease_id;
        let _gate = self.lease_gates.lock(lease).await;
        if state.backend_cleaned {
            let resource = self.resources.read_optional(&state.identity).await?;
            if state.intent == trogon_sandbox_contract::CancelIntent::Purge
                && resource.as_ref().is_none_or(|resource| resource.effects_started)
            {
                self.purge_retained_locked(lease, resource.as_ref()).await?;
            }
            return Ok(());
        }
        // The resource record is written before the attempt touches the host, and removed only once the attempt is
        // cleaned, so an attempt without one failed or stopped before it made anything.
        let Some(resource) = self.resources.read_optional(&state.identity).await? else {
            let held = holds_resource(&*self.active.lock().await, lease, |held| {
                held.identity == state.identity
            });
            anyhow::ensure!(!held, "a live allocation has lost its resource record");
            // This attempt made nothing, so it owns none of the lease's retained snapshots, and a Purge is confirmed
            // only once none is left.
            if state.intent == trogon_sandbox_contract::CancelIntent::Purge {
                self.purge_retained_locked(lease, None).await?;
            }
            return Ok(());
        };
        if let Some(receipt) = &state.receipt {
            anyhow::ensure!(
                receipt.sandbox_id.as_str() == lease.as_str(),
                "attempt backend identity mismatch"
            );
        }
        if !resource.effects_started {
            anyhow::ensure!(
                !holds_resource(&*self.active.lock().await, lease, |held| held.same_resource(&resource)),
                "no-effect receipt contradicts a live allocation"
            );
            self.resources.complete(&resource).await?;
            return Ok(());
        }
        if resource.settled {
            let mut active = self.active.lock().await;
            if holds_resource(&active, lease, |held| held.same_resource(&resource)) {
                anyhow::ensure!(
                    active[lease.as_str()].process.exit().status().is_some(),
                    "completed VM still has an unresolved process handle"
                );
                active.remove(lease.as_str());
            }
            drop(active);
        } else {
            let held = self.active.lock().await.get(lease.as_str()).map(|vm| {
                (
                    vm.resource.clone(),
                    vm.dir.clone(),
                    vm.process.exit().status().is_some(),
                )
            });
            if let Some((current, dir, exited)) = held {
                anyhow::ensure!(
                    current.as_ref().is_some_and(|current| current.same_resource(&resource)),
                    "lease is held by another VM resource incarnation"
                );
                if dir.as_path().exists() {
                    self.resources.confirm_directory(&dir, &resource).await?;
                } else {
                    anyhow::ensure!(exited, "VM directory absence does not prove process completion");
                }
                match state.intent {
                    trogon_sandbox_contract::CancelIntent::Release => self.cancel_locked(lease).await?,
                    trogon_sandbox_contract::CancelIntent::Purge => {
                        self.purge_retained_locked(lease, Some(&resource)).await?;
                        self.purge_locked(lease).await?;
                    }
                }
            } else {
                let dir = self.launcher.vm_dir(&self.config.state_dir, lease)?;
                self.resources.confirm_directory(&dir, &resource).await?;
                reap_orphan(&dir).await?;
                self.recover_network(&dir).await?;
                self.launcher.cleanup(&dir).await?;
                dir.remove().await?;
                self.resources.complete(&resource).await?;
            }
        }
        if state.intent == trogon_sandbox_contract::CancelIntent::Purge {
            self.purge_retained_locked(lease, Some(&resource)).await?;
        }
        anyhow::ensure!(
            self.resources.read(&state.identity).await?.settled,
            "VM resource cleanup is not positively settled"
        );
        Ok(())
    }
}

/// Whether `lease` is held by a VM whose resource satisfies `matches`.
fn holds_resource(
    active: &HashMap<String, ActiveVm>,
    lease: &LeaseId,
    matches: impl FnOnce(&crate::attempt_resources::ResourceReceipt) -> bool,
) -> bool {
    active
        .get(lease.as_str())
        .and_then(|vm| vm.resource.as_ref())
        .is_some_and(matches)
}
