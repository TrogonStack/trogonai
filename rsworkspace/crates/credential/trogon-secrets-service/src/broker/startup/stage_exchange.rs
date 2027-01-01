use std::sync::Arc;

use trogon_connector_control::authorization_attempts::AuthorizationAttemptStore;
use trogon_std::ReadFile;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProjectResourceParent;

use crate::TenantAccount;
use crate::authorization_code_custody::{AuthorizationCodeStage, ConnectorAuthorizationAttemptSource};
use crate::broker::ports::TenantDirectory;
use crate::stage_custody::material_adapter::StageMetadata;
use crate::stage_custody::{
    AttemptStageCredentialContextSource, AuthorizationCodeStageDispatcher, HistoryStageWriteContextSource,
    StageCallerIdentity, StageCredentialContextSource, StageWriteContextSource, StagedStoreAssignmentSource,
};

use super::{BrokerStartupError, ConnectorAuthoritiesError, NativeConnectorStartup, NativeStageTokenSetMaterial};

struct StageWriteAuthorities<S> {
    tenant_id: NodeId,
    caller: StageCallerIdentity,
    assignment: S,
    attempts: ConnectorAuthorizationAttemptSource<AuthorizationAttemptStore>,
}

impl<S: StagedStoreAssignmentSource> StageWriteAuthorities<S> {
    fn into_context<C: StageCredentialContextSource>(
        self,
        credential_context: C,
    ) -> (StageCallerIdentity, impl StageWriteContextSource + use<C, S>) {
        (
            self.caller,
            HistoryStageWriteContextSource::new(self.tenant_id, self.attempts, self.assignment, credential_context),
        )
    }
}

impl NativeConnectorStartup {
    /// Opens the project-bound stage context with a caller-supplied credential authority.
    pub async fn open_stage_write_context<C>(
        &self,
        tenant: TenantAccount,
        parent: ProjectResourceParent,
        credential_context: C,
    ) -> Result<(StageCallerIdentity, impl StageWriteContextSource + use<C>), ConnectorAuthoritiesError>
    where
        C: StageCredentialContextSource,
    {
        Ok(self
            .open_stage_write_authorities(tenant, parent)
            .await?
            .into_context(credential_context))
    }

    /// Resolves stage fences and correlation from the same protected attempt that authorizes the stage.
    pub async fn open_attempt_bound_stage_write_context(
        &self,
        tenant: TenantAccount,
        parent: ProjectResourceParent,
    ) -> Result<(StageCallerIdentity, impl StageWriteContextSource + use<>), ConnectorAuthoritiesError> {
        let authorities = self
            .open_stage_write_authorities(tenant.clone(), parent.clone())
            .await?;
        let credential_context = AttemptStageCredentialContextSource::new(
            tenant,
            parent,
            authorities.caller.clone(),
            authorities.attempts.clone(),
        );
        Ok(authorities.into_context(credential_context))
    }

    /// Builds the authorization-code stage dispatcher on configured OpenBao and Key Custody authorities.
    pub async fn open_configured_stage_dispatcher<L>(
        &self,
        tenant: TenantAccount,
        parent: ProjectResourceParent,
        material: &NativeStageTokenSetMaterial,
        fs: Arc<dyn ReadFile + Send + Sync>,
        lifecycle: L,
    ) -> Result<impl AuthorizationCodeStage + use<L>, BrokerStartupError>
    where
        L: StageMetadata + 'static,
    {
        let (caller, contexts) = Box::pin(self.open_attempt_bound_stage_write_context(tenant, parent)).await?;
        let envelope = Box::pin(self.open_configured_token_set_envelope(fs)).await?;
        Ok(AuthorizationCodeStageDispatcher::new(
            contexts,
            caller,
            material.creator.clone(),
            material.material.clone(),
            envelope.clone(),
            envelope,
            lifecycle,
        ))
    }

    async fn open_stage_write_authorities(
        &self,
        tenant: TenantAccount,
        parent: ProjectResourceParent,
    ) -> Result<StageWriteAuthorities<impl StagedStoreAssignmentSource + use<>>, ConnectorAuthoritiesError> {
        let (caller, assignment) = self
            .config
            .staged_assignment(tenant.clone(), parent.clone(), &self.tenants)
            .await?;
        let tenant_id = self
            .tenants
            .tenant_node(&tenant)
            .await
            .map_err(|_| ConnectorAuthoritiesError::MissingStageStoreOwner)?;
        let attempts = self.config.open_authorization_attempts(&parent).await?;
        let attempts = ConnectorAuthorizationAttemptSource::new(tenant, parent, attempts);
        Ok(StageWriteAuthorities {
            tenant_id,
            caller,
            assignment,
            attempts,
        })
    }
}
