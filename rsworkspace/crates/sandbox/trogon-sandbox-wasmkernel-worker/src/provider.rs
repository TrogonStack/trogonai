use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{
    CancelIntent, LeaseAttemptIdentity, LeaseId, ProviderCapabilityProfile, ProviderCleanupRequest,
    ProviderCleanupResponse, ProviderDispatchPayload, ProviderLease, SandboxId, TenantId,
};
use trogon_sandbox_protocol::{AttemptLedger, AttemptLedgerError, VerbScope, subjects};

use crate::constants::{LEDGER_FILE, PROVIDER};
use crate::host::HostProcess;
use crate::lease::Lease;
use crate::lease_dirs::LeaseDirs;
use crate::provider_error::ProviderError;
use crate::spec_admission::admit;
use crate::{WasmkernelConfig, capability_profile};

/// The leases of one worker.
///
/// The ledger decides what the worker holds. An attempt counts against its capacity from before its host starts until
/// the host is reaped and its folder is gone, also across a restart.
pub(crate) struct Provider {
    config: WasmkernelConfig,
    ledger: Arc<AttemptLedger>,
    dirs: LeaseDirs,
    leases: Mutex<HashMap<LeaseId, Arc<Lease>>>,
    /// Parent of every lease's token.
    closing: CancellationToken,
}

impl Provider {
    pub(crate) fn open(config: WasmkernelConfig) -> Result<Self, ProviderError> {
        // The ledger's lock keeps a second worker out of the state folder, so it is taken first. No host outlives the
        // worker that started it, so nothing is adopted and every open attempt is queued for cleanup.
        let ledger = AttemptLedger::open(config.state_dir.join(LEDGER_FILE), PROVIDER, config.worker_id.clone())?;
        Ok(Self {
            dirs: LeaseDirs::open(&config.state_dir)?,
            ledger: Arc::new(ledger),
            config,
            leases: Mutex::default(),
            closing: CancellationToken::new(),
        })
    }

    pub(crate) fn ledger(&self) -> &Arc<AttemptLedger> {
        &self.ledger
    }

    pub(crate) fn profile(&self) -> ProviderCapabilityProfile {
        let host = &self.config.host;
        capability_profile(
            &self.config.template,
            host.cpus,
            host.memory_mib,
            self.config.max_leases,
        )
    }

    pub(crate) fn max_leases(&self) -> u32 {
        self.config.max_leases.get()
    }

    /// The leases that hold a host, a folder or both.
    pub(crate) async fn held(&self) -> Result<u32, AttemptLedgerError> {
        let states = self.ledger.try_states().await?;
        let held = states
            .iter()
            .filter(|state| state.allocation_started && !state.backend_cleaned);
        Ok(u32::try_from(held.count()).unwrap_or(u32::MAX))
    }

    /// The open lease a signed request names, if this worker holds it.
    pub(crate) fn lease(&self, scope: &VerbScope) -> Option<Arc<Lease>> {
        self.leases()
            .get(&scope.lease_id)
            .filter(|lease| lease.is_open() && lease.is_named_by(scope))
            .cloned()
    }

    pub(crate) async fn dispatch(
        self: &Arc<Self>,
        dispatch: ProviderDispatchPayload,
    ) -> Result<ProviderLease, ProviderError> {
        let spec = admit(&dispatch, &self.profile())?;
        let target = dispatch
            .target
            .filter(|target| target.epoch.is_some())
            .ok_or(ProviderError::Untargeted)?;
        let tenant = dispatch.request.tenant;
        let identity = LeaseAttemptIdentity {
            lease_id: dispatch.lease_id,
            provider: PROVIDER,
            target,
        };
        let lease = Arc::new(Lease::new(
            identity.clone(),
            tenant.clone(),
            spec,
            self.closing.child_token(),
            self.config.host.max_running_per_sandbox,
        ));
        let mut started = false;
        let granted = self
            .ledger
            .dispatch(&identity, &tenant, || {
                started = true;
                self.start(lease)
            })
            .await;
        if started && granted.is_err() {
            // Nothing of a start that failed is left to the broker, which may never have learned of it.
            self.clean_up_failed_start(identity, &tenant).await;
        }
        granted
    }

    async fn start(self: &Arc<Self>, lease: Arc<Lease>) -> Result<ProviderLease, ProviderError> {
        if self.closing.is_cancelled() {
            return Err(ProviderError::ShuttingDown);
        }
        // This attempt is in the ledger already.
        if self.held().await? > self.max_leases() {
            return Err(ProviderError::Full);
        }
        let identity = &lease.identity;
        match self.leases().entry(identity.lease_id.clone()) {
            Entry::Occupied(_) => return Err(ProviderError::LeaseTaken),
            Entry::Vacant(place) => place.insert(lease.clone()),
        };
        let state_dir = self.dirs.create(&identity.target.attempt_id)?;
        let host = HostProcess::start(&self.config.host, &state_dir, &lease.closing)
            .await
            .map_err(ProviderError::HostStart)?;
        let ended = host.ended();
        lease.serve(host);
        let (provider, watched) = (self.clone(), lease.clone());
        tokio::spawn(async move {
            ended.await;
            provider.host_ended(&watched).await;
        });
        if !lease.make_working_dir().await? {
            return Err(ProviderError::WorkingDir);
        }
        Ok(ProviderLease {
            sandbox_id: SandboxId::new(identity.target.attempt_id.as_str())?,
            evidence_subject: subjects::evidence_subject(&identity.lease_id),
            worker_id: Some(identity.target.worker_id.clone()),
            attempt_id: Some(identity.target.attempt_id.clone()),
            epoch: identity.target.epoch,
        })
    }

    async fn clean_up_failed_start(&self, identity: LeaseAttemptIdentity, tenant: &TenantId) {
        let request = ProviderCleanupRequest {
            identity,
            intent: CancelIntent::Release,
        };
        if let ProviderCleanupResponse::Failed { message, .. } = self.cleanup(&request, Some(tenant)).await {
            tracing::warn!(lease_id = %request.identity.lease_id, %message, "a failed start is not cleaned up yet");
        }
    }

    /// A host that ended although its lease goes on took the sandbox with it. The attempt is cleaned up here and
    /// reported lost, so the broker ends the lease.
    async fn host_ended(&self, lease: &Lease) {
        if lease.closing.is_cancelled() {
            return;
        }
        tracing::warn!(lease_id = %lease.identity.lease_id, "a wasmkernel host ended before its lease");
        lease.closing.cancel();
        self.lose(&lease.identity).await;
    }

    /// Ends the lease `request` names. `tenant` is the one the request was signed for, or `None` for a cleanup the
    /// worker starts itself.
    pub(crate) async fn cleanup(
        &self,
        request: &ProviderCleanupRequest,
        tenant: Option<&TenantId>,
    ) -> ProviderCleanupResponse {
        // The ledger waits for a start in progress, so that start is given up first.
        let held = self.leases().get(&request.identity.lease_id).cloned();
        if let Some(lease) = held
            && lease.identity == request.identity
            && tenant.is_none_or(|tenant| lease.tenant == *tenant)
        {
            lease.closing.cancel();
        }
        self.ledger
            .cleanup(
                request,
                tenant,
                |state| async move { self.tear_down(&state.identity).await },
            )
            .await
    }

    /// Cleans up the attempts nobody serves any more: after a restart all that were open, later those whose cleanup
    /// failed. The authority guard reports them to the broker.
    pub(crate) async fn clean_up_lost(&self) -> Result<(), ProviderError> {
        for state in self.ledger.lost_leases().await? {
            if !state.backend_cleaned {
                self.lose(&state.identity).await;
            }
        }
        Ok(())
    }

    /// Removes the folders of leases whose ledger is gone.
    pub(crate) async fn remove_unknown_folders(&self) -> Result<(), ProviderError> {
        let known: Vec<_> = self
            .ledger
            .try_states()
            .await?
            .into_iter()
            .map(|state| state.identity.target.attempt_id)
            .collect();
        Ok(self.dirs.remove_others(&known).await?)
    }

    /// Ends every lease. The ones the broker still counts are reported lost by the next worker on this state folder.
    pub(crate) async fn shut_down(&self) -> Result<(), ProviderError> {
        self.closing.cancel();
        for state in self.ledger.try_states().await? {
            if state.allocation_started && !state.backend_cleaned {
                self.lose(&state.identity).await;
            }
        }
        Ok(())
    }

    async fn lose(&self, identity: &LeaseAttemptIdentity) {
        let lost = self
            .ledger
            .teardown_lost_attempt(identity, |state| async move { self.tear_down(&state.identity).await })
            .await;
        if let Err(error) = lost {
            tracing::warn!(lease_id = %identity.lease_id, %error, "a lost lease is not cleaned up yet");
        }
    }

    /// Returns once the host is gone and so is all it left. The ledger frees the lease's place after this alone.
    async fn tear_down(&self, identity: &LeaseAttemptIdentity) -> Result<(), ProviderError> {
        let held = self.leases().get(&identity.lease_id).cloned();
        let held = held.filter(|lease| lease.identity == *identity);
        if let Some(lease) = &held {
            lease.close().await?;
        }
        self.dirs.remove(&identity.target.attempt_id).await?;
        if held.is_some() {
            self.leases().remove(&identity.lease_id);
        }
        Ok(())
    }

    fn leases(&self) -> MutexGuard<'_, HashMap<LeaseId, Arc<Lease>>> {
        self.leases.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
