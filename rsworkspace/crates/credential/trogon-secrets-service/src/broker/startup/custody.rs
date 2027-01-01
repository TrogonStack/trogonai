use async_nats::jetstream;
use trogon_std::{ReadFile, SystemClock};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    CredentialResourceParent, ProjectResourceParent, credential_resource_parent,
};

use crate::TenantAccount;
use crate::account_identity::{
    AccountIdentityAuthority, AccountIdentityKeys, AccountIdentityProbeSealer, RegistryScope,
};
use crate::broker_material::KvLiveTokenSetOwnerStore;
use crate::capsule::StaticCapsuleRegistry;
use crate::custody_startup::{NativeCustody, NativeCustodyPorts};
use crate::stage_custody::material_adapter::StagePromotionAuthority;
use crate::stage_custody::{StageAuthority, StageMaterial};

use super::{ConnectorAuthoritiesError, NativeConnectorStartup};

impl NativeConnectorStartup {
    pub(crate) async fn open_promotion_authority<P>(
        &self,
        js: &jetstream::Context,
        promotion: P,
    ) -> Result<StagePromotionAuthority<P, KvLiveTokenSetOwnerStore>, ConnectorAuthoritiesError> {
        let owners = self.config.open_promotion_owners(js).await?;
        Ok(StagePromotionAuthority::new(promotion, owners))
    }

    /// Assembles the stage and account-identity routes over the same protected project history.
    pub async fn open_native_custody<M, X>(
        &self,
        custody_js: &jetstream::Context,
        tenant: TenantAccount,
        parent: ProjectResourceParent,
        stage_material: M,
        probe_sealer: X,
        fs: &(dyn ReadFile + Sync),
    ) -> Result<
        NativeCustody<
            impl StageAuthority + Clone + use<M, X>,
            M,
            impl AccountIdentityAuthority + use<M, X>,
            impl AccountIdentityKeys + use<M, X>,
            X,
            SystemClock,
            StaticCapsuleRegistry,
        >,
        ConnectorAuthoritiesError,
    >
    where
        M: StageMaterial + 'static,
        X: AccountIdentityProbeSealer,
    {
        let invalid_scope = ConnectorAuthoritiesError::MissingStageAuthorities;
        let project = parent.project_id.as_option().ok_or(invalid_scope)?;
        let scope = RegistryScope::new(tenant.clone(), project.value.clone())
            .map_err(|_| ConnectorAuthoritiesError::MissingStageAuthorities)?;
        let caller_policy = self
            .oauth_callbacks()?
            .services
            .for_tenant(&tenant)
            .map_err(|_| ConnectorAuthoritiesError::MissingStageAuthorities)?;
        let credential_parent = CredentialResourceParent {
            scope: Some(credential_resource_parent::Scope::Project(Box::new(parent.clone()))),
        };
        let stage = Box::pin(self.config.open_custody_stage_store(custody_js, credential_parent)).await?;
        let stage_authority = Box::pin(self.open_stage_authority(tenant.clone(), parent.clone())).await?;
        let account_identity_authority =
            Box::pin(self.open_account_identity_authority(tenant, parent, stage.clone())).await?;
        let account_identity_keys = self.open_account_identity_keys(scope, fs).await?;
        let ports = NativeCustodyPorts {
            stage_authority,
            stage_material,
            account_identity_authority,
            account_identity_keys,
            account_identity_probe_sealer: probe_sealer,
            account_identity_clock: SystemClock,
            caller_policy,
        };
        Ok(NativeCustody::from_stage_store(stage, ports))
    }
}
