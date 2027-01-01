//! Connector-side authority for one configured gateway binding. Only the
//! control service holds these readers and the grant writer.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::catalog::v1alpha1 as catalog;
use trogonai_connections_proto::connections::v1alpha1 as connections;
use trogonai_connections_proto::grants::state::v1alpha1 as state;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadRole;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{PolicySubject, policy_subject};
use trogonai_policy_proto::connection_permissions::v1alpha1::{WorkloadPurpose, connection_target};

use super::{
    ConnectionGrantAuthorityError as Error, ConnectionGrantAuthorityRequest, ConnectionGrantOperation,
    ConnectionGrantScope, ConnectionGrantTenantId, WorkloadConnectionGrantAuthority, validate_connection_ref,
};
use crate::connection_grants::workload::{
    WorkloadCaller, WorkloadConnectionFacts, WorkloadGrantFacts, WorkloadGrantRequest, WorkloadModelReleaseFacts,
    WorkloadPermitFacts, WorkloadReleaseFacts, require_same_caller, valid_model_grant_terms,
};
use crate::connection_permissions::{ConnectionPermissionRead, ConnectionPermissionReader};
use crate::runtime::ConnectorRuntime;

/// Trusted live checks outside the connector streams. Implementations verify
/// the attested registration including its key and expiry, and the owner's
/// current access to the custody project. Both checks run for every write.
#[async_trait]
pub trait ModelInferenceAccess: Send + Sync {
    async fn verify_registration(&self, scope: &ConnectionGrantScope, caller: &WorkloadCaller) -> Result<(), Error>;

    async fn verify_owner_access(&self, scope: &ConnectionGrantScope, owner: &types::PrincipalId) -> Result<(), Error>;
}

/// All fields come from the control service's tenant-specific composition.
/// The configured binding fixes the relay origin and API destination. The
/// request can name its ID but cannot replace its host, role or profile.
pub struct ModelInferenceGrantAuthority {
    pub tenant: ConnectionGrantTenantId,
    pub runtime: Arc<ConnectorRuntime>,
    pub permissions: ConnectionPermissionReader,
    pub access: Arc<dyn ModelInferenceAccess>,
    pub binding: types::ProxyBinding,
}

#[async_trait]
impl WorkloadConnectionGrantAuthority for ModelInferenceGrantAuthority {
    async fn authorize_workload_prepare(
        &self,
        scope: &ConnectionGrantScope,
        caller: &WorkloadCaller,
        request: &WorkloadGrantRequest,
    ) -> Result<WorkloadGrantFacts, Error> {
        if request.purpose != WorkloadPurpose::ModelInference
            || request.provider_account.is_some()
            || self.binding.binding_id.as_option() != Some(&request.proxy_binding_id)
        {
            return Err(Error::Denied);
        }
        self.load(scope, caller, &request.connection_ref).await
    }

    async fn authorize_workload_existing(
        &self,
        scope: &ConnectionGrantScope,
        caller: &WorkloadCaller,
        request: ConnectionGrantAuthorityRequest,
        grant: &state::ConnectionGrant,
    ) -> Result<WorkloadGrantFacts, Error> {
        let terms = grant.terms.as_option().ok_or(Error::Denied)?;
        if !matches!(
            request.operation(),
            ConnectionGrantOperation::Activate | ConnectionGrantOperation::Renew
        ) || !valid_model_grant_terms(terms)
            || terms.proxy_binding.as_option() != Some(&self.binding)
            || require_same_caller(terms, caller).is_err()
        {
            return Err(Error::Denied);
        }
        self.load(scope, caller, &terms.connection_ref).await
    }
}

impl ModelInferenceGrantAuthority {
    async fn load(
        &self,
        scope: &ConnectionGrantScope,
        caller: &WorkloadCaller,
        reference: &types::ConnectionRef,
    ) -> Result<WorkloadGrantFacts, Error> {
        let parent = scope.resource_parent();
        if scope.tenant_id() != &self.tenant
            || caller.principal.tenant != self.tenant.as_str()
            || caller.principal.role.as_known() != Some(WorkloadRole::LlmGateway)
            || caller.principal.project != parent.project_id.value
            || reference.resource_parent.as_option() != Some(parent)
            || validate_connection_ref(reference).is_err()
        {
            return Err(Error::Denied);
        }
        self.access.verify_registration(scope, caller).await?;
        let (state, _) = self
            .runtime
            .load_connection(parent, &reference.connection_id.value)
            .await
            .map_err(unavailable)?;
        let connection = state.present().ok_or(Error::Denied)?;
        let Some(types::connection_owner::Owner::Person(person)) = &connection.owner.owner else {
            return Err(Error::Denied);
        };
        let owner = person
            .principal_id
            .as_option()
            .filter(|id| !id.value.is_empty())
            .ok_or(Error::Denied)?;
        self.access.verify_owner_access(scope, owner).await?;
        let committed = connection.configuration.as_option().ok_or(Error::Denied)?;
        crate::connections::verify_configuration(committed).map_err(|_| Error::Denied)?;
        let config = &committed.configuration;
        let authorization = connection.authorization.as_option().ok_or(Error::Denied)?;
        let credential = self.binding.credential_role.as_option().ok_or(Error::Denied)?;
        if connection.lifecycle.as_known() != Some(connections::ConnectionLifecycle::Active)
            || !connection.suspension_reasons.is_empty()
            || connection.connector_release_ref != reference.connector_release_ref
            || committed.configuration_digest != reference.configuration_digest
            || config.connector_release_ref != reference.connector_release_ref
            || connection.provider_app_ref.is_unset()
            || config.provider_app_ref != connection.provider_app_ref
            || !matches!(
                &config.authentication.method,
                Some(connections::authentication::Method::OauthAuthorizationGrant(_))
            )
            || authorization.granted_authority.is_unset()
            || authorization.attempt_id.is_unset()
        {
            return Err(Error::Denied);
        }
        let selected = exactly_one(
            authorization
                .bindings
                .iter()
                .filter(|bound| bound.role.as_option() == Some(credential)),
        )?;
        if selected.binding_generation == 0 || selected.secret_ref.id.is_empty() {
            return Err(Error::Denied);
        }
        let release = self.release(&reference.connector_release_ref).await?;
        let subject = PolicySubject {
            subject: Some(policy_subject::Subject::Workload(WorkloadRole::LlmGateway.into())),
        };
        let read = self.permissions.load(&subject).await.map_err(unavailable)?;
        let permit = owner_permit(&read, &reference.connection_id, owner)?;
        Ok(WorkloadGrantFacts {
            tenant_id: self.tenant.as_str().to_owned(),
            resource_parent: parent.clone(),
            workload_project: parent.project_id.value.clone(),
            connection: WorkloadConnectionFacts {
                connection_ref: reference.clone(),
                authorization_generation: authorization.authorization_generation,
                active: true,
                anonymous: false,
                provider_account: None,
                granted_scopes: authorization.granted_authority.scopes.clone(),
            },
            owner: connection.owner.as_option().cloned().ok_or(Error::Denied)?,
            release,
            permit: Some(permit),
            proxy_binding: self.binding.clone(),
        })
    }

    async fn release(&self, reference: &types::ConnectorReleaseRef) -> Result<WorkloadReleaseFacts, Error> {
        let (state, _) = self
            .runtime
            .load_release(&reference.resource_parent, &reference.release_id.value)
            .await
            .map_err(unavailable)?;
        let release = state.present().ok_or(Error::Denied)?;
        if release.standing.as_known() != Some(catalog::ConnectorReleaseStanding::Published)
            || release.definition_digest != reference.definition_digest
        {
            return Err(Error::Denied);
        }
        crate::catalog::validate_publish(&catalog::PublishConnectorRelease {
            release_id: release.release_id.clone(),
            definition: release.definition.clone(),
            definition_bytes: release.definition_bytes.clone(),
            definition_digest: release.definition_digest.clone(),
            resource_parent: release.resource_parent.clone(),
        })
        .map_err(|_| Error::Denied)?;
        let definition = &release.definition;
        let profile = definition.proxy.as_option().ok_or(Error::Denied)?;
        let destination_id = self.binding.api_destination_id.as_option().ok_or(Error::Denied)?;
        let role = self.binding.credential_role.as_option().ok_or(Error::Denied)?;
        let upstream = self.binding.upstream.as_option().ok_or(Error::Denied)?;
        if !definition.egress_hosts.contains(upstream)
            || !definition
                .authentication_methods
                .iter()
                .any(|method| method.as_known() == Some(catalog::AuthenticationMethod::OauthAuthorizationCode))
        {
            return Err(Error::Denied);
        }
        Ok(WorkloadReleaseFacts {
            connector_release_ref: reference.clone(),
            connector_id: reference
                .resource_parent
                .connector_id
                .as_option()
                .cloned()
                .ok_or(Error::Denied)?,
            api_destination_id: destination_id.clone(),
            transport_profile: profile.transport_profile.as_known().ok_or(Error::Denied)?,
            file_import_rules: Vec::new(),
            model: Some(WorkloadModelReleaseFacts {
                role: exactly_one(
                    definition
                        .credential_roles
                        .iter()
                        .filter(|entry| entry.role.as_option() == Some(role)),
                )?
                .clone(),
                injection: exactly_one(
                    profile
                        .credential_injections
                        .iter()
                        .filter(|entry| entry.role.as_option() == Some(role)),
                )?
                .clone(),
                destination: exactly_one(
                    profile
                        .api_destinations
                        .iter()
                        .filter(|entry| entry.id.as_option() == Some(destination_id)),
                )?
                .clone(),
                restrictions: profile.restrictions.as_option().cloned().ok_or(Error::Denied)?,
            }),
        })
    }
}

// The protected permission writer enforces an authenticated owner action on
// each exact personal delegation, including the first gateway permit.
fn owner_permit(
    read: &ConnectionPermissionRead,
    connection: &types::ConnectionId,
    owner: &types::PrincipalId,
) -> Result<WorkloadPermitFacts, Error> {
    let permit = exactly_one(read.permits().iter().filter(|permit| {
        matches!(permit.target.target.as_ref(), Some(connection_target::Target::ConnectionId(id)) if id.as_ref() == connection)
    }))?;
    Ok(WorkloadPermitFacts {
        subject: read.subject.clone(),
        target: permit.target.as_option().cloned().ok_or(Error::Denied)?,
        modes: permit
            .modes
            .iter()
            .map(|mode| mode.as_known().ok_or(Error::Denied))
            .collect::<Result<_, _>>()?,
        purposes: permit
            .workload_purposes
            .iter()
            .map(|purpose| purpose.as_known().ok_or(Error::Denied))
            .collect::<Result<_, _>>()?,
        ceiling: permit.ceiling.as_option().cloned(),
        rule_ref: read.policy_ref(),
        grantor: Some(owner.clone()),
    })
}

fn exactly_one<T>(mut matches: impl Iterator<Item = T>) -> Result<T, Error> {
    let found = matches.next().ok_or(Error::Denied)?;
    match matches.next() {
        Some(_) => Err(Error::Denied),
        None => Ok(found),
    }
}

fn unavailable(error: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::Unavailable(Box::new(error))
}
