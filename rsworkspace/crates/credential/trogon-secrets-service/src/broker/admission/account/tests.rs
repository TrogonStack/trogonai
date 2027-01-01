use super::*;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionId, ProjectResourceParent, ProviderAccountFingerprint,
};
use trogonai_connections_proto::account_claims::v1alpha1::ProviderAccountClaimLifecycle;

fn query() -> AccountClaimQuery {
    AccountClaimQuery {
        tenant_id: trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId {
            value: "tenant".to_owned(),
        },
        connection_ref: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionRef {
            connection_id: buffa::MessageField::some(ConnectionId {
                value: "connection".to_owned(),
            }),
            resource_parent: buffa::MessageField::some(ProjectResourceParent {
                project_id: buffa::MessageField::some(
                    trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId {
                        value: "custody".to_owned(),
                    },
                ),
            }),
            ..Default::default()
        },
        claim_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProviderAccountClaimId {
            value: "g1_claim".to_owned(),
        },
        provider_account: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProviderAccount {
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
    other.claim_id = buffa::MessageField::some(
        trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProviderAccountClaimId {
            value: "g1_other".to_owned(),
        },
    );
    assert!(observe(&query(), Some(&other), 1).is_err());
}
