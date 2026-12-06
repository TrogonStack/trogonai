use std::collections::HashMap;

use tracing::warn;
use trogon_sandbox_contract::{DispatchTarget, LeaseId};
use trogon_sandbox_protocol::LostBackend;

use crate::active_lease::ActiveLease;
use crate::{CustodyPhase, CustodyRecord, KubeVirtProvider, KubeVirtProviderError, LeaseJournal};

impl KubeVirtProvider {
    /// Settles what the custody directory records from before the last restart.
    ///
    /// A ready lease whose exact VM and root volume are still there is held again. Whatever else a record names is
    /// kept for cleanup, and the call fails while any allocation cannot be proven settled, so the worker does not
    /// serve on top of unresolved custody. A dispatched lease found without its VM or disk is recorded lost in the
    /// dispatch ledger, so the broker ends it.
    pub async fn recover_leases(&self) -> Result<(), KubeVirtProviderError> {
        let dispatched = self.dispatched_targets().await?;
        let mut unresolved = 0;
        for record in self.journal.all()? {
            let lease = &record.lease_id;
            let gate = self.authority_gate(lease).lock_owned().await;
            let handle = LeaseJournal::handle(&self.journal, &record);
            if record.create.is_some() || record.phase == CustodyPhase::Unresolved {
                self.retained
                    .lock()
                    .await
                    .insert(lease.clone(), record.resources.clone());
                unresolved += 1;
                continue;
            }
            let resources = match self.ops.reconcile_receipts(&record.resources).await {
                Ok(resources) => resources,
                Err(error) => {
                    self.retained
                        .lock()
                        .await
                        .insert(lease.clone(), record.resources.clone());
                    warn!(lease_id = %lease, %error, "KubeVirt restart custody remains unresolved");
                    unresolved += 1;
                    continue;
                }
            };
            let ready = record.phase == CustodyPhase::Ready;
            if ready && (resources.vm.is_none() || resources.data_volume.is_none()) {
                handle.set_phase(CustodyPhase::Cleanup)?;
            }
            handle.resources(&resources)?;
            if resources.is_empty() {
                // The ledger learns the loss before custody forgets the lease, so a crash in between reports it again.
                drop(gate);
                self.report_lost(&dispatched, &record, LostBackend::Gone).await?;
                let _gate = self.authority_gate(lease).lock_owned().await;
                handle.finish()?;
                continue;
            }
            if ready && let (Some(vm), Some(disk)) = (resources.vm.as_ref(), resources.data_volume.as_ref()) {
                let actual_vm = self.ops.ensure_current_vm(vm).await?;
                let actual_disk = self
                    .ops
                    .data_volume(&disk.name)
                    .await?
                    .ok_or(KubeVirtProviderError::HeldDiskMissing)?;
                let labels = self.journal.labels(&record);
                let vm_labels = actual_vm.metadata.labels.unwrap_or_default();
                let scoped = labels.iter().all(|(key, value)| vm_labels.get(key) == Some(value));
                if self.ops.receipt(&disk.name, &actual_disk)? != *disk || !scoped {
                    return Err(KubeVirtProviderError::ForeignResource);
                }
                let ops = self.ops.with_durable_receipts(handle, resources.clone());
                ops.wait_vmi_ready(&vm.name).await?;
                let active = ActiveLease {
                    vm_name: vm.name.clone(),
                    resources,
                };
                self.active.lock().await.insert(lease.clone(), active);
            } else {
                handle.set_phase(CustodyPhase::Cleanup)?;
                self.retained.lock().await.insert(lease.clone(), resources);
                drop(gate);
                self.report_lost(&dispatched, &record, LostBackend::Unknown).await?;
            }
        }
        if unresolved == 0 {
            Ok(())
        } else {
            Err(KubeVirtProviderError::Unresolved { count: unresolved })
        }
    }

    /// The assignment of every unfinished attempt in the dispatch ledger, by lease.
    async fn dispatched_targets(&self) -> Result<HashMap<LeaseId, DispatchTarget>, KubeVirtProviderError> {
        let Some(ledger) = self.ledger.as_ref() else {
            return Ok(HashMap::new());
        };
        Ok(ledger
            .try_states()
            .await?
            .into_iter()
            .map(|state| (state.identity.lease_id, state.identity.target))
            .collect())
    }

    /// Records the lease of `record` lost in the dispatch ledger when the ledger's unfinished attempt is the
    /// assignment the record holds custody for. Must not be called under the lease's authority gate.
    async fn report_lost(
        &self,
        dispatched: &HashMap<LeaseId, DispatchTarget>,
        record: &CustodyRecord,
        backend: LostBackend,
    ) -> Result<(), KubeVirtProviderError> {
        let (Some(ledger), Some(target)) = (self.ledger.as_ref(), record.target.as_ref()) else {
            return Ok(());
        };
        if dispatched.get(&record.lease_id) != Some(target) {
            return Ok(());
        }
        if ledger.record_lease_lost(&record.lease_id, backend).await?.is_some() {
            warn!(lease_id = %record.lease_id, ?backend, "KubeVirt lease lost across the restart");
        }
        Ok(())
    }
}
