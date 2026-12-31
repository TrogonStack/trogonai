//! Owner-only, endpoint-specific permission histories in the account's
//! protected JetStream domain. Service restart cannot install a permission.
use async_nats::jetstream;
use std::sync::Arc;
use trogon_connector_control::{
    admin::{AdminContext, AdminNamespace},
    connection_control::ConnectionAuthority,
    connection_permissions::ConnectionPermissionReader,
    connection_permissions_writer::{
        AuthorityDecision, ConnectionOwnerAdministration, ConnectionOwnerFacts, ConnectionOwnerReader,
        ConnectionPermissionAuthorities, ConnectionPermissionWriter, ConnectionScopeAdministration,
        OwnerAdministrationOperation, PolicySubjectBinding, PolicySubjectBindingAuthority,
    },
    runtime::ConnectorRuntime,
};
use trogon_decider_nats::ensure_bucket;
use trogon_decider_runtime::CommandId;
use trogon_identity_types::SubjectPrincipal;
use trogon_secrets_client::TenantAccount;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::grants::v1alpha1::ConnectionGrantTerms;
use trogonai_identity_proto::trogonai::{
    platform::workload_identity::v1alpha1::WorkloadRole,
    policy::subjects::v1alpha1::{PolicySubject, policy_subject},
    projects::projects::v1alpha1::ProjectId,
};
use trogonai_policy_proto::connection_permissions::v1alpha1 as policy;
use uuid::Uuid;

use super::{GatewayIdentity, enrollment::Route};

fn subject() -> PolicySubject {
    PolicySubject {
        subject: Some(policy_subject::Subject::Workload(WorkloadRole::LlmGateway.into())),
    }
}

#[derive(Clone)]
struct Owner {
    context: AdminContext,
    identity: Arc<dyn GatewayIdentity>,
    person: SubjectPrincipal,
    runtime: Arc<ConnectorRuntime>,
    project: types::ProjectResourceParent,
}

impl Owner {
    async fn admits(&self, actor: &AdminContext) -> bool {
        actor == &self.context && self.identity.verify(&self.person).await.is_ok()
    }
}

#[async_trait::async_trait]
impl PolicySubjectBindingAuthority for Owner {
    type Error = std::io::Error;

    async fn authorize_bind(
        &self,
        actor: &AdminContext,
        target: &PolicySubject,
    ) -> Result<PolicySubjectBinding, Self::Error> {
        Ok(PolicySubjectBinding {
            subject: target.clone(),
            decision: if *target == subject() && self.admits(actor).await {
                AuthorityDecision::Authorized
            } else {
                AuthorityDecision::Denied
            },
        })
    }
}

#[async_trait::async_trait]
impl ConnectionOwnerReader for Owner {
    type Error = std::io::Error;

    async fn load_owner(&self, id: &types::ConnectionId) -> Result<Option<ConnectionOwnerFacts>, Self::Error> {
        let (state, _) = self
            .runtime
            .load_connection(&self.project, &id.value)
            .await
            .map_err(|_| std::io::Error::other("connection history unavailable"))?;
        let Some(connection) = state.present() else {
            return Ok(None);
        };
        if connection.resource_parent.as_option() != Some(&self.project) || connection.id.as_option() != Some(id) {
            return Ok(None);
        }
        let Some(owner) = connection.owner.as_option() else {
            return Ok(None);
        };
        Ok(Some(ConnectionOwnerFacts {
            connection_id: id.clone(),
            authority: ConnectionAuthority {
                resource_parent: self.project.clone(),
                owner: owner.clone(),
            },
        }))
    }
}

#[async_trait::async_trait]
impl ConnectionOwnerAdministration for Owner {
    type Error = std::io::Error;

    async fn authorize_owner(
        &self,
        actor: &AdminContext,
        authority: &ConnectionAuthority,
        _: OwnerAdministrationOperation,
    ) -> Result<AuthorityDecision, Self::Error> {
        let owned = matches!(&authority.owner.owner, Some(types::connection_owner::Owner::Person(owner))
            if owner.principal_id.value == self.person.principal_id().as_str());
        Ok(
            if owned && authority.resource_parent == self.project && self.admits(actor).await {
                AuthorityDecision::Authorized
            } else {
                AuthorityDecision::Denied
            },
        )
    }
}

struct DenyProject;

#[async_trait::async_trait]
impl ConnectionScopeAdministration for DenyProject {
    type Error = std::io::Error;

    async fn authorize_scope(
        &self,
        _: &AdminContext,
        _: &ProjectId,
        _: OwnerAdministrationOperation,
    ) -> Result<AuthorityDecision, Self::Error> {
        Ok(AuthorityDecision::Denied)
    }
}

fn exact_policy(terms: &ConnectionGrantTerms) -> Result<policy::ConnectionPermissionPolicy, ()> {
    let connection = &terms.connection_ref;
    Ok(policy::ConnectionPermissionPolicy {
        permitted: vec![policy::ConnectionPermit {
            target: policy::ConnectionTarget {
                target: Some(policy::connection_target::Target::ConnectionId(Box::new(
                    connection.connection_id.as_option().cloned().ok_or(())?,
                ))),
            }
            .into(),
            modes: vec![types::ConnectionUseMode::HttpProxy.into()],
            workload_purposes: vec![policy::WorkloadPurpose::ModelInference.into()],
            ceiling: policy::ConnectionCeiling {
                connector_id: connection.connector_release_ref.resource_parent.connector_id.clone(),
                http_requests: terms.authority_ceiling.http_requests.clone(),
                scopes: terms.authority_ceiling.scopes.clone(),
                ..Default::default()
            }
            .into(),
        }],
    })
}

pub(super) async fn open(
    js: &jetstream::Context,
    tenant: &TenantAccount,
    route: &Route<'_>,
    runtime: Arc<ConnectorRuntime>,
    terms: &ConnectionGrantTerms,
    create: bool,
) -> Result<ConnectionPermissionReader, ()> {
    let stream = js.get_stream("MODEL_PERMISSIONS").await.map_err(|_| ())?;
    let endpoint = route.endpoint.route().0;
    let prefix = format!("modelpermissions.{endpoint}");
    let bucket = ensure_bucket(
        js,
        jetstream::kv::Config {
            bucket: format!("MODEL_PERMISSIONS_{}", endpoint.to_ascii_uppercase()),
            history: 1,
            ..Default::default()
        },
    )
    .await
    .map_err(|_| ())?;
    let reader =
        ConnectionPermissionReader::new(js.clone(), stream.clone(), bucket.clone(), &prefix).map_err(|_| ())?;
    if !create {
        return Ok(reader);
    }
    let context = AdminContext {
        namespace: AdminNamespace::Tenant(tenant.to_string()),
        principal: route.person.id().as_str().into(),
    };
    let owner = Owner {
        context: context.clone(),
        identity: route.identity.clone(),
        person: route.person.clone(),
        runtime,
        project: terms.resource_parent.as_option().cloned().ok_or(())?,
    };
    let authorities = ConnectionPermissionAuthorities::new(owner.clone(), owner.clone(), owner, DenyProject);
    let writer = ConnectionPermissionWriter::new(js.clone(), stream, bucket, prefix, authorities).map_err(|_| ())?;
    let subject = subject();
    let prior = reader.load(&subject).await.map_err(|_| ())?;
    let parent = policy::ConnectionPermissionParent {
        subject: subject.clone().into(),
    };
    let policy = exact_policy(terms)?;
    let command = CommandId::new(Uuid::new_v4());
    if prior.initialized().is_none() {
        Box::pin(writer.initialize(
            &context,
            command,
            policy::InitializeConnectionPermission {
                subject: subject.clone().into(),
                policy: policy.clone().into(),
                resource_parent: parent.into(),
                provisioning_id: None,
            },
        ))
        .await
        .map_err(|_| ())?;
    } else {
        Box::pin(writer.set(
            &context,
            command,
            prior.stream_revision,
            policy::SetConnectionPermission {
                subject: subject.clone().into(),
                policy: policy.clone().into(),
                resource_parent: parent.into(),
            },
        ))
        .await
        .map_err(|_| ())?;
    }
    let verified = reader.load(&subject).await.map_err(|_| ())?;
    (verified.policy() == Some(&policy)).then_some(reader).ok_or(())
}

#[cfg(test)]
mod tests;
