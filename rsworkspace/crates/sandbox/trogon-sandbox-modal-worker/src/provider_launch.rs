use trogon_sandbox_contract::{
    LeaseId, LeaseRequest, LifecycleEvent, ProviderDispatchPayload, ProviderLease, SandboxId, SandboxPhase,
};
use trogon_sandbox_protocol::{
    LifecycleEmitter, PhaseTimer, ProviderError, reject_unsupported_guest, reject_unsupported_privileged,
};

use crate::{AttemptLabel, ModalProvider};

impl ModalProvider {
    /// Leases a sandbox for `request`, refusing privileged and sized requests Modal cannot honour first. `label` names a
    /// targeted attempt's sandbox.
    pub(crate) async fn lease_labeled(
        &self,
        request: &LeaseRequest,
        lease_id: &LeaseId,
        label: Option<&AttemptLabel>,
    ) -> Result<ProviderLease, ProviderError> {
        reject_unsupported_privileged(&request.spec, &self.profile)?;
        reject_unsupported_guest(&request.spec, self.profile.placement.guest)?;
        trogon_sandbox_protocol::reject_unsupported_vault_binding(&request.spec, &self.profile)?;
        trogon_sandbox_protocol::reject_unsupported_resources(&request.spec, &self.profile)?;
        self.lease_inner(request, lease_id, label)
            .await
            .map_err(ProviderError::backend)
    }

    /// Leases for `dispatch` and reports each step of the allocation as it happens.
    ///
    /// Events that name the lease before Modal has a sandbox for it use the lease id as the sandbox id, and are
    /// skipped when the lease id is not a usable sandbox id.
    pub(crate) async fn launch(
        &self,
        emitter: &dyn LifecycleEmitter,
        dispatch: &ProviderDispatchPayload,
        label: Option<&AttemptLabel>,
    ) -> Result<ProviderLease, ProviderError> {
        let placeholder = SandboxId::new(dispatch.lease_id.as_str()).ok();
        if let Some(sandbox_id) = &placeholder {
            emitter
                .emit(LifecycleEvent::Started {
                    sandbox_id: sandbox_id.clone(),
                })
                .await;
        }
        let allocate = PhaseTimer::start(SandboxPhase::Allocate);
        emitter.emit(allocate.phase_started()).await;
        let result = self.lease_labeled(&dispatch.request, &dispatch.lease_id, label).await;
        match &result {
            Ok(lease) => {
                emitter.emit(allocate.complete()).await;
                emitter
                    .emit(LifecycleEvent::Completed {
                        sandbox_id: lease.sandbox_id.clone(),
                    })
                    .await;
            }
            Err(error) => {
                emitter.emit(allocate.fail(error.to_string())).await;
                if let Some(sandbox_id) = placeholder {
                    emitter
                        .emit(LifecycleEvent::Failed {
                            sandbox_id,
                            error: error.to_string(),
                        })
                        .await;
                }
            }
        }
        result
    }
}
