use super::*;

pub(super) enum CommitMode {
    Immediate,
    ReceiptHandoff,
}

enum Settlement {
    Commit,
    Abort,
}

pub(crate) struct Publication {
    receipt: NativeSnapshotReceipt,
    cleanup: Option<Cleanup>,
}
struct Cleanup {
    store: Store,
    capture: NativeSnapshotId,
    tenant: TenantId,
    worker: WorkerId,
    reference: NativeSnapshotRef,
}
impl Publication {
    pub(super) fn existing(receipt: NativeSnapshotReceipt) -> Self {
        Self { receipt, cleanup: None }
    }
    pub(super) fn created(store: Store, capture: &Capture, receipt: NativeSnapshotReceipt) -> Self {
        let cleanup = Cleanup {
            store,
            capture: capture.id.clone(),
            tenant: capture.tenant.clone(),
            worker: capture.worker.clone(),
            reference: receipt.reference.clone(),
        };
        Self {
            receipt,
            cleanup: Some(cleanup),
        }
    }
    pub(crate) fn receipt(&self) -> &NativeSnapshotReceipt {
        &self.receipt
    }
    pub(crate) fn commit(mut self) -> Result<NativeSnapshotReceipt> {
        if let Some(cleanup) = self.cleanup.take() {
            cleanup.store.settle_publication(&cleanup, Settlement::Commit)?;
        }
        Ok(self.receipt.clone())
    }
}
impl Drop for Publication {
    fn drop(&mut self) {
        if let Some(cleanup) = self.cleanup.take() {
            let _ = cleanup.store.settle_publication(&cleanup, Settlement::Abort);
        }
    }
}

impl Store {
    fn settle_publication(&self, cleanup: &Cleanup, settlement: Settlement) -> Result<()> {
        let mut state = self
            .gate
            .lock()
            .map_err(|_| anyhow::anyhow!("snapshot store unavailable"))?;
        if state.pending.get(&cleanup.capture) != Some(&cleanup.reference) {
            return Ok(());
        }
        if matches!(settlement, Settlement::Abort)
            && let Some(record) = self.read(cleanup.capture.as_str())?
            && record.capture.tenant == cleanup.tenant
            && record.capture.worker == cleanup.worker
            && record.receipt.reference == cleanup.reference
        {
            self.remove(&self.directory.join(cleanup.capture.as_str()))?;
        }
        state.pending.remove(&cleanup.capture);
        Ok(())
    }
}
