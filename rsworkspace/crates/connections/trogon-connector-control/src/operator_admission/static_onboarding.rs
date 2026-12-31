//! Static Connector onboarding over the existing custody client.
//!
//! The transport authenticates the operator and hands this module the exact
//! sealed submission it received. This module authorizes project
//! administration, checks the pinned release declares one unambiguous static
//! role, forwards the request to `StaticCredentialControlService`, and keeps
//! only the nonsecret control receipt for idempotent recovery. The custody
//! service owns candidate material, the provider probe and qualification.

use std::sync::Arc;

use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::catalog::v1alpha1 as catalog_v1;
use trogonai_connections_proto::connections::v1alpha1 as connections_v1;
use trogonai_connections_proto::control::v1alpha1 as control_v1;
use trogonai_credential_broker_proto::material::v1alpha1 as material_v1;
use trogonai_credential_broker_proto::v1alpha1::StaticCredentialKind;

use crate::admin::{
    AdminAction, AdminAuthorizer, AdminContext, AdminError, AdminNamespace, AdminParent, AdminRequestEntry,
    AdminRequestKey, AdminRequestStore, Clock, SystemClock,
};
use crate::clients::StaticCredentialClient;
use crate::onboarding::OnboardingStore;

/// Reads static control receipts without handling submitted material.
#[async_trait::async_trait]
pub trait StaticControlReceiptReader: Send + Sync {
    async fn get_static_control_receipt(
        &self,
        context: &AdminContext,
        request: control_v1::GetControlRequestRequest,
    ) -> Result<control_v1::GetControlRequestResponse, AdminError>;
}

/// The static control action a caller is asking to perform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaticOnboardingAction {
    /// Create a static credential Connection.
    Provision,
    /// Replace the material of an existing static Connection.
    Replace,
}

impl StaticOnboardingAction {
    fn admin_action(self) -> AdminAction {
        match self {
            Self::Provision => AdminAction::CreateApp,
            Self::Replace => AdminAction::UpdateApp,
        }
    }

    fn control_action(self) -> control_v1::ControlAction {
        match self {
            Self::Provision => control_v1::ControlAction::ProvisionStaticConnection,
            Self::Replace => control_v1::ControlAction::ReplaceStaticCredential,
        }
    }

    const fn method(self) -> &'static str {
        match self {
            Self::Provision => "ProvisionStaticConnection",
            Self::Replace => "ReplaceStaticCredential",
        }
    }
}

/// Control-side static onboarding over the existing custody and store ports.
pub struct StaticOnboarding<S, C, R, A> {
    store: S,
    custody: C,
    requests: R,
    authorizer: A,
    clock: Arc<dyn Clock + Send + Sync>,
}

impl<S, C, R, A> StaticOnboarding<S, C, R, A>
where
    S: OnboardingStore,
    C: StaticCredentialClient,
    R: AdminRequestStore,
    A: AdminAuthorizer,
{
    /// Builds the adapter. `authorizer` is the subject-derived operator
    /// admission adapter in production.
    pub fn new(store: S, custody: C, requests: R, authorizer: A) -> Self {
        Self {
            store,
            custody,
            requests,
            authorizer,
            clock: Arc::new(SystemClock),
        }
    }

    /// Uses the supplied clock for the unseen-request issuance window.
    pub fn with_clock(mut self, clock: impl Clock + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// Provisions one static Connection through custody and returns its
    /// scoped control receipt.
    pub async fn provision_static_connection(
        &self,
        context: &AdminContext,
        request: material_v1::ProvisionStaticConnectionRequest,
    ) -> Result<material_v1::ProvisionStaticConnectionResponse, AdminError> {
        let intent = request
            .intent
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("intent is required".to_owned()))?;
        if request.xkey_sealed_submission.is_empty() {
            return Err(AdminError::InvalidArgument("sealed submission is required".to_owned()));
        }
        let parent = intent
            .parent
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("parent is required".to_owned()))?;
        let mutation = intent
            .mutation
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("mutation is required".to_owned()))?;
        if mutation.expected_revision.is_some() {
            return Err(AdminError::InvalidArgument(
                "static provisioning requires a new connection".to_owned(),
            ));
        }
        let request_id = mutation
            .request_id
            .as_option()
            .map(|id| id.value.clone())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| AdminError::InvalidArgument("request_id is required".to_owned()))?;
        let kind = intent
            .kind
            .as_known()
            .filter(|kind| *kind != StaticCredentialKind::Unspecified)
            .ok_or_else(|| AdminError::InvalidArgument("static credential kind is required".to_owned()))?;

        self.authorize(context, StaticOnboardingAction::Provision, &parent)?;
        let key = self.request_key(context, &parent, StaticOnboardingAction::Provision, &request_id);
        let digest = request_digest(&request);
        match self.load_request(&key).await? {
            Some(entry) if entry.intent_digest == digest => {
                return material_v1::ProvisionStaticConnectionResponse::decode_from_slice(&entry.response)
                    .map_err(|error| AdminError::Internal(error.to_string()));
            }
            Some(_) => {}
            None => self.check_issuance(&mutation)?,
        }
        self.validate_static_release(&intent.connector_release, kind).await?;

        let response = self
            .custody
            .provision(request)
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?;
        validate_receipt(
            response
                .receipt
                .as_option()
                .ok_or_else(|| AdminError::Internal("static response has no receipt".to_owned()))?,
            StaticOnboardingAction::Provision,
            &parent,
            &request_id,
        )?;
        self.record(&key, digest, &response).await?;
        Ok(response)
    }

    /// Replaces static material on an existing Connection through custody.
    pub async fn replace_static_credential(
        &self,
        context: &AdminContext,
        request: material_v1::ReplaceStaticCredentialRequest,
    ) -> Result<material_v1::ReplaceStaticCredentialResponse, AdminError> {
        let intent = request
            .intent
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("intent is required".to_owned()))?;
        if request.xkey_sealed_submission.is_empty() {
            return Err(AdminError::InvalidArgument("sealed submission is required".to_owned()));
        }
        let resource = intent
            .resource
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("resource is required".to_owned()))?;
        let parent = resource
            .resource_parent
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("resource parent is required".to_owned()))?;
        let mutation = intent
            .mutation
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("mutation is required".to_owned()))?;
        if mutation.expected_revision.is_none() {
            return Err(AdminError::InvalidArgument(
                "static replacement requires the observed connection revision".to_owned(),
            ));
        }
        let request_id = mutation
            .request_id
            .as_option()
            .map(|id| id.value.clone())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| AdminError::InvalidArgument("request_id is required".to_owned()))?;

        self.authorize(context, StaticOnboardingAction::Replace, &parent)?;
        let key = self.request_key(context, &parent, StaticOnboardingAction::Replace, &request_id);
        let digest = request_digest(&request);
        match self.load_request(&key).await? {
            Some(entry) if entry.intent_digest == digest => {
                return material_v1::ReplaceStaticCredentialResponse::decode_from_slice(&entry.response)
                    .map_err(|error| AdminError::Internal(error.to_string()));
            }
            Some(_) => {}
            None => self.check_issuance(&mutation)?,
        }
        self.validate_static_connection(&parent, &resource).await?;

        let response = self
            .custody
            .replace(request)
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?;
        validate_receipt(
            response
                .receipt
                .as_option()
                .ok_or_else(|| AdminError::Internal("static response has no receipt".to_owned()))?,
            StaticOnboardingAction::Replace,
            &parent,
            &request_id,
        )?;
        self.record(&key, digest, &response).await?;
        Ok(response)
    }

    /// Recovers a static provision or replacement receipt for the
    /// authenticated caller.
    pub async fn get_control_request(
        &self,
        context: &AdminContext,
        request: control_v1::GetControlRequestRequest,
    ) -> Result<control_v1::GetControlRequestResponse, AdminError> {
        let action = match request.action.as_known() {
            Some(control_v1::ControlAction::ProvisionStaticConnection) => StaticOnboardingAction::Provision,
            Some(control_v1::ControlAction::ReplaceStaticCredential) => StaticOnboardingAction::Replace,
            _ => return Err(AdminError::ResourceNotAvailable),
        };
        let parent = request
            .parent
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("parent is required".to_owned()))?;
        let request_id = request
            .request_id
            .as_option()
            .map(|id| id.value.clone())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| AdminError::InvalidArgument("request_id is required".to_owned()))?;
        self.authorize(context, action, &parent)?;
        let key = self.request_key(context, &parent, action, &request_id);
        let entry = self.load_request(&key).await?.ok_or(AdminError::ResourceNotAvailable)?;
        let receipt = match action {
            StaticOnboardingAction::Provision => {
                material_v1::ProvisionStaticConnectionResponse::decode_from_slice(&entry.response)
                    .map_err(|error| AdminError::Internal(error.to_string()))?
                    .receipt
            }
            StaticOnboardingAction::Replace => {
                material_v1::ReplaceStaticCredentialResponse::decode_from_slice(&entry.response)
                    .map_err(|error| AdminError::Internal(error.to_string()))?
                    .receipt
            }
        };
        validate_receipt(
            receipt
                .as_option()
                .ok_or_else(|| AdminError::Internal("static response has no receipt".to_owned()))?,
            action,
            &parent,
            &request_id,
        )?;
        Ok(control_v1::GetControlRequestResponse { receipt })
    }

    fn authorize(
        &self,
        context: &AdminContext,
        action: StaticOnboardingAction,
        parent: &types::ProjectResourceParent,
    ) -> Result<(), AdminError> {
        let parent = types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Project(Box::new(parent.clone()))),
        };
        self.authorizer
            .authorize(context, action.admin_action(), &AdminParent::App(parent))
    }

    fn request_key(
        &self,
        context: &AdminContext,
        parent: &types::ProjectResourceParent,
        action: StaticOnboardingAction,
        request_id: &str,
    ) -> AdminRequestKey {
        let namespace = match &context.namespace {
            AdminNamespace::Platform => "platform".to_owned(),
            AdminNamespace::Tenant(tenant) => format!("tenant:{tenant}"),
        };
        AdminRequestKey {
            namespace,
            principal: context.principal.clone(),
            action: action.method().to_owned(),
            parent: parent
                .project_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default(),
            request_id: request_id.to_owned(),
        }
    }

    async fn load_request(&self, key: &AdminRequestKey) -> Result<Option<AdminRequestEntry>, AdminError> {
        self.requests
            .get(key)
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))
    }

    async fn record<T>(&self, key: &AdminRequestKey, digest: [u8; 32], response: &T) -> Result<(), AdminError>
    where
        T: buffa::Message,
    {
        self.requests
            .put(
                key.clone(),
                AdminRequestEntry {
                    intent_digest: digest,
                    response: response.encode_to_vec(),
                },
            )
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))
    }

    fn check_issuance(&self, mutation: &control_v1::ControlMutation) -> Result<(), AdminError> {
        let issued = mutation
            .issued_at
            .as_option()
            .ok_or_else(|| AdminError::InvalidArgument("mutation issuance time is required".to_owned()))?;
        if !(0..1_000_000_000).contains(&issued.nanos) {
            return Err(AdminError::InvalidArgument("invalid issuance timestamp".to_owned()));
        }
        let now = self.clock.now_seconds();
        if (now.saturating_sub(600)..=now.saturating_add(30)).contains(&issued.seconds) {
            Ok(())
        } else {
            Err(AdminError::RequestExpired)
        }
    }

    async fn validate_static_release(
        &self,
        requested: &types::ConnectorReleaseRef,
        kind: StaticCredentialKind,
    ) -> Result<(), AdminError> {
        let parent = requested
            .resource_parent
            .as_option()
            .ok_or(AdminError::ResourceNotAvailable)?;
        let release_id = requested
            .release_id
            .as_option()
            .map(|id| id.value.as_str())
            .filter(|id| !id.is_empty())
            .ok_or(AdminError::ResourceNotAvailable)?;
        let (release, _) = self
            .store
            .load_release(parent, release_id)
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?
            .ok_or(AdminError::ResourceNotAvailable)?;
        if release_reference(&release) != *requested
            || release.standing.as_known() != Some(catalog_v1::ConnectorReleaseStanding::Published)
        {
            return Err(AdminError::ResourceNotAvailable);
        }
        let definition = release.definition.as_option().ok_or(AdminError::ResourceNotAvailable)?;
        let (method, role_kind) = match kind {
            StaticCredentialKind::ApiKey => (
                catalog_v1::AuthenticationMethod::ApiKey,
                catalog_v1::CredentialRoleKind::ApiKey,
            ),
            StaticCredentialKind::Basic => (
                catalog_v1::AuthenticationMethod::Basic,
                catalog_v1::CredentialRoleKind::BasicCredential,
            ),
            StaticCredentialKind::Unspecified => return Err(AdminError::ResourceNotAvailable),
        };
        if !definition
            .authentication_methods
            .iter()
            .any(|candidate| candidate.as_known() == Some(method))
        {
            return Err(AdminError::ResourceNotAvailable);
        }
        let mut roles = definition.credential_roles.iter().filter(|role| {
            role.authentication_method.as_known() == Some(method) && role.kind.as_known() == Some(role_kind)
        });
        let role = roles.next().ok_or(AdminError::ResourceNotAvailable)?;
        if roles.next().is_some() {
            return Err(AdminError::ResourceNotAvailable);
        }
        let proxy = definition.proxy.as_option().ok_or(AdminError::ResourceNotAvailable)?;
        let mut injections = proxy
            .credential_injections
            .iter()
            .filter(|injection| injection.role.as_option() == role.role.as_option());
        let injection = injections.next().ok_or(AdminError::ResourceNotAvailable)?;
        if injections.next().is_some() {
            return Err(AdminError::ResourceNotAvailable);
        }
        let placement_matches = match kind {
            StaticCredentialKind::ApiKey => !matches!(
                injection.placement,
                Some(catalog_v1::credential_injection::Placement::Basic(_))
            ),
            StaticCredentialKind::Basic => matches!(
                injection.placement,
                Some(catalog_v1::credential_injection::Placement::Basic(_))
            ),
            StaticCredentialKind::Unspecified => false,
        };
        if placement_matches {
            Ok(())
        } else {
            Err(AdminError::ResourceNotAvailable)
        }
    }

    async fn validate_static_connection(
        &self,
        parent: &types::ProjectResourceParent,
        resource: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionResourceName,
    ) -> Result<(), AdminError> {
        let connection_id = resource
            .connection_id
            .as_option()
            .map(|id| id.value.as_str())
            .filter(|id| !id.is_empty())
            .ok_or(AdminError::ResourceNotAvailable)?;
        let (connection, _) = self
            .store
            .load_connection(parent, connection_id)
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?
            .ok_or(AdminError::ResourceNotAvailable)?;
        if connection.id.as_option() != resource.connection_id.as_option()
            || connection.resource_parent.as_option() != Some(parent)
            || project_owner(&connection) != parent.project_id.as_option().map(|id| id.value.as_str())
        {
            return Err(AdminError::PermissionDenied);
        }
        let method = connection
            .configuration
            .as_option()
            .and_then(|committed| committed.configuration.as_option())
            .and_then(|configuration| configuration.authentication.as_option())
            .and_then(|authentication| authentication.method.as_ref());
        if matches!(
            method,
            Some(connections_v1::authentication::Method::ApiCredential(_))
                | Some(connections_v1::authentication::Method::Basic(_))
        ) {
            Ok(())
        } else {
            Err(AdminError::ResourceNotAvailable)
        }
    }
}

fn project_owner(connection: &trogonai_connections_proto::connections::state::v1alpha1::Connection) -> Option<&str> {
    match connection.owner.as_option()?.owner.as_ref()? {
        types::connection_owner::Owner::Project(project) => project.project_id.as_option().map(|id| id.value.as_str()),
        _ => None,
    }
}

#[async_trait::async_trait]
impl<S, C, R, A> StaticControlReceiptReader for StaticOnboarding<S, C, R, A>
where
    S: OnboardingStore + Send + Sync,
    C: StaticCredentialClient + Send + Sync,
    R: AdminRequestStore + Send + Sync,
    A: AdminAuthorizer + Send + Sync,
{
    async fn get_static_control_receipt(
        &self,
        context: &AdminContext,
        request: control_v1::GetControlRequestRequest,
    ) -> Result<control_v1::GetControlRequestResponse, AdminError> {
        self.get_control_request(context, request).await
    }
}

fn release_reference(
    release: &trogonai_connections_proto::catalog::state::v1alpha1::ConnectorRelease,
) -> types::ConnectorReleaseRef {
    types::ConnectorReleaseRef {
        release_id: release.release_id.clone(),
        definition_digest: release.definition_digest.clone(),
        resource_parent: release.resource_parent.clone(),
    }
}

fn request_digest<T: buffa::Message>(request: &T) -> [u8; 32] {
    Sha256::digest(request.encode_to_vec()).into()
}

fn validate_receipt(
    receipt: &control_v1::ControlRequestRecord,
    action: StaticOnboardingAction,
    parent: &types::ProjectResourceParent,
    request_id: &str,
) -> Result<(), AdminError> {
    if receipt.request_id.as_option().map(|id| id.value.as_str()) != Some(request_id)
        || receipt.action.as_known() != Some(action.control_action())
        || receipt.resource_parent.as_option() != Some(parent)
    {
        return Err(AdminError::Internal(
            "static custody receipt does not match the request".to_owned(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
