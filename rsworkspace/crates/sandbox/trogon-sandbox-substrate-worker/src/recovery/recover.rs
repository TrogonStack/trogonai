use std::collections::BTreeSet;

use tracing::{info, warn};
use trogon_sandbox_contract::LeaseId;
use trogon_sandbox_protocol::LostBackend;

use super::adopt::adopt;
use super::prune::prune;
use super::{RecoveryError, RecoveryReport};
use crate::actor_index::ActorUid;
use crate::adapter::SubstrateProvider;
use crate::ate_client::AteError;
use crate::proto;

/// Rebuilds the worker's active-lease map after a restart.
///
/// A restarted worker has actors it is still responsible for and no memory of them. Until
/// they are back in the active map, `run_command` for those leases matches no worker and the
/// broker times out, so this runs before the NATS subscriptions do.
///
/// A dispatched lease whose actor is gone, or could not be confirmed cleaned up, is recorded lost
/// in the dispatch ledger so the broker ends it. Unless the control plane failed to answer for
/// some actor, a ready attempt whose lease has no index entry at all is recorded lost too.
pub async fn recover(provider: &SubstrateProvider) -> Result<RecoveryReport, RecoveryError> {
    let entries = provider.index().all().await?;
    let mut report = RecoveryReport::default();
    // Every indexed lease is settled one entry at a time below, so the closing sweep skips them all.
    let indexed: BTreeSet<LeaseId> = entries.iter().map(|entry| entry.lease_id.clone()).collect();
    // Whether the control plane failed to answer for some actor, so the sweep cannot tell what is gone.
    let mut unreachable = false;

    for entry in entries {
        // A retained entry is a named lease's parked state, not a live lease. Adopting it
        // would hand the worker a lease the broker does not think exists, and cancelling
        // that lease would delete the state the tenant is paying to keep.
        if entry.retained {
            report.retained += 1;
            continue;
        }
        let Some(owner) = &entry.owner else {
            warn!(actor = %entry.actor, "actor ownership is unbound; recovery requires explicit reconciliation");
            continue;
        };
        if owner.worker_id != *provider.worker_id() || owner.actor_uid.is_none() {
            continue;
        }

        let actor_ref = proto::ObjectRef {
            atespace: entry.atespace.clone(),
            name: entry.actor.clone(),
        };

        match provider.control().get_actor(actor_ref).await {
            Ok(actor) => {
                let actual_uid = actor
                    .metadata
                    .as_ref()
                    .and_then(|metadata| ActorUid::try_from(metadata.uid.clone()).ok());
                if actual_uid.is_none() || actual_uid.as_ref() != owner.actor_uid.as_ref() {
                    warn!(actor = %entry.actor, "actor resource UID is unconfirmed; preserving its ownership claim");
                    continue;
                }
                match provider.index().compare_exchange(Some(&entry), Some(&entry)).await {
                    Ok(true) => {}
                    other => {
                        warn!(result = ?other, actor = %entry.actor, "actor claim could not be confirmed during recovery");
                        continue;
                    }
                }
                if adopt(provider, &entry, &actor).await {
                    report.adopted += 1;
                } else {
                    match provider.reap_owned(&entry).await {
                        Ok(removed) => {
                            report.pruned += usize::from(removed);
                            if removed {
                                report_lost(provider, &entry.lease_id, LostBackend::Gone).await;
                            }
                        }
                        Err(error) => {
                            warn!(%error, actor = %entry.actor, "inactive actor cleanup is unresolved; retaining its receipt");
                            report_lost(provider, &entry.lease_id, LostBackend::Unknown).await;
                        }
                    }
                }
            }
            Err(AteError::NotFound { .. }) => {
                // The ledger learns the loss before the entry goes, so a crash in between reports it again.
                report_lost(provider, &entry.lease_id, LostBackend::Gone).await;
                report.pruned += usize::from(prune(provider, &entry).await);
            }
            // An unreachable control plane is not evidence that an actor is gone. Leaving
            // the entry means the next pass reconsiders it; deleting it would orphan a live
            // actor with no way back.
            Err(e) => {
                warn!(error = %e, actor = %entry.actor, "could not verify actor during recovery; leaving the index entry alone");
                unreachable = true;
            }
        }
    }
    if !unreachable {
        report_unindexed(provider, &indexed).await;
    }

    info!(
        adopted = report.adopted,
        pruned = report.pruned,
        retained = report.retained,
        "substrate worker recovery complete"
    );
    Ok(report)
}

/// Records `lease` lost in the dispatch ledger, when the worker keeps one.
async fn report_lost(provider: &SubstrateProvider, lease: &LeaseId, backend: LostBackend) {
    let Some(ledger) = provider.dispatch_ledger() else {
        return;
    };
    match ledger.record_lease_lost(lease, backend).await {
        Ok(Some(_)) => warn!(lease_id = %lease, ?backend, "substrate lease lost across the restart"),
        Ok(None) => {}
        Err(error) => warn!(%error, lease_id = %lease, "could not record a lost substrate lease"),
    }
}

/// Records lost every ready attempt in the dispatch ledger whose lease is not in `indexed`.
async fn report_unindexed(provider: &SubstrateProvider, indexed: &BTreeSet<LeaseId>) {
    let Some(ledger) = provider.dispatch_ledger() else {
        return;
    };
    match ledger.record_unadopted_lost(indexed).await {
        Ok(lost) => {
            for identity in lost {
                warn!(lease_id = %identity.lease_id, "substrate lease has no actor after the restart");
            }
        }
        Err(error) => warn!(%error, "could not record the substrate leases recovery left unadopted"),
    }
}
