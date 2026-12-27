use std::sync::Arc;

use async_trait::async_trait;
use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseId, LeaseRequest,
    ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind, ProviderLease, TenantId,
};
use trogon_sandbox_protocol::{
    AttemptLedger, LifecycleEmitter, NativeOptionsError, Provider, ProviderError, lifecycle_subject,
    reject_unsupported_privileged, reject_unsupported_resources,
};
use uuid::Uuid;

use crate::provider_state::{EmitterFactory, ProviderState};
use crate::{
    NatsLifecycleEmitter, PROFILE, ReconcileError, ReconcileReport, WasmcloudConfig, WasmcloudDispatchError,
    WasmcloudPorts,
};

/// Runs a lease's guest, an unmodified WASI p3 command, on a wasmCloud host to completion.
///
/// Each lease is one attempt in a durable ledger. The workload is created for the attempt, invoked
/// once, and deleted before the lease settles, so nothing outlives it.
pub struct WasmcloudProvider {
    pub(crate) state: Arc<ProviderState>,
}

impl WasmcloudProvider {
    fn build(
        ports: WasmcloudPorts,
        config: WasmcloudConfig,
        ledger: Arc<AttemptLedger>,
        emitters: EmitterFactory,
    ) -> Self {
        Self {
            state: Arc::new(ProviderState::new(ports, config, ledger, emitters)),
        }
    }

    /// A provider that publishes each lease's lifecycle events to its JetStream subject.
    pub fn new(
        ports: WasmcloudPorts,
        config: WasmcloudConfig,
        ledger: Arc<AttemptLedger>,
        js: async_nats::jetstream::Context,
    ) -> Self {
        Self::build(
            ports,
            config,
            ledger,
            Box::new(move |lease| Arc::new(NatsLifecycleEmitter::new(js.clone(), lifecycle_subject(lease)))),
        )
    }

    /// A provider that hands every lease's lifecycle events to `emitter`.
    pub fn with_emitter(
        ports: WasmcloudPorts,
        config: WasmcloudConfig,
        ledger: Arc<AttemptLedger>,
        emitter: Arc<dyn LifecycleEmitter>,
    ) -> Self {
        Self::build(ports, config, ledger, Box::new(move |_| Arc::clone(&emitter)))
    }

    /// The ledger every dispatch of this provider is kept in.
    pub fn dispatch_ledger(&self) -> &Arc<AttemptLedger> {
        &self.state.ledger
    }

    /// How many leases count against the worker's capacity right now.
    pub async fn occupied(&self) -> usize {
        self.state.occupied().await
    }

    /// Whether this worker holds, or still holds a record of, `lease`.
    pub async fn knows_lease(&self, lease: &LeaseId) -> bool {
        self.state
            .admission
            .lock()
            .await
            .active
            .keys()
            .any(|id| &id.lease_id == lease)
            || self.state.ledger.has_lease(lease).await.unwrap_or(false)
    }

    /// Deletes the workloads of the namespace that no attempt claims. Run before serving.
    pub async fn reconcile(&self) -> Result<ReconcileReport, ReconcileError> {
        self.state.reconcile().await
    }

    /// Retries the delete of every workload whose delete was not confirmed.
    pub async fn retry_stuck(&self) {
        self.state.retry_stuck().await;
    }

    /// Stops every run still going and waits for each to delete its workload.
    pub async fn shutdown(&self) {
        self.shutdown_by(tokio::time::Instant::now() + std::time::Duration::from_secs(30))
            .await;
    }

    pub(crate) async fn shutdown_by(&self, deadline: tokio::time::Instant) {
        self.state.shutdown(deadline).await;
    }

    /// Runs the attempt a targeted dispatch names, once. A repeat gets the first receipt and an
    /// attempt that was cleaned up is refused.
    pub async fn lease_dispatch(
        &self,
        dispatch: &ProviderDispatchPayload,
    ) -> Result<ProviderLease, WasmcloudDispatchError> {
        let target = dispatch.target.clone().ok_or(WasmcloudDispatchError::Untargeted)?;
        if &target.worker_id != self.state.ledger.worker_id() {
            return Err(WasmcloudDispatchError::TargetMismatch);
        }
        reject_unsupported_privileged(&dispatch.request.spec, &PROFILE)?;
        trogon_sandbox_protocol::reject_unsupported_vault_binding(&dispatch.request.spec, &PROFILE)?;
        reject_unsupported_resources(&dispatch.request.spec, &PROFILE)?;
        let identity = LeaseAttemptIdentity {
            lease_id: dispatch.lease_id.clone(),
            provider: ProviderKind::Wasmcloud,
            target,
        };
        self.dispatch_identity(&dispatch.request, &identity).await
    }

    async fn dispatch_identity(
        &self,
        request: &LeaseRequest,
        identity: &LeaseAttemptIdentity,
    ) -> Result<ProviderLease, WasmcloudDispatchError> {
        if request.native.is_some() {
            return Err(NativeOptionsError::new("wasmCloud does not support native options").into());
        }
        self.state
            .ledger
            .dispatch(identity, &request.tenant, || async {
                self.state
                    .allocate(request, identity)
                    .await
                    .map_err(WasmcloudDispatchError::from)
            })
            .await
    }

    /// Cleans up the attempt a targeted cleanup names, signed for `tenant`.
    pub async fn cleanup_dispatch(
        &self,
        request: &ProviderCleanupRequest,
        tenant: &TenantId,
    ) -> ProviderCleanupResponse {
        if request.identity.provider != ProviderKind::Wasmcloud
            || &request.identity.target.worker_id != self.state.ledger.worker_id()
        {
            return ProviderCleanupResponse::Failed {
                identity: request.identity.clone(),
                message: WasmcloudDispatchError::TargetMismatch.to_string(),
            };
        }
        self.state.cleanup(request, Some(tenant)).await
    }
}

#[async_trait]
impl Provider for WasmcloudProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Wasmcloud
    }

    async fn lease(&self, req: &LeaseRequest, lease_id: &LeaseId) -> Result<ProviderLease, ProviderError> {
        reject_unsupported_privileged(&req.spec, &PROFILE)?;
        trogon_sandbox_protocol::reject_unsupported_vault_binding(&req.spec, &PROFILE)?;
        reject_unsupported_resources(&req.spec, &PROFILE)?;
        if req.native.is_some() {
            return Err(NativeOptionsError::new("wasmCloud does not support native options").into());
        }
        let attempt = DispatchAttemptId::new(Uuid::new_v4().simple().to_string()).map_err(ProviderError::backend)?;
        let identity = LeaseAttemptIdentity {
            lease_id: lease_id.clone(),
            provider: ProviderKind::Wasmcloud,
            target: DispatchTarget {
                worker_id: self.state.ledger.worker_id().clone(),
                attempt_id: attempt,
                epoch: None,
            },
        };
        self.dispatch_identity(req, &identity)
            .await
            .map_err(ProviderError::backend)
    }

    async fn cancel(&self, lease_id: &LeaseId) -> Result<(), ProviderError> {
        let states = self.state.ledger.try_states().await?;
        for state in states.into_iter().filter(|state| &state.identity.lease_id == lease_id) {
            let request = ProviderCleanupRequest {
                identity: state.identity,
                intent: CancelIntent::Release,
            };
            if let ProviderCleanupResponse::Failed { message, .. } = self.state.cleanup(&request, None).await {
                return Err(ProviderError::backend(message));
            }
        }
        Ok(())
    }
}
