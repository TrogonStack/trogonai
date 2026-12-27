//! Targeted dispatch: the assignments the broker addresses to this worker alone, kept in an [`AttemptLedger`] so a
//! cleanup is confirmed only once the attempt's actor is gone or retained, and a failed one is retried.
//!
//! Actor names are derived from the lease before anything is created, so the attempt's actor address is recorded as
//! its receipt first. A cleanup can then always name the actor, after a failed allocation and after a crash in the
//! middle of one.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use tokio::sync::watch;
use trogon_sandbox_contract::{
    CancelIntent, LeaseAttemptIdentity, LeaseId, LeaseRequest, ProviderCleanupRequest, ProviderCleanupResponse,
    ProviderDispatchPayload, ProviderKind, ProviderLease, TenantId,
};
use trogon_sandbox_protocol::{AttemptLedger, TargetedHost};

use super::active_lease::{actor_sandbox_id, split_actor_sandbox_id};
use super::{Settled, SubstrateDispatchError, SubstrateError, SubstrateProvider, actor_uid};
use crate::actor_index::ActorEntry;
use crate::ate_client::AteError;
use crate::naming::{ActorName, Atespace};
use crate::proto;

/// The worker's targeted dispatch state: its ledger, when it keeps one, and whether it serves every subject yet.
#[derive(Default)]
pub(crate) struct TargetedState {
    ledger: OnceLock<Arc<AttemptLedger>>,
    ready: watch::Sender<bool>,
}

/// The actor that serves `req` under `lease_id`: a named lease's tenant-scoped actor, or one named for the lease.
pub(super) fn actor_address(req: &LeaseRequest, lease_id: &LeaseId) -> Result<(Atespace, ActorName), SubstrateError> {
    let atespace = Atespace::for_tenant(&req.tenant)?;
    let actor = match &req.name {
        Some(name) => ActorName::for_named_lease(&atespace, name.as_str()),
        None => ActorName::for_lease(lease_id)?,
    };
    Ok((atespace, actor))
}

impl SubstrateProvider {
    /// Keeps targeted dispatches in `ledger`, whose worker id this provider takes as its own.
    pub fn configure_dispatch_ledger(&self, ledger: Arc<AttemptLedger>) -> Result<(), SubstrateDispatchError> {
        if ledger.worker_id() != self.worker_id() {
            return Err(SubstrateDispatchError::ForeignLedger);
        }
        self.targeted
            .ledger
            .set(ledger)
            .map_err(|_| SubstrateDispatchError::AlreadyConfigured)
    }

    /// The ledger targeted dispatches are kept in, when the worker keeps one.
    pub fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        self.targeted.ledger.get()
    }

    /// Marks the worker as serving every subject it answers on, which lets its heartbeats start.
    pub fn mark_ready(&self) {
        self.targeted.ready.send_replace(true);
    }

    /// Waits until the worker serves every subject it answers on.
    pub async fn wait_ready(&self) {
        let mut ready = self.targeted.ready.subscribe();
        let _ = ready.wait_for(|ready| *ready).await;
    }

    /// Leases the actor a targeted dispatch names, once per attempt. A repeat gets the first receipt, but only while
    /// this worker still holds the lease, so a replay after a restart is answered only for an actor recovery adopted.
    pub async fn lease_dispatch(
        &self,
        dispatch: &ProviderDispatchPayload,
    ) -> Result<ProviderLease, SubstrateDispatchError> {
        let ledger = self.dispatch_ledger().ok_or(SubstrateDispatchError::NotConfigured)?;
        let target = dispatch.target.clone().ok_or(SubstrateDispatchError::Untargeted)?;
        // Refused before the attempt is recorded, so a refusal leaves no receipt behind.
        trogon_sandbox_protocol::refuse_vault_binding(
            ProviderKind::Substrate,
            dispatch.request.spec.vault_binding(),
            "the substrate provider has no egress proxy path to substitute the sentinel",
        )
        .map_err(SubstrateError::from)?;
        if &target.worker_id != ledger.worker_id() {
            return Err(SubstrateDispatchError::TargetMismatch);
        }
        let identity = LeaseAttemptIdentity {
            lease_id: dispatch.lease_id.clone(),
            provider: ProviderKind::Substrate,
            target,
        };
        let receipt = ledger
            .dispatch(&identity, &dispatch.request.tenant, || async {
                let (atespace, actor) = actor_address(&dispatch.request, &dispatch.lease_id)?;
                let mut planned = self.grant(&dispatch.lease_id, actor_sandbox_id(&atespace, &actor))?;
                planned.epoch = identity.target.epoch;
                ledger.record_backend_receipt(&identity, planned).await?;
                let mut lease = self.lease_inner(&dispatch.request, &dispatch.lease_id).await?;
                lease.epoch = identity.target.epoch;
                Ok::<_, SubstrateDispatchError>(lease)
            })
            .await?;
        if self.active_lease(&dispatch.lease_id).await.is_none() {
            return Err(SubstrateDispatchError::NotHeld);
        }
        Ok(receipt)
    }

    /// Ends the attempt a targeted cleanup names and records the result. A lease this worker holds, including one
    /// recovery adopted after a restart, ends as a cancel ends it: a named persistent lease's actor is suspended and
    /// retained, anything else is deleted. Otherwise the actor the receipt names is deleted if this attempt still
    /// claims it. An attempt with no receipt created nothing.
    /// `tenant` is the tenant the cleanup was signed for, if any; the ledger refuses one signed for another tenant.
    pub async fn cleanup_dispatch(
        &self,
        request: &ProviderCleanupRequest,
        tenant: Option<&TenantId>,
    ) -> ProviderCleanupResponse {
        let failed = |error: SubstrateDispatchError| ProviderCleanupResponse::Failed {
            identity: request.identity.clone(),
            message: error.to_string(),
        };
        let Some(ledger) = self.dispatch_ledger() else {
            return failed(SubstrateDispatchError::NotConfigured);
        };
        if request.identity.provider != ProviderKind::Substrate
            || &request.identity.target.worker_id != ledger.worker_id()
        {
            return failed(SubstrateDispatchError::TargetMismatch);
        }
        ledger
            .cleanup(request, tenant, |state| async move {
                if state.backend_cleaned {
                    return Ok(());
                }
                let Some(receipt) = state.receipt else {
                    return Ok(());
                };
                let (atespace, actor) = split_actor_sandbox_id(receipt.sandbox_id.as_str())
                    .ok_or(SubstrateDispatchError::UnreadableReceipt)?;
                self.release_attempt(&state.identity.lease_id, atespace, actor, state.intent)
                    .await
            })
            .await
    }

    async fn release_attempt(
        &self,
        lease_id: &LeaseId,
        atespace: &str,
        actor: &str,
        intent: CancelIntent,
    ) -> Result<(), SubstrateDispatchError> {
        if self.active_lease(lease_id).await.is_some() {
            // Whether it ended the actor or found a newer lease of the same name holding it, nothing of this attempt
            // remains.
            let _ended = self.cancel_expected(lease_id, intent, None).await?;
            return Ok(());
        }
        let entry = self
            .index
            .get(atespace, actor)
            .await
            .map_err(|error| SubstrateError::Ownership(error.to_string()))?;
        let Some(entry) = entry else {
            return Ok(());
        };
        let ours = entry
            .owner
            .as_ref()
            .is_some_and(|owner| owner.worker_id == *self.worker_id());
        // Another lease's claim, or a named lease's retained state, is not this attempt's to end.
        if entry.lease_id != *lease_id || entry.retained || !ours {
            return Ok(());
        }
        let Some(entry) = self.bind_unconfirmed(entry).await? else {
            return Ok(());
        };
        // A named lease that did not ask to be disposable keeps its actor as the tenant's state, as a cancel would.
        if entry.named && !entry.disposable && intent == CancelIntent::Release {
            return self.retain_unheld(&entry).await;
        }
        if self.reap_owned(&entry).await? {
            Ok(())
        } else {
            Err(SubstrateDispatchError::NotHeld)
        }
    }

    /// Suspends the actor of a named lease this worker no longer holds and records it as retained, as a cancel of the
    /// held lease would. An actor that is already gone leaves nothing to keep, so its claim is dropped.
    async fn retain_unheld(&self, entry: &ActorEntry) -> Result<(), SubstrateDispatchError> {
        let tenant = TenantId::new(entry.atespace.clone()).map_err(SubstrateError::from)?;
        let atespace = Atespace::for_tenant(&tenant).map_err(SubstrateError::from)?;
        let actor = entry
            .actor_name()
            .ok_or_else(|| SubstrateError::Ownership("unrecognized actor identity".into()))?;
        let _guard = self.lock_actor(&atespace, &actor).await;
        match self.settle_owned(entry).await? {
            Settled::Gone => self.exchange_ownership(Some(entry), None).await?,
            Settled::Suspended => {
                self.confirm_retained_snapshot(entry).await?;
                let mut retained = entry.clone();
                retained.retained = true;
                self.exchange_ownership(Some(entry), Some(&retained)).await?;
            }
            Settled::Crashed => {
                return Err(SubstrateError::Ownership(
                    "crashed named actor may retain durable snapshot history; explicit purge is required".into(),
                )
                .into());
            }
        }
        Ok(())
    }

    /// An allocation that failed, or stopped, between taking its claim and creating its actor leaves a claim with no
    /// actor UID. The claim was taken exclusively before the create, so an actor under its name can only be this
    /// attempt's: an absent one means nothing was created and the claim is dropped (`None`), and a present one has its
    /// UID bound to the claim so it can be deleted like any other.
    async fn bind_unconfirmed(&self, entry: ActorEntry) -> Result<Option<ActorEntry>, SubstrateDispatchError> {
        if entry.owner.as_ref().is_none_or(|owner| owner.actor_uid.is_some()) {
            return Ok(Some(entry));
        }
        let actor_ref = proto::ObjectRef {
            atespace: entry.atespace.clone(),
            name: entry.actor.clone(),
        };
        let actor = match self.control.get_actor(actor_ref).await {
            Ok(actor) => actor,
            Err(AteError::NotFound { .. }) => {
                self.exchange_ownership(Some(&entry), None).await?;
                return Ok(None);
            }
            Err(error) => return Err(SubstrateError::from(error).into()),
        };
        let mut bound = entry.clone();
        if let Some(owner) = bound.owner.as_mut() {
            owner.actor_uid = Some(actor_uid(&actor)?);
        }
        self.exchange_ownership(Some(&entry), Some(&bound)).await?;
        Ok(Some(bound))
    }
}

/// The assignments addressed to this substrate worker alone, served through
/// [`serve_targeted`](trogon_sandbox_protocol::serve_targeted).
pub(crate) struct SubstrateTargetedHost {
    pub(crate) provider: Arc<SubstrateProvider>,
}

#[async_trait]
impl TargetedHost for SubstrateTargetedHost {
    const PROVIDER: ProviderKind = ProviderKind::Substrate;
    type Error = SubstrateDispatchError;

    fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        self.provider.dispatch_ledger()
    }

    async fn dispatch(&self, payload: ProviderDispatchPayload) -> Result<ProviderLease, SubstrateDispatchError> {
        self.provider.lease_dispatch(&payload).await
    }

    async fn cleanup(&self, request: &ProviderCleanupRequest, tenant: &TenantId) -> ProviderCleanupResponse {
        self.provider.cleanup_dispatch(request, Some(tenant)).await
    }
}
