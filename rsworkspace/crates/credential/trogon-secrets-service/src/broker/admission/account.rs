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
mod tests {
    use super::*;
    use trogonai_proto::connections::account_claims::v1alpha1::ProviderAccountClaimLifecycle;
    use trogonai_proto::connections::types::v1alpha1::{
        ConnectionId, ProjectResourceParent, ProviderAccountFingerprint,
    };

    fn query() -> AccountClaimQuery {
        AccountClaimQuery {
            tenant_id: trogonai_proto::hierarchy::v1alpha1::NodeId {
                value: "tenant".to_owned(),
            },
            connection_ref: trogonai_proto::connections::types::v1alpha1::ConnectionRef {
                connection_id: buffa::MessageField::some(ConnectionId {
                    value: "connection".to_owned(),
                }),
                resource_parent: buffa::MessageField::some(ProjectResourceParent {
                    project_id: buffa::MessageField::some(trogonai_proto::projects::projects::v1alpha1::ProjectId {
                        value: "custody".to_owned(),
                    }),
                }),
                ..Default::default()
            },
            claim_id: trogonai_proto::connections::types::v1alpha1::ProviderAccountClaimId {
                value: "g1_claim".to_owned(),
            },
            provider_account: trogonai_proto::connections::types::v1alpha1::ProviderAccount {
                fingerprint: buffa::MessageField::some(ProviderAccountFingerprint {
                    value: vec![7; 32],
                    generation: 1,
                }),
                ..Default::default()
            },
        }
    }

    fn claim() -> ProviderAccountClaim {
        let query = query();
        ProviderAccountClaim {
            claim_id: buffa::MessageField::some(query.claim_id),
            fingerprint: buffa::MessageField::some(query.provider_account.fingerprint.as_option().cloned().unwrap()),
            lifecycle: ProviderAccountClaimLifecycle::Bound.into(),
            holder: buffa::MessageField::some(ConnectionId {
                value: "connection".to_owned(),
            }),
            resource_parent: query.connection_ref.resource_parent.clone(),
            ..Default::default()
        }
    }

    #[test]
    fn a_bound_claim_is_observed_exactly() {
        let query = query();
        let observed = observe(&query, Some(&claim()), 3).unwrap();
        assert_eq!(observed.claim_id, query.claim_id);
        assert_eq!(observed.stream_revision, 3);
    }

    #[test]
    fn a_missing_claim_is_withdrawn() {
        assert_eq!(
            observe(&query(), None, 0).err(),
            Some(AdmissionError::Denied("account claim"))
        );
    }

    #[test]
    fn a_claim_for_another_identity_is_refused() {
        let mut other = claim();
        other.claim_id =
            buffa::MessageField::some(trogonai_proto::connections::types::v1alpha1::ProviderAccountClaimId {
                value: "g1_other".to_owned(),
            });
        assert!(observe(&query(), Some(&other), 1).is_err());
    }
}
