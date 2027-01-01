//! Recheck protected authorization before dispatch, custody and release.
use super::super::managed_broker::LiveGrant;
use super::{egress, issuance::Issuance};
use async_nats::jetstream;
use std::sync::Arc;
use trogon_connector_control::connection_grants::ConnectionGrantReader;
use trogonai_connection_audit_proto::audit::v1alpha1::{DelegatedUse, ModelInferenceUse};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{PrincipalId, ProviderAppId};
use trogonai_connections_proto::grants::state::v1alpha1::ConnectionGrant;
use trogonai_credential_broker_proto::v1alpha1::{AcquisitionEvidence, acquisition_method::Method};
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;

pub(super) struct Release {
    pub js: jetstream::Context,
    pub reader: ConnectionGrantReader,
    pub issuance: Arc<Issuance>,
    pub grant: ConnectionGrant,
}

#[async_trait::async_trait]
impl LiveGrant for Release {
    async fn resolve(&self, evidence: &mut AcquisitionEvidence) -> Result<(), ()> {
        let grant_ref = if evidence.workload_use.is_set() {
            evidence.workload_use.grant_ref.clone()
        } else {
            evidence.granted_use.grant_ref.clone()
        };
        let current = self.reader.load_ref(&grant_ref).await.map_err(|_| ())?;
        if current.present() != Some(&self.grant) {
            return Err(());
        }
        self.issuance.validate(&self.grant).await?;
        let terms = &self.grant.terms;
        if terms.connection_ref.connection_id != evidence.connection_ref.connection_id
            || terms.connection_ref.resource_parent != evidence.connection_ref.resource_parent
            || terms.proxy_binding.credential_role != evidence.credential_role
            || terms.proxy_binding.upstream != evidence.destination
            || terms.authorization_generation != evidence.authorization_generation
        {
            return Err(());
        }
        let policy = egress::verify(&self.js, evidence.destination.as_option().ok_or(())?, false).await?;
        let Some(Method::StoredOauth(method)) = &mut evidence.method.get_or_insert_default().method else {
            return Err(());
        };
        method.provider_app_ref.get_or_insert_default().provider_app_id = ProviderAppId {
            value: self.issuance.app_id().to_owned(),
        }
        .into();
        evidence.granted_use = Default::default();
        evidence.workload_use = ModelInferenceUse {
            grant_ref,
            principal: self.issuance.caller.principal.clone().into(),
            purpose: WorkloadPurpose::ModelInference.into(),
        }
        .into();
        evidence.delegated_use = DelegatedUse {
            owner: PrincipalId {
                value: self.issuance.access.person.principal_id().as_str().into(),
            }
            .into(),
            delegating_permit_ref: terms.admitting_permit_ref.clone(),
        }
        .into();
        evidence.permit_ref = terms.admitting_permit_ref.clone();
        evidence.egress_policy_ref = policy.into();
        evidence.connection_ref = terms.connection_ref.clone();
        evidence.deadline = terms.expires_at.clone();
        Ok(())
    }
}
