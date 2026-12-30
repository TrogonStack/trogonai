//! Production Session generation custody for the Session lease issuer.
//!
//! An enabled Session lease policy binds one tenant's trusted
//! `SESSION_EVENTS` series to live Key Custody admission and the configured
//! OpenBao data-plane Wrap/Unwrap ports. The generation registry must already
//! be provisioned: this factory never initializes it. Backend reconciliation,
//! invalidation watches, TLS identities, and binary composition stay with the
//! Session lease owner.

use std::sync::Arc;

use trogon_credential_domain::CredentialOwnerId;
use trogon_key_custody::{
    CustodyKeyManagement, DefaultKeyStore, KvProjection, OpenBaoTokenScope, OpenBaoTokenSource, RegistrationStore,
    RepositoryRegistrationReader,
};
use trogon_key_management::TenantId;
use trogon_sealing::SeriesId;
use trogon_std::ReadFile;

use crate::broker_token_envelope::CustodyTokenSetKeySeries;
use crate::session_generation_custody::{SessionGenerationCustody, SessionGenerationCustodyError};
use crate::session_lease_access::SESSION_EVENTS_STORE;
use crate::session_lease_startup::SessionLeaseStartupPolicy;
use crate::{OwnerHolding, SessionInvalidationPublisher, StaticTenantOwners, TenantAccount, TenantOwners};

use super::{
    BrokerStartupError, ConfiguredKeyDataPlaneTokens, ConfiguredKeyDataPlaneTransport, NativeConnectorStartup,
};

/// Session generation custody wired from configured Key Custody and OpenBao.
pub type ConfiguredSessionGenerationCustody = SessionGenerationCustody<
    CustodyTokenSetKeySeries<DefaultKeyStore, KvProjection, RepositoryRegistrationReader<RegistrationStore>>,
    CustodyKeyManagement<ConfiguredKeyDataPlaneTransport, ConfiguredKeyDataPlaneTokens>,
>;

impl NativeConnectorStartup {
    /// Read history under the configured Session principal, keeping the issuer
    /// and invalidation monitor independent of Session stream permissions.
    pub(crate) async fn retained_session_generations(
        &self,
        custody: &ConfiguredSessionGenerationCustody,
    ) -> Result<trogon_session_store::OldestRetainedSessionGenerationReader, BrokerStartupError> {
        Ok(self
            .config
            .ready_session_history()?
            .retained_generations(custody.series())
            .await?)
    }

    /// Opens Session generation custody for an enabled Session lease policy.
    ///
    /// The policy tenant must already be present in this startup's authorized
    /// [`StaticTenantOwners`](crate::StaticTenantOwners). Keys and KMS come from
    /// the configured Key Custody data-plane identity. The series is always
    /// `{policy.tenant}.SESSION_EVENTS`. Construction fails closed on an
    /// unauthorized tenant, a non-data-plane token scope, missing data-plane
    /// settings, Key Custody attach failure, or a tenant/series mismatch.
    /// The protected generation registry is never created or initialized here.
    ///
    /// `publisher` is the mandatory production Session invalidation publisher
    /// passed through to [`SessionGenerationCustody::new`].
    pub async fn open_configured_session_generation_custody(
        &self,
        policy: &SessionLeaseStartupPolicy,
        fs: Arc<dyn ReadFile + Send + Sync>,
        publisher: SessionInvalidationPublisher,
    ) -> Result<ConfiguredSessionGenerationCustody, BrokerStartupError> {
        self.open_generation_custody_for_tenant(policy.tenant(), fs, publisher)
            .await
    }

    pub(super) async fn open_generation_custody_for_tenant(
        &self,
        account: &TenantAccount,
        fs: Arc<dyn ReadFile + Send + Sync>,
        publisher: SessionInvalidationPublisher,
    ) -> Result<ConfiguredSessionGenerationCustody, BrokerStartupError> {
        require_authorized_policy_tenant(&self.tenants, account)?;
        let (transport, tokens, timeout) = self.configured_data_plane(fs)?;
        if tokens.scope() != OpenBaoTokenScope::DataPlane {
            return Err(BrokerStartupError::KeyCustodyTokenScope);
        }
        let custody = self.open_key_custody().await?;
        let keys = CustodyTokenSetKeySeries::from_custody(custody.default_keys(), custody.admission());
        let kms = custody.key_management(transport, tokens, timeout);
        let (tenant, series) = trusted_session_series(account)?;
        SessionGenerationCustody::new(keys, kms, tenant, series, publisher)
            .map_err(BrokerStartupError::SessionGenerationCustody)
    }
}

/// Whether the exact policy tenant is present in the authorized StaticTenantOwners map.
///
/// [`TenantOwners::holding`] is the tenant-mapping API: [`OwnerHolding::UnknownTenant`]
/// means the account is absent. [`OwnerHolding::NotHeld`] still counts as present.
/// There is no permissive empty-map fallback.
pub(super) fn policy_tenant_present(owners: &StaticTenantOwners, tenant: &TenantAccount) -> bool {
    !matches!(
        owners.holding(tenant, &CredentialOwnerId::static_config()),
        OwnerHolding::UnknownTenant
    )
}

/// Requires the exact policy tenant in the authorized StaticTenantOwners map.
pub(super) fn require_authorized_policy_tenant(
    owners: &StaticTenantOwners,
    tenant: &TenantAccount,
) -> Result<(), BrokerStartupError> {
    if policy_tenant_present(owners, tenant) {
        Ok(())
    } else {
        Err(BrokerStartupError::UnauthorizedSessionLeaseTenant)
    }
}

pub(super) fn trusted_session_series(account: &TenantAccount) -> Result<(TenantId, SeriesId), BrokerStartupError> {
    let tenant = TenantId::new(account.as_str())
        .map_err(|_| BrokerStartupError::SessionGenerationCustody(SessionGenerationCustodyError::Series))?;
    let series = format!("{}.{}", account.as_str(), SESSION_EVENTS_STORE)
        .parse::<SeriesId>()
        .map_err(|_| BrokerStartupError::SessionGenerationCustody(SessionGenerationCustodyError::Series))?;
    Ok((tenant, series))
}

#[cfg(test)]
mod tests;
