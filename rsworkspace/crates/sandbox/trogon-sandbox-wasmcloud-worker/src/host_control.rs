use async_trait::async_trait;

use crate::host_incarnation::HostIncarnation;
use crate::{HostControlError, WorkloadEntry, WorkloadRenderInput};

/// Control of the workload host. The worker depends on this trait, not on Desktop, so a different
/// host can be swapped in and tests can fake it.
#[async_trait]
pub trait HostControl: Send + Sync {
    fn register_workload(&self, _namespace: &str, _name: &str) -> Result<(), HostControlError> {
        Ok(())
    }

    /// Records the selected placement before a start can reach the host.
    async fn prepare_placement(&self, _namespace: &str, _name: &str) -> Result<(), HostControlError> {
        Ok(())
    }

    fn forget_placement(&self, _namespace: &str, _name: &str) -> Result<(), HostControlError> {
        Ok(())
    }

    fn incarnation(&self, _namespace: &str, _name: &str) -> Option<HostIncarnation> {
        None
    }

    fn has_restarted(&self, _incarnation: &HostIncarnation) -> bool {
        false
    }

    /// Creates the workload for `input`, rendered into the host's own document. Fails when it
    /// already exists.
    async fn apply(&self, input: &WorkloadRenderInput<'_>) -> Result<(), HostControlError>;

    /// The workload with its annotations and status, or `None` when the host does not know it.
    async fn get(&self, namespace: &str, name: &str) -> Result<Option<WorkloadEntry>, HostControlError>;

    /// Removes the workload. Idempotent: a workload that is already gone is not an error.
    async fn delete(&self, namespace: &str, name: &str) -> Result<(), HostControlError>;

    /// Every workload in `namespace`. A host that cannot enumerate fails with `ListUnsupported`, and
    /// reconciliation falls back to the ledger.
    async fn list(&self, namespace: &str) -> Result<Vec<WorkloadEntry>, HostControlError>;
}
