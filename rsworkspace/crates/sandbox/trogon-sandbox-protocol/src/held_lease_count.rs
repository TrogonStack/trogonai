use std::collections::BTreeSet;

use trogon_sandbox_contract::LeaseId;

use crate::AttemptLedger;

/// How many leases a worker holds: the `served` ones it has in memory, and the ones its dispatch `ledger` still holds
/// a receipt for, such as those a restart lost track of. Each holds a backend resource until its cleanup arrives, so
/// a heartbeat must not report that capacity as free. A lease in both counts once. A ledger that cannot be read leaves
/// only the served leases counted.
pub async fn held_lease_count(ledger: Option<&AttemptLedger>, served: impl IntoIterator<Item = LeaseId>) -> usize {
    let mut leases: BTreeSet<LeaseId> = served.into_iter().collect();
    if let Some(ledger) = ledger {
        match ledger.held_leases().await {
            Ok(held) => leases.extend(held),
            Err(error) => tracing::warn!(%error, "the dispatch ledger could not be read for the lease count"),
        }
    }
    leases.len()
}
