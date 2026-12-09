//! Connector control ProviderAccountClaim adapter.
//!
//! Enabled by `connector-authority`. It reuses the connections service's
//! protected claim history and never writes. The claim is authoritative for
//! account binding only; project activity and owner access still come from
//! their own authorities.

use trogon_connector_control::provider_account_claims::ProviderAccountClaimStore;
use trogonai_proto::connections::account_claims::state::v1alpha1::ProviderAccountClaim;

use super::facts::{AccountClaimObservation, AccountClaimQuery, AdmissionError};
use super::ports::AccountClaimSource;

/// Reads ProviderAccountClaim state through the Connector control store.
#[derive(Clone)]
pub struct ProviderAccountClaimHistory {
    store: ProviderAccountClaimStore,
}

impl ProviderAccountClaimHistory {
    pub fn new(store: ProviderAccountClaimStore) -> Self {
        Self { store }
    }
}

impl AccountClaimSource for ProviderAccountClaimHistory {
    async fn claim(&self, query: AccountClaimQuery) -> Result<AccountClaimObservation, AdmissionError> {
        let (state, revision) = self
            .store
            .load(query.claim_id.value.as_str())
            .await
            .map_err(|_| AdmissionError::Unavailable)?;
        observe(&query, state.present(), revision.unwrap_or(0))
    }
}

fn observe(
    query: &AccountClaimQuery,
    claim: Option<&ProviderAccountClaim>,
    stream_revision: u64,
) -> Result<AccountClaimObservation, AdmissionError> {
    let claim = claim.ok_or(AdmissionError::Denied("account claim"))?;
    if claim.claim_id.as_option() != Some(&query.claim_id) {
        return Err(AdmissionError::Denied("account claim"));
    }
    let fingerprint = claim
        .fingerprint
        .as_option()
        .cloned()
        .ok_or(AdmissionError::Denied("account claim"))?;
    let lifecycle = claim
        .lifecycle
        .as_known()
        .ok_or(AdmissionError::Denied("account claim"))?;
    let resource_parent = claim
        .resource_parent
        .as_option()
        .cloned()
        .ok_or(AdmissionError::Denied("account claim"))?;
    Ok(AccountClaimObservation {
        claim_id: query.claim_id.clone(),
        fingerprint,
        lifecycle,
        holder: claim.holder.as_option().cloned(),
        resource_parent,
        stream_revision,
    })
}

#[cfg(test)]
mod tests;
