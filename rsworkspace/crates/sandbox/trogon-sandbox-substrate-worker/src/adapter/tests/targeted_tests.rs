//! Targeted dispatch on the provider: each attempt is leased once and recorded in the dispatch ledger with its actor
//! address, and a cleanup is confirmed only once the actor is gone, or retained for a named persistent lease. A failed
//! delete is retried, and a restart keeps both the lease and its cleanup.

use std::path::Path;

use serde_json::json;
use tempfile::TempDir;
use trogon_sandbox_contract::{
    LeaseAttemptIdentity, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind,
    WorkerId,
};
use trogon_sandbox_protocol::AttemptLedgerError;

use super::super::tests_support::{
    FakeControl, TARGETED_ATTEMPT as ATTEMPT, TestResult, attempt_target, cleanup_request, lease_request, test_ledger,
};
use super::lease_tests::{healthy_agent, provider_serving};
use super::*;
use crate::actor_index::ActorIndex;
use crate::ate_client::AteError;

type Boxed<T> = Result<T, Box<dyn Error>>;

/// A provider with a dispatch ledger, over `control` and `index`, whose agent serves `lease`.
async fn targeted(
    control: &Arc<FakeControl>,
    index: &Arc<MemoryActorIndex>,
    lease: &ActiveLease,
    directory: &Path,
    worker: Option<&WorkerId>,
) -> Boxed<SubstrateProvider> {
    let mut provider = provider_serving(control.clone(), index.clone(), lease, healthy_agent()).await?;
    if let Some(worker) = worker {
        provider = provider.with_worker_id(worker.clone());
    }
    let ledger = test_ledger(directory, provider.worker_id())?;
    provider.configure_dispatch_ledger(ledger)?;
    Ok(provider)
}

/// A targeted provider serving one lease, with the fakes and ledger directory it runs on.
struct Rig {
    control: Arc<FakeControl>,
    index: Arc<MemoryActorIndex>,
    directory: TempDir,
    lease_id: LeaseId,
    lease: ActiveLease,
    provider: SubstrateProvider,
}

impl Rig {
    async fn start(lease_id: &str, lease: ActiveLease) -> Boxed<Self> {
        let control = Arc::new(FakeControl::running().with_transitions());
        let index = Arc::new(MemoryActorIndex::default());
        let directory = tempfile::tempdir()?;
        let provider = targeted(&control, &index, &lease, directory.path(), None).await?;
        Ok(Self {
            control,
            index,
            directory,
            lease_id: LeaseId::new(lease_id),
            lease,
            provider,
        })
    }

    async fn anonymous(lease_id: &str) -> Boxed<Self> {
        Self::start(lease_id, anonymous(&LeaseId::new(lease_id), false, None)?).await
    }
}

fn dispatch(
    provider: &SubstrateProvider,
    lease_id: &LeaseId,
    name: Option<&str>,
    persistent: bool,
) -> Boxed<ProviderDispatchPayload> {
    Ok(serde_json::from_value(json!({
        "lease_id": lease_id.as_str(),
        "request": serde_json::to_value(lease_request(name, persistent)?)?,
        "target": serde_json::to_value(attempt_target(provider.worker_id())?)?,
    }))?)
}

fn cleanup(provider: &SubstrateProvider, lease_id: &LeaseId) -> Boxed<ProviderCleanupRequest> {
    cleanup_request(provider.worker_id(), lease_id)
}

/// Records `lease`'s actor as the attempt's receipt, as a dispatch does before it creates anything.
async fn seed_receipt(provider: &SubstrateProvider, lease_id: &LeaseId, lease: &ActiveLease) -> TestResult {
    let ledger = provider.dispatch_ledger().ok_or("no ledger")?;
    let identity = LeaseAttemptIdentity {
        lease_id: lease_id.clone(),
        provider: ProviderKind::Substrate,
        target: attempt_target(provider.worker_id())?,
    };
    let receipt = provider.grant(lease_id, lease.sandbox_id())?;
    ledger
        .dispatch(
            &identity,
            &trogon_sandbox_contract::TenantId::new("tenant-a")?,
            || async { Ok::<_, SubstrateDispatchError>(receipt) },
        )
        .await?;
    Ok(())
}

fn cleaned(response: &ProviderCleanupResponse) -> bool {
    matches!(response, ProviderCleanupResponse::Cleaned { .. })
}

#[tokio::test]
async fn a_targeted_receipt_names_the_worker_attempt_epoch_and_actor() -> TestResult {
    let Rig {
        lease_id,
        lease,
        provider,
        directory: _directory,
        ..
    } = Rig::anonymous("01J0").await?;

    let receipt = provider
        .lease_dispatch(&dispatch(&provider, &lease_id, None, false)?)
        .await?;

    assert_eq!(receipt.sandbox_id.as_str(), lease.sandbox_id());
    assert_eq!(receipt.worker_id.as_ref(), Some(provider.worker_id()));
    assert_eq!(receipt.attempt_id.as_ref().map(|id| id.as_str()), Some(ATTEMPT));
    assert_eq!(receipt.epoch.map(|epoch| epoch.get()), Some(1));
    assert_eq!(provider.current_lease_count().await, 1);
    Ok(())
}

#[tokio::test]
async fn a_repeated_attempt_returns_the_first_receipt_without_a_second_allocation() -> TestResult {
    let Rig {
        control,
        lease_id,
        provider,
        directory: _directory,
        ..
    } = Rig::anonymous("01J0").await?;
    let payload = dispatch(&provider, &lease_id, None, false)?;

    let first = provider.lease_dispatch(&payload).await?;
    let resumes = control.resume_count();
    let again = provider.lease_dispatch(&payload).await?;

    assert_eq!(first, again);
    assert_eq!(
        control.resume_count(),
        resumes,
        "a repeat must not touch the actor again"
    );
    Ok(())
}

#[tokio::test]
async fn a_dispatch_for_another_worker_or_without_an_attempt_is_refused() -> TestResult {
    let Rig {
        lease_id,
        provider,
        directory: _directory,
        ..
    } = Rig::anonymous("01J0").await?;
    let mut foreign = dispatch(&provider, &lease_id, None, false)?;
    if let Some(target) = foreign.target.as_mut() {
        target.worker_id = WorkerId::new("someone-else")?;
    }
    let mut untargeted = dispatch(&provider, &lease_id, None, false)?;
    untargeted.target = None;

    let foreign = provider.lease_dispatch(&foreign).await;
    let untargeted = provider.lease_dispatch(&untargeted).await;

    assert!(
        matches!(foreign, Err(SubstrateDispatchError::TargetMismatch)),
        "{foreign:?}"
    );
    assert!(
        matches!(untargeted, Err(SubstrateDispatchError::Untargeted)),
        "{untargeted:?}"
    );
    assert_eq!(provider.current_lease_count().await, 0);
    Ok(())
}

#[tokio::test]
async fn a_cleanup_deletes_an_anonymous_actor_once_and_a_repeat_is_confirmed_without_deleting() -> TestResult {
    let Rig {
        control,
        lease_id,
        lease,
        provider,
        directory: _directory,
        ..
    } = Rig::anonymous("01J0").await?;
    provider
        .lease_dispatch(&dispatch(&provider, &lease_id, None, false)?)
        .await?;

    let first = provider.cleanup_dispatch(&cleanup(&provider, &lease_id)?, None).await;
    let again = provider.cleanup_dispatch(&cleanup(&provider, &lease_id)?, None).await;

    assert!(cleaned(&first), "{first:?}");
    assert!(cleaned(&again), "{again:?}");
    assert_eq!(control.delete_count(), 1);
    assert!(indexed(&provider, &lease).await?.is_none());
    assert_eq!(provider.current_lease_count().await, 0);
    Ok(())
}

/// A named persistent lease's actor is the tenant's saved state, so its cleanup suspends and retains it, as a cancel
/// does, and still confirms the attempt as cleaned.
#[tokio::test]
async fn a_cleanup_of_a_named_persistent_lease_retains_its_suspended_actor() -> TestResult {
    let Rig {
        control,
        lease_id,
        lease,
        provider,
        directory: _directory,
        ..
    } = Rig::start("01J1", named("work", true)?).await?;
    provider
        .lease_dispatch(&dispatch(&provider, &lease_id, Some("work"), true)?)
        .await?;

    let response = provider.cleanup_dispatch(&cleanup(&provider, &lease_id)?, None).await;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(control.delete_count(), 0);
    assert!(indexed(&provider, &lease).await?.is_some_and(|entry| entry.retained));
    assert_eq!(provider.current_lease_count().await, 0);
    Ok(())
}

#[tokio::test]
async fn a_failed_delete_is_reported_and_a_retry_deletes_the_actor() -> TestResult {
    let Rig {
        control,
        lease_id,
        lease,
        provider,
        directory: _directory,
        ..
    } = Rig::anonymous("01J0").await?;
    provider
        .lease_dispatch(&dispatch(&provider, &lease_id, None, false)?)
        .await?;
    control.fail_delete_with(AteError::Unavailable {
        message: "control plane down".into(),
    });

    let failed = provider.cleanup_dispatch(&cleanup(&provider, &lease_id)?, None).await;

    assert!(matches!(failed, ProviderCleanupResponse::Failed { .. }), "{failed:?}");
    assert_eq!(provider.current_lease_count().await, 1, "the actor is still held");
    control.recover_deletes();

    let retried = provider.cleanup_dispatch(&cleanup(&provider, &lease_id)?, None).await;

    assert!(cleaned(&retried), "{retried:?}");
    assert!(indexed(&provider, &lease).await?.is_none());
    assert_eq!(provider.current_lease_count().await, 0);
    Ok(())
}

#[tokio::test]
async fn a_dispatch_after_its_cleanup_is_refused_without_an_actor() -> TestResult {
    let Rig {
        lease_id,
        lease,
        provider,
        directory: _directory,
        ..
    } = Rig::anonymous("01J0").await?;
    let cleaned_up = provider.cleanup_dispatch(&cleanup(&provider, &lease_id)?, None).await;
    assert!(cleaned(&cleaned_up), "{cleaned_up:?}");

    let late = provider
        .lease_dispatch(&dispatch(&provider, &lease_id, None, false)?)
        .await;

    assert!(
        matches!(late, Err(SubstrateDispatchError::Ledger(AttemptLedgerError::Cancelled))),
        "{late:?}"
    );
    assert!(indexed(&provider, &lease).await?.is_none());
    Ok(())
}

/// After a restart the ledger keeps the worker id, so recovery adopts the actor again: the lease counts, a replayed
/// dispatch gets its first receipt, and the cleanup still deletes the actor.
#[tokio::test]
async fn after_a_restart_recovery_adopts_the_lease_and_its_cleanup_deletes_the_actor() -> TestResult {
    let Rig {
        control,
        index,
        lease_id,
        lease,
        provider,
        directory,
        ..
    } = Rig::anonymous("01J0").await?;
    let payload = dispatch(&provider, &lease_id, None, false)?;
    let receipt = provider.lease_dispatch(&payload).await?;
    let worker = provider.worker_id().clone();
    drop(provider);

    let restarted = targeted(&control, &index, &lease, directory.path(), Some(&worker)).await?;
    let report = crate::recovery::recover(&restarted).await?;
    assert_eq!(report.adopted, 1, "{report:?}");
    assert_eq!(restarted.current_lease_count().await, 1);
    assert_eq!(restarted.lease_dispatch(&payload).await?, receipt);

    let response = restarted.cleanup_dispatch(&cleanup(&restarted, &lease_id)?, None).await;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(control.delete_count(), 1);
    assert!(indexed(&restarted, &lease).await?.is_none());
    assert_eq!(restarted.current_lease_count().await, 0);
    Ok(())
}

/// A replayed dispatch is answered only for an actor this worker holds; a receipt alone proves nothing after the actor
/// went away while the worker was down.
#[tokio::test]
async fn after_a_restart_a_replay_for_an_actor_that_is_gone_is_refused() -> TestResult {
    let Rig {
        control,
        index,
        lease_id,
        lease,
        provider,
        directory,
        ..
    } = Rig::anonymous("01J0").await?;
    let payload = dispatch(&provider, &lease_id, None, false)?;
    provider.lease_dispatch(&payload).await?;
    let worker = provider.worker_id().clone();
    drop(provider);

    let restarted = targeted(&control, &index, &lease, directory.path(), Some(&worker)).await?;
    assert_eq!(
        restarted.current_lease_count().await,
        1,
        "the ledger still holds the attempt's actor, so its capacity is not free"
    );
    let replay = restarted.lease_dispatch(&payload).await;

    assert!(matches!(replay, Err(SubstrateDispatchError::NotHeld)), "{replay:?}");
    Ok(())
}

/// The actor address is recorded before anything is created, so a failed allocation is still cleaned up.
#[tokio::test]
async fn a_failed_allocation_is_cleaned_up() -> TestResult {
    let Rig {
        control,
        lease_id,
        lease,
        provider,
        directory: _directory,
        ..
    } = Rig::anonymous("01J0").await?;
    control.fail_create_with(AteError::Unavailable {
        message: "no capacity".into(),
    });

    let failed = provider
        .lease_dispatch(&dispatch(&provider, &lease_id, None, false)?)
        .await;
    assert!(failed.is_err(), "{failed:?}");
    let ledger = provider.dispatch_ledger().ok_or("no ledger")?;
    let states = ledger.try_states().await?;
    assert_eq!(
        states
            .first()
            .and_then(|state| state.receipt.as_ref())
            .map(|receipt| receipt.sandbox_id.as_str()),
        Some(lease.sandbox_id().as_str()),
        "the actor address was recorded before the create"
    );

    let response = provider.cleanup_dispatch(&cleanup(&provider, &lease_id)?, None).await;

    assert!(cleaned(&response), "{response:?}");
    assert!(indexed(&provider, &lease).await?.is_none());
    Ok(())
}

/// An attempt's claim with no confirmed actor UID, from an allocation that stopped between the claim and the create,
/// with the receipt recorded as a dispatch records it.
async fn unconfirmed_attempt(
    provider: &SubstrateProvider,
    index: &MemoryActorIndex,
    lease_id: &LeaseId,
    lease: &ActiveLease,
) -> TestResult {
    let mut unbound = owned_entry(provider, lease_id, lease)?;
    if let Some(owner) = unbound.owner.as_mut() {
        owner.actor_uid = None;
    }
    index.put(&unbound).await?;
    seed_receipt(provider, lease_id, lease).await
}

/// The claim was taken exclusively before the create, so an actor under its name is this attempt's: its UID is bound
/// to the claim and it is deleted.
#[tokio::test]
async fn an_unconfirmed_claim_whose_actor_exists_is_bound_and_deleted() -> TestResult {
    let Rig {
        control,
        index,
        lease_id,
        lease,
        provider,
        directory: _directory,
        ..
    } = Rig::anonymous("01J0").await?;
    unconfirmed_attempt(&provider, &index, &lease_id, &lease).await?;

    let response = provider.cleanup_dispatch(&cleanup(&provider, &lease_id)?, None).await;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(control.delete_count(), 1);
    assert!(indexed(&provider, &lease).await?.is_none());
    Ok(())
}

/// No actor under the claim's name means the create never happened, so the claim is dropped and nothing is deleted.
#[tokio::test]
async fn an_unconfirmed_claim_whose_actor_is_absent_is_dropped() -> TestResult {
    let Rig {
        control,
        index,
        lease_id,
        lease,
        provider,
        directory: _directory,
        ..
    } = Rig::anonymous("01J0").await?;
    unconfirmed_attempt(&provider, &index, &lease_id, &lease).await?;
    control.fail_get_with(AteError::NotFound {
        message: "no such actor".into(),
    });

    let response = provider.cleanup_dispatch(&cleanup(&provider, &lease_id)?, None).await;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(control.delete_count(), 0);
    assert!(indexed(&provider, &lease).await?.is_none());
    Ok(())
}

/// A named actor that a newer lease has taken over is not the old attempt's to end.
#[tokio::test]
async fn a_cleanup_leaves_an_actor_a_newer_lease_now_claims() -> TestResult {
    let Rig {
        control,
        index,
        lease_id,
        lease,
        provider,
        directory: _directory,
        ..
    } = Rig::start("01J1", named("work", false)?).await?;
    seed_receipt(&provider, &lease_id, &lease).await?;
    index
        .put(&owned_entry(&provider, &LeaseId::new("01J9"), &lease)?)
        .await?;

    let response = provider.cleanup_dispatch(&cleanup(&provider, &lease_id)?, None).await;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(control.delete_count(), 0);
    assert!(
        indexed(&provider, &lease)
            .await?
            .is_some_and(|entry| entry.lease_id == LeaseId::new("01J9"))
    );
    Ok(())
}

/// The worker after a restart that recovery did not adopt the lease in: a new provider on the same ledger, holding
/// nothing.
async fn restarted_unadopted(
    control: &Arc<FakeControl>,
    index: &Arc<MemoryActorIndex>,
    lease: &ActiveLease,
    directory: &Path,
    provider: SubstrateProvider,
) -> Boxed<SubstrateProvider> {
    let worker = provider.worker_id().clone();
    drop(provider);
    targeted(control, index, lease, directory, Some(&worker)).await
}

/// A named persistent lease keeps its actor as the tenant's state even when the worker no longer holds the lease, as
/// after a restart whose recovery did not adopt it: its release suspends and retains the actor instead of deleting it.
#[tokio::test]
async fn an_unheld_named_persistent_lease_keeps_its_actor_on_release() -> TestResult {
    let Rig {
        control,
        index,
        directory,
        lease_id,
        lease,
        provider,
        ..
    } = Rig::start("01J1", named("work", true)?).await?;
    provider
        .lease_dispatch(&dispatch(&provider, &lease_id, Some("work"), true)?)
        .await?;
    let restarted = restarted_unadopted(&control, &index, &lease, directory.path(), provider).await?;
    assert!(
        restarted.active_lease(&lease_id).await.is_none(),
        "the restart holds nothing"
    );

    let response = restarted.cleanup_dispatch(&cleanup(&restarted, &lease_id)?, None).await;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(
        control.delete_count(),
        0,
        "the tenant's saved actor must not be deleted"
    );
    assert!(indexed(&restarted, &lease).await?.is_some_and(|entry| entry.retained));
    Ok(())
}

/// A named lease that asked not to persist records that in its claim, so its actor is deleted even when unheld.
#[tokio::test]
async fn an_unheld_named_disposable_lease_deletes_its_actor_on_release() -> TestResult {
    let Rig {
        control,
        index,
        directory,
        lease_id,
        lease,
        provider,
        ..
    } = Rig::start("01J1", named("work", false)?).await?;
    provider
        .lease_dispatch(&dispatch(&provider, &lease_id, Some("work"), false)?)
        .await?;
    assert!(indexed(&provider, &lease).await?.is_some_and(|entry| entry.disposable));
    let restarted = restarted_unadopted(&control, &index, &lease, directory.path(), provider).await?;

    let response = restarted.cleanup_dispatch(&cleanup(&restarted, &lease_id)?, None).await;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(control.delete_count(), 1);
    assert!(indexed(&restarted, &lease).await?.is_none());
    Ok(())
}

/// A purge ends the actor of a named persistent lease too, held or not.
#[tokio::test]
async fn an_unheld_named_persistent_lease_is_deleted_on_purge() -> TestResult {
    let Rig {
        control,
        index,
        directory,
        lease_id,
        lease,
        provider,
        ..
    } = Rig::start("01J1", named("work", true)?).await?;
    provider
        .lease_dispatch(&dispatch(&provider, &lease_id, Some("work"), true)?)
        .await?;
    let restarted = restarted_unadopted(&control, &index, &lease, directory.path(), provider).await?;
    let mut purge = cleanup(&restarted, &lease_id)?;
    purge.intent = CancelIntent::Purge;

    let response = restarted.cleanup_dispatch(&purge, None).await;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(control.delete_count(), 1);
    assert!(indexed(&restarted, &lease).await?.is_none());
    Ok(())
}

/// Recovery reads the recorded intent, so an adopted named lease that asked not to persist is deleted by its cleanup.
#[tokio::test]
async fn recovery_adopts_a_named_disposable_lease_as_disposable() -> TestResult {
    let Rig {
        control,
        index,
        directory,
        lease_id,
        lease,
        provider,
        ..
    } = Rig::start("01J1", named("work", false)?).await?;
    provider
        .lease_dispatch(&dispatch(&provider, &lease_id, Some("work"), false)?)
        .await?;
    let restarted = restarted_unadopted(&control, &index, &lease, directory.path(), provider).await?;
    let report = crate::recovery::recover(&restarted).await?;
    assert_eq!(report.adopted, 1, "{report:?}");
    assert!(
        restarted
            .active_lease(&lease_id)
            .await
            .is_some_and(|held| !held.persistent)
    );

    let response = restarted.cleanup_dispatch(&cleanup(&restarted, &lease_id)?, None).await;

    assert!(cleaned(&response), "{response:?}");
    assert_eq!(control.delete_count(), 1);
    Ok(())
}

#[tokio::test]
async fn a_targeted_vault_binding_dispatch_is_refused_before_it_is_recorded() -> TestResult {
    let Rig {
        lease_id,
        provider,
        directory: _directory,
        ..
    } = Rig::anonymous("01J0").await?;
    let mut payload = serde_json::to_value(dispatch(&provider, &lease_id, None, false)?)?;
    payload["request"]["spec"]["vault_binding"] =
        serde_json::json!({"session_id": "session-1", "inject_hosts": ["api.example.com"]});
    payload["request"]["spec"]["network_policy"] = serde_json::json!({"user_defined": {"rules": [{"domain":"api.example.com"}], "allow_ranges": [], "deny_ranges": []}});
    let payload: ProviderDispatchPayload = serde_json::from_value(payload)?;

    let result = provider.lease_dispatch(&payload).await;

    assert!(matches!(
        result,
        Err(SubstrateDispatchError::Provider(
            SubstrateError::VaultBindingUnsupported(_)
        ))
    ));
    assert_eq!(provider.current_lease_count().await, 0);
    Ok(())
}
