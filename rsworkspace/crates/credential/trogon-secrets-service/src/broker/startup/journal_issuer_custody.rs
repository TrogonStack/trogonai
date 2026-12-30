//! Production Journal generation custody for the Journal lease issuer.
//!
//! An authorized tenant binds one trusted provider-journal series
//! (`PROVIDER_PRIMARY_COMPLETIONS` or `PROVIDER_SENDER_RECOVERIES`) to live
//! Key Custody admission and the configured OpenBao data-plane Wrap/Unwrap
//! ports. The generation registry must already be provisioned: this factory
//! never initializes it. Backend reconciliation, invalidation watches, TLS
//! identities, boot wiring, and binary composition stay with the Journal
//! lease owner.

use std::sync::Arc;

use trogon_key_custody::journal_generation::JournalStore;
use trogon_key_custody::{
    CustodyKeyManagement, DefaultKeyStore, KvProjection, OpenBaoTokenScope, OpenBaoTokenSource, RegistrationStore,
    RepositoryRegistrationReader,
};
use trogon_key_management::TenantId;
use trogon_sealing::SeriesId;
use trogon_std::ReadFile;

use crate::TenantAccount;
use crate::broker_token_envelope::CustodyTokenSetKeySeries;
use crate::journal_generation_custody::{JournalGenerationCustody, JournalGenerationCustodyError};
use crate::journal_invalidation_publisher::JournalInvalidationPublisher;

use super::session_issuer_custody::policy_tenant_present;
use super::{
    BrokerStartupError, ConfiguredKeyDataPlaneTokens, ConfiguredKeyDataPlaneTransport, NativeConnectorStartup,
};

/// Journal generation custody wired from configured Key Custody and OpenBao.
pub type ConfiguredJournalGenerationCustody = JournalGenerationCustody<
    CustodyTokenSetKeySeries<DefaultKeyStore, KvProjection, RepositoryRegistrationReader<RegistrationStore>>,
    CustodyKeyManagement<ConfiguredKeyDataPlaneTransport, ConfiguredKeyDataPlaneTokens>,
>;

impl NativeConnectorStartup {
    /// Opens Journal generation custody for one authorized tenant and journal store.
    ///
    /// The tenant must already be present in this startup's authorized
    /// [`StaticTenantOwners`](crate::StaticTenantOwners). Keys and KMS come from
    /// the configured Key Custody data-plane identity. The series is always
    /// `{account}.{journal.as_str()}`. Construction fails closed on an
    /// unauthorized tenant, a non-data-plane token scope, missing data-plane
    /// settings, Key Custody attach failure, a publisher/journal mismatch, or a
    /// tenant/series mismatch. The protected generation registry is never
    /// created or initialized here.
    ///
    /// `publisher` is the mandatory production Journal invalidation publisher
    /// passed through to [`JournalGenerationCustody::new`].
    pub async fn open_configured_journal_generation_custody(
        &self,
        account: &TenantAccount,
        journal: JournalStore,
        fs: Arc<dyn ReadFile + Send + Sync>,
        publisher: JournalInvalidationPublisher,
    ) -> Result<ConfiguredJournalGenerationCustody, BrokerStartupError> {
        require_authorized_journal_tenant(&self.tenants, account)?;
        let (transport, tokens, timeout) = self.configured_data_plane(fs)?;
        if tokens.scope() != OpenBaoTokenScope::DataPlane {
            return Err(BrokerStartupError::KeyCustodyTokenScope);
        }
        let custody = self.open_key_custody().await?;
        let keys = CustodyTokenSetKeySeries::from_custody(custody.default_keys(), custody.admission());
        let kms = custody.key_management(transport, tokens, timeout);
        let (tenant, series) = trusted_journal_series(account, journal)?;
        JournalGenerationCustody::new(keys, kms, tenant, series, journal, publisher)
            .map_err(BrokerStartupError::JournalGenerationCustody)
    }
}

pub(super) fn require_authorized_journal_tenant(
    owners: &crate::StaticTenantOwners,
    tenant: &TenantAccount,
) -> Result<(), BrokerStartupError> {
    if policy_tenant_present(owners, tenant) {
        Ok(())
    } else {
        Err(BrokerStartupError::UnauthorizedJournalLeaseTenant)
    }
}

pub(super) fn trusted_journal_series(
    account: &TenantAccount,
    journal: JournalStore,
) -> Result<(TenantId, SeriesId), BrokerStartupError> {
    let tenant = TenantId::new(account.as_str())
        .map_err(|_| BrokerStartupError::JournalGenerationCustody(JournalGenerationCustodyError::Series))?;
    let series = format!("{}.{}", account.as_str(), journal.as_str())
        .parse::<SeriesId>()
        .map_err(|_| BrokerStartupError::JournalGenerationCustody(JournalGenerationCustodyError::Series))?;
    Ok((tenant, series))
}

#[cfg(test)]
mod tests;
