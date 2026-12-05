//! Grant provisioning and qualification with authority continuity.
//!
//! Control reserves the Connection, persists the exact provisioning intent,
//! and only then asks custody to qualify it. Activation requires the matching
//! qualified authorization; a pending or uncertain qualification never
//! replays a provider effect.

use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogonai_proto::connections::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_proto::connections::catalog::v1alpha1 as catalog_v1;
use trogonai_proto::connections::connections::state::v1alpha1::Connection;
use trogonai_proto::connections::connections::v1alpha1 as connections_v1;
use trogonai_proto::connections::control::v1alpha1 as control_v1;
use trogonai_proto::connections::provider_apps::state::v1alpha1::ProviderApp;
use trogonai_proto::connections::provider_apps::v1alpha1 as apps_v1;
use trogonai_proto::connections::resources::v1alpha1 as resources_v1;
use trogonai_proto::connections::types::v1alpha1 as types;
use trogonai_proto::projects::projects::v1alpha1::ProjectId;
use trogonai_proto::secrets::broker::provisioning::v1alpha1 as provisioning_v1;

use crate::ProvisioningWrite;
use crate::admin::{
    AdminAction, AdminAuthorizer, AdminContext, AdminError, AdminParent, AdminRequestStore, Clock, SystemClock,
};
use crate::connections::{ReserveConnection, UpdateConnection};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QualificationError {
    #[error("qualification transport unavailable: {0}")]
    Unavailable(String),
    #[error("qualification refused: {0}")]
    Refused(String),
}

pub trait QualificationClient {
    type Error: std::error::Error + Send + Sync + 'static;

    fn qualify(
        &self,
        provisioning: types::ProvisioningRef,
    ) -> impl Future<Output = Result<provisioning_v1::QualificationStatus, Self::Error>> + Send;
    fn get(
        &self,
        provisioning: types::ProvisioningRef,
    ) -> impl Future<Output = Result<provisioning_v1::GetQualificationResponse, Self::Error>> + Send;
}

pub trait OnboardingStore {
    type Error: std::error::Error + Send + Sync + 'static;

    fn load_release(
        &self,
        parent: &types::ConnectorReleaseParent,
        release_id: &str,
    ) -> impl Future<Output = Result<Option<(ConnectorRelease, u64)>, Self::Error>> + Send;
    fn load_app(
        &self,
        parent: &types::ProviderAppParent,
        app_id: &str,
    ) -> impl Future<Output = Result<Option<(ProviderApp, u64)>, Self::Error>> + Send;
    fn list_apps(
        &self,
        parent: &types::ProviderAppParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> impl Future<Output = Result<(Vec<resources_v1::ProviderAppResource>, Option<String>), Self::Error>> + Send;
    fn load_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> impl Future<Output = Result<Option<(Connection, u64)>, Self::Error>> + Send;
    fn reserve_connection(&self, command: ReserveConnection) -> impl Future<Output = Result<u64, Self::Error>> + Send;
    fn update_connection(
        &self,
        command: UpdateConnection,
        expected_revision: u64,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send;
    fn save_provisioning(
        &self,
        provisioning: types::ProvisioningRef,
    ) -> impl Future<Output = Result<ProvisioningWrite, Self::Error>> + Send;
    fn load_provisioning(
        &self,
        operation_id: &str,
    ) -> impl Future<Output = Result<Option<types::ProvisioningRef>, Self::Error>> + Send;
}

fn release_issuer(release: &ConnectorRelease) -> Option<&types::Issuer> {
    let definition = release.definition.as_option()?;
    let oauth = definition.oauth.as_option()?;
    match oauth.endpoints.as_ref()? {
        trogonai_proto::connections::catalog::v1alpha1::o_auth_profile::Endpoints::Declared(endpoints) => {
            endpoints.issuer.as_option()
        }
        _ => None,
    }
}

fn app_parent_matches(app: &ProviderApp, parent: &types::ProviderAppParent) -> bool {
    app.resource_parent.as_option() == Some(parent)
}

fn app_is_active(app: &ProviderApp) -> bool {
    app.lifecycle.to_i32() == apps_v1::ProviderAppLifecycle::Active as i32
}

fn app_matches_release(app: &ProviderApp, release: &ConnectorRelease, confidential: bool) -> bool {
    let connector_matches = app.connector_id.as_option()
        == release
            .resource_parent
            .as_option()
            .and_then(|parent| parent.connector_id.as_option());
    let Some(issuer) = release_issuer(release) else {
        return false;
    };
    let Some(kind) = app.kind.kind.as_ref() else {
        return false;
    };
    let (method, client_issuer) = match kind {
        apps_v1::provider_app_kind::Kind::OauthClient(client) => {
            (client.client_authentication_method, client.issuer.as_option())
        }
        apps_v1::provider_app_kind::Kind::GrantClient(client) => {
            use apps_v1::grant_client_app::ClientAuthentication;
            let method = match client.client_authentication.as_ref() {
                Some(ClientAuthentication::ClientSecretBasic(_)) => {
                    types::ClientAuthenticationMethod::ClientSecretBasic
                }
                Some(ClientAuthentication::ClientSecretPost(_)) => types::ClientAuthenticationMethod::ClientSecretPost,
                Some(ClientAuthentication::SigningKey(_)) => types::ClientAuthenticationMethod::PrivateKeyJwt,
                None => return false,
            };
            (method.into(), client.issuer.as_option())
        }
        apps_v1::provider_app_kind::Kind::InstallationApp(_)
        | apps_v1::provider_app_kind::Kind::ClientIdMetadataDocument(_)
        | apps_v1::provider_app_kind::Kind::DynamicClient(_) => return false,
    };
    connector_matches
        && app.issuer.as_option() == Some(issuer)
        && client_issuer == Some(issuer)
        && (!confidential || method.as_known() != Some(types::ClientAuthenticationMethod::None))
        && release.definition.oauth.client_authentication_methods.contains(&method)
}

fn project_parent_for_app(parent: &types::ProjectResourceParent) -> types::ProviderAppParent {
    types::ProviderAppParent {
        scope: Some(types::provider_app_parent::Scope::Project(Box::new(parent.clone()))),
    }
}

fn platform_parent() -> types::ProviderAppParent {
    types::ProviderAppParent {
        scope: Some(types::provider_app_parent::Scope::Platform(Box::new(
            types::PlatformResourceParent {},
        ))),
    }
}

async fn resolve_app<S: OnboardingStore>(
    store: &S,
    custody: &types::ProjectResourceParent,
    release: &ConnectorRelease,
    requested: Option<&types::ProviderAppRef>,
    confidential: bool,
) -> Result<types::ProviderAppRef, AdminError> {
    let project_parent = project_parent_for_app(custody);
    let platform = platform_parent();
    if let Some(requested) = requested {
        let parent = requested
            .resource_parent
            .as_option()
            .ok_or_else(|| AdminError::InvalidArgument("app parent is required".to_owned()))?;
        if parent != &project_parent && parent != &platform {
            return Err(AdminError::ResourceNotAvailable);
        }
        let app_id = requested
            .provider_app_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        let (app, _) = store
            .load_app(parent, app_id)
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?
            .ok_or(AdminError::ResourceNotAvailable)?;
        if app.provider_app_id != requested.provider_app_id
            || !app_parent_matches(&app, parent)
            || !app_is_active(&app)
            || !app_matches_release(&app, release, confidential)
        {
            return Err(AdminError::ResourceNotAvailable);
        }
        return Ok(requested.clone());
    }

    for parent in [&project_parent, &platform] {
        if let Some(app) = infer_app(store, parent, release, confidential).await? {
            return Ok(app);
        }
    }
    Err(AdminError::ResourceNotAvailable)
}

async fn infer_app<S: OnboardingStore>(
    store: &S,
    parent: &types::ProviderAppParent,
    release: &ConnectorRelease,
    confidential: bool,
) -> Result<Option<types::ProviderAppRef>, AdminError> {
    let mut selected = None;
    let mut cursor = None;
    loop {
        let (page, next) = store
            .list_apps(parent, 200, cursor.as_deref())
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?;
        for resource in page {
            let Some(name) = resource.resource.as_option() else {
                continue;
            };
            let Some(id) = name.provider_app_id.as_option() else {
                continue;
            };
            if name.resource_parent.as_option() != Some(parent) {
                return Err(AdminError::ResourceNotAvailable);
            }
            let Some((app, _)) = store
                .load_app(parent, &id.value)
                .await
                .map_err(|error| AdminError::Unavailable(error.to_string()))?
            else {
                continue;
            };
            if app.provider_app_id != name.provider_app_id || !app_parent_matches(&app, parent) {
                return Err(AdminError::ResourceNotAvailable);
            }
            if app_is_active(&app) && app_matches_release(&app, release, confidential) {
                if selected.is_some() {
                    return Err(AdminError::InvalidArgument(
                        "multiple eligible provider apps; an explicit pin is required".to_owned(),
                    ));
                }
                selected = Some(types::ProviderAppRef {
                    provider_app_id: name.provider_app_id.clone(),
                    resource_parent: parent.clone().into(),
                });
            }
        }
        let Some(next) = next else {
            return Ok(selected);
        };
        cursor = Some(next);
    }
}

fn owner_is_person(owner: &types::ConnectionOwner) -> Option<&types::PrincipalId> {
    match owner.owner.as_ref()? {
        types::connection_owner::Owner::Person(person) => person.principal_id.as_option(),
        _ => None,
    }
}

fn owner_is_project(owner: &types::ConnectionOwner) -> Option<&ProjectId> {
    match owner.owner.as_ref()? {
        types::connection_owner::Owner::Project(project) => project.project_id.as_option(),
        _ => None,
    }
}

fn connection_configuration(
    release: &ConnectorRelease,
    app: &types::ProviderAppRef,
    owner: &types::ConnectionOwner,
    requested_scopes: Vec<types::ProviderScope>,
    method: &control_v1::new_grant_connection::Method,
    actor_app: Option<&types::ProviderAppRef>,
) -> Result<connections_v1::ConnectionConfiguration, AdminError> {
    let subject_kind = release
        .definition
        .as_option()
        .and_then(|definition| definition.identity_probe.as_option())
        .map(|probe| probe.subject_kind)
        .unwrap_or_default();
    let authentication = match method {
        control_v1::new_grant_connection::Method::ClientCredentials(_) => connections_v1::Authentication {
            method: Some(connections_v1::authentication::Method::ClientCredentials(Box::new(
                connections_v1::ClientCredentialsGrant {},
            ))),
        },
        control_v1::new_grant_connection::Method::FederatedUserExchange(_) => connections_v1::Authentication {
            method: Some(connections_v1::authentication::Method::UserExchange(Box::new(
                connections_v1::UserExchangeGrant {
                    actor_app_ref: actor_app.cloned().into(),
                    subject_source: Some(connections_v1::user_exchange_grant::SubjectSource::FederatedUser(
                        Box::default(),
                    )),
                },
            ))),
        },
        control_v1::new_grant_connection::Method::LinkedUserExchange(source) => connections_v1::Authentication {
            method: Some(connections_v1::authentication::Method::UserExchange(Box::new(
                connections_v1::UserExchangeGrant {
                    actor_app_ref: actor_app.cloned().into(),
                    subject_source: Some(connections_v1::user_exchange_grant::SubjectSource::LinkedGrant(
                        Box::new((**source).clone()),
                    )),
                },
            ))),
        },
    };
    if owner_is_person(owner).is_none()
        && matches!(
            method,
            control_v1::new_grant_connection::Method::FederatedUserExchange(_)
                | control_v1::new_grant_connection::Method::LinkedUserExchange(_)
        )
    {
        return Err(AdminError::InvalidArgument(
            "delegated grants require a person owner".to_owned(),
        ));
    }
    if owner_is_person(owner).is_some()
        && matches!(method, control_v1::new_grant_connection::Method::ClientCredentials(_))
    {
        return Err(AdminError::InvalidArgument(
            "machine grants require a non-person owner".to_owned(),
        ));
    }
    Ok(connections_v1::ConnectionConfiguration {
        contract_version: "1".to_owned(),
        connector_release_ref: release_ref(release).into(),
        provider_app_ref: app.clone().into(),
        actor_subject_kind: subject_kind,
        requested_scopes,
        authentication: authentication.into(),
    })
}

fn release_ref(release: &ConnectorRelease) -> types::ConnectorReleaseRef {
    types::ConnectorReleaseRef {
        release_id: release.release_id.clone(),
        definition_digest: release.definition_digest.clone(),
        resource_parent: release.resource_parent.clone(),
    }
}

async fn resolve_release<S: OnboardingStore>(
    store: &S,
    requested: &types::ConnectorReleaseRef,
) -> Result<ConnectorRelease, AdminError> {
    let parent = requested
        .resource_parent
        .as_option()
        .ok_or(AdminError::ResourceNotAvailable)?;
    let id = requested
        .release_id
        .as_option()
        .ok_or(AdminError::ResourceNotAvailable)?;
    let (release, _) = store
        .load_release(parent, &id.value)
        .await
        .map_err(|error| AdminError::Unavailable(error.to_string()))?
        .ok_or(AdminError::ResourceNotAvailable)?;
    if release_ref(&release) != *requested
        || release.standing.as_known() != Some(catalog_v1::ConnectorReleaseStanding::Published)
    {
        return Err(AdminError::ResourceNotAvailable);
    }
    Ok(release)
}

fn user_exchange_profile<'a>(
    release: &'a ConnectorRelease,
    method: &control_v1::new_grant_connection::Method,
) -> Result<Option<&'a catalog_v1::UserExchangeProfile>, AdminError> {
    use catalog_v1::{AuthenticationMethod, user_exchange_profile::SubjectSource};
    use control_v1::new_grant_connection::Method;

    let definition = release.definition.as_option().ok_or(AdminError::ResourceNotAvailable)?;
    if matches!(method, Method::ClientCredentials(_)) {
        if definition.client_credentials.is_set()
            && definition
                .authentication_methods
                .contains(&AuthenticationMethod::ClientCredentials.into())
        {
            return Ok(None);
        }
        return Err(AdminError::ResourceNotAvailable);
    }
    let profile = definition
        .user_exchange
        .as_option()
        .ok_or(AdminError::ResourceNotAvailable)?;
    let compatible = match (method, profile.subject_source.as_ref()) {
        (Method::FederatedUserExchange(_), Some(SubjectSource::FederatedUser(_))) => true,
        (Method::LinkedUserExchange(link), Some(SubjectSource::LinkedGrant(source))) => {
            link.connector_release_ref == source.release
        }
        _ => false,
    };
    if !compatible
        || profile.protocol.is_none()
        || !definition
            .authentication_methods
            .contains(&AuthenticationMethod::UserExchange.into())
    {
        return Err(AdminError::ResourceNotAvailable);
    }
    Ok(Some(profile))
}

fn committed_configuration(
    configuration: connections_v1::ConnectionConfiguration,
) -> Result<connections_v1::CommittedConfiguration, AdminError> {
    let bytes = configuration.encode_to_vec();
    Ok(connections_v1::CommittedConfiguration {
        configuration: configuration.into(),
        configuration_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: Sha256::digest(&bytes).to_vec(),
        }
        .into(),
        configuration_bytes: bytes,
    })
}

fn provisioning_ref(
    operation_id: String,
    connection_id: types::ConnectionId,
    configuration: &connections_v1::CommittedConfiguration,
    parent: &types::ProjectResourceParent,
    generation: u64,
    owner: &types::ConnectionOwner,
) -> Result<types::ProvisioningRef, AdminError> {
    Ok(types::ProvisioningRef {
        operation_id: types::CredentialOperationId { value: operation_id }.into(),
        connection: types::ConnectionRef {
            connection_id: connection_id.into(),
            configuration_digest: configuration.configuration_digest.clone(),
            connector_release_ref: configuration
                .configuration
                .as_option()
                .map(|configuration| configuration.connector_release_ref.clone())
                .unwrap_or_default(),
            resource_parent: parent.clone().into(),
        }
        .into(),
        authorization_generation: generation,
        owner: owner.clone().into(),
    })
}

fn request_identity(key: &crate::admin::AdminRequestKey, domain: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(domain);
    for part in [
        &key.namespace,
        &key.parent,
        &key.principal,
        &key.action,
        &key.request_id,
    ] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    hex::encode(hash.finalize())
}

fn qualification_outcome(
    status: provisioning_v1::QualificationStatus,
    requested: &types::ProvisioningRef,
    now_seconds: i64,
) -> Result<
    (
        control_v1::ControlRequestPhase,
        Option<connections_v1::AuthorizationRecord>,
    ),
    AdminError,
> {
    use control_v1::ControlRequestPhase;
    use provisioning_v1::qualification_status::Result as Qualification;

    if status.provisioning.as_option() != Some(requested) {
        return Err(AdminError::Internal(
            "qualification refers to another provisioning operation".to_owned(),
        ));
    }
    match status.result {
        Some(Qualification::Qualified(qualified)) => {
            let authorization = qualified
                .authorization
                .into_option()
                .ok_or_else(|| AdminError::Internal("qualification has no authorization".to_owned()))?;
            if authorization.provisioning.as_option() != Some(requested)
                || authorization.authorization_generation != requested.authorization_generation
                || qualified.registry_epoch == 0
                || qualified.registry_revision == 0
                || qualified.valid_until.seconds <= now_seconds
            {
                return Err(AdminError::Internal(
                    "qualification authorization is stale or inconsistent".to_owned(),
                ));
            }
            Ok((ControlRequestPhase::Committed, Some(authorization)))
        }
        Some(Qualification::Pending(_)) => Ok((ControlRequestPhase::Accepted, None)),
        Some(Qualification::Failed(_)) => Ok((ControlRequestPhase::Failed, None)),
        Some(Qualification::OutcomeUnknown(_)) | None => Ok((ControlRequestPhase::OutcomeUnknown, None)),
    }
}

fn receipt(
    request_id: &str,
    phase: control_v1::ControlRequestPhase,
    connection: resources_v1::ConnectionResourceName,
    parent: &types::ProjectResourceParent,
    accepted_at_seconds: i64,
) -> control_v1::ControlRequestRecord {
    control_v1::ControlRequestRecord {
        request_id: control_v1::ControlRequestId {
            value: request_id.to_owned(),
        }
        .into(),
        action: control_v1::ControlAction::ProvisionGrantConnection.into(),
        phase: phase.into(),
        connection: connection.into(),
        authorization_attempt: Default::default(),
        accepted_at: buffa_types::google::protobuf::Timestamp {
            seconds: accepted_at_seconds,
            nanos: 0,
            ..Default::default()
        }
        .into(),
        failure: Default::default(),
        resource_parent: parent.clone().into(),
    }
}

pub struct GrantProvisioning<S, Q, R> {
    store: S,
    qualification: Q,
    requests: R,
    authorizer: Box<dyn AdminAuthorizer + Send + Sync>,
    clock: std::sync::Arc<dyn Clock + Send + Sync>,
}

impl<S, Q, R> GrantProvisioning<S, Q, R>
where
    S: OnboardingStore,
    Q: QualificationClient,
    R: AdminRequestStore,
{
    pub fn new(
        store: S,
        qualification: Q,
        requests: R,
        authorizer: impl AdminAuthorizer + Send + Sync + 'static,
    ) -> Self {
        Self {
            store,
            qualification,
            requests,
            authorizer: Box::new(authorizer),
            clock: std::sync::Arc::new(SystemClock),
        }
    }

    fn authorize(&self, context: &AdminContext, action: AdminAction, parent: &AdminParent) -> Result<(), AdminError> {
        self.authorizer.authorize(context, action, parent)
    }

    pub fn with_clock(mut self, clock: impl Clock + Send + Sync + 'static) -> Self {
        self.clock = std::sync::Arc::new(clock);
        self
    }

    fn request_key(
        &self,
        context: &AdminContext,
        parent: &types::ProjectResourceParent,
        request_id: &str,
    ) -> crate::admin::AdminRequestKey {
        let namespace = match &context.namespace {
            crate::admin::AdminNamespace::Platform => "platform".to_owned(),
            crate::admin::AdminNamespace::Tenant(tenant) => format!("tenant:{tenant}"),
        };
        crate::admin::AdminRequestKey {
            namespace,
            principal: context.principal.clone(),
            action: "ProvisionGrantConnection".to_owned(),
            parent: parent
                .project_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default(),
            request_id: request_id.to_owned(),
        }
    }

    async fn recover(
        &self,
        context: &AdminContext,
        parent: &types::ProjectResourceParent,
        request_id: &str,
        intent: &impl serde::Serialize,
    ) -> Result<Option<control_v1::ProvisionGrantConnectionResponse>, AdminError> {
        let key = self.request_key(context, parent, request_id);
        let Some(existing) = self
            .requests
            .get(&key)
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?
        else {
            return Ok(None);
        };
        let digest: [u8; 32] = Sha256::digest(serde_json::to_vec(intent).unwrap_or_default()).into();
        if existing.intent_digest != digest {
            return Err(AdminError::IdempotencyConflict);
        }
        let response = control_v1::ProvisionGrantConnectionResponse::decode_from_slice(&existing.response)
            .map_err(|error| AdminError::Internal(error.to_string()))?;
        if matches!(
            response.receipt.phase.as_known(),
            Some(control_v1::ControlRequestPhase::Accepted | control_v1::ControlRequestPhase::OutcomeUnknown)
        ) {
            return Ok(None);
        }
        Ok(Some(response))
    }

    async fn record(
        &self,
        context: &AdminContext,
        parent: &types::ProjectResourceParent,
        request_id: &str,
        intent: &impl serde::Serialize,
        response: &control_v1::ProvisionGrantConnectionResponse,
    ) -> Result<(), AdminError> {
        let key = self.request_key(context, parent, request_id);
        let digest = Sha256::digest(serde_json::to_vec(intent).unwrap_or_default()).into();
        self.requests
            .put(
                key,
                crate::admin::AdminRequestEntry {
                    intent_digest: digest,
                    response: response.encode_to_vec(),
                },
            )
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))
    }

    pub async fn get_control_request(
        &self,
        context: &AdminContext,
        request: control_v1::GetControlRequestRequest,
    ) -> Result<control_v1::GetControlRequestResponse, AdminError> {
        let parent = request
            .parent
            .as_option()
            .ok_or_else(|| AdminError::InvalidArgument("parent is required".into()))?;
        let request_id = request
            .request_id
            .as_option()
            .filter(|id| !id.value.is_empty())
            .ok_or_else(|| AdminError::InvalidArgument("request ID is required".into()))?;
        if request.action.as_known() != Some(control_v1::ControlAction::ProvisionGrantConnection) {
            return Err(AdminError::ResourceNotAvailable);
        }
        self.authorize(
            context,
            AdminAction::ProvisionGrant,
            &AdminParent::App(project_parent_for_app(parent)),
        )?;
        let key = self.request_key(context, parent, &request_id.value);
        let existing = self
            .requests
            .get(&key)
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?
            .ok_or(AdminError::ResourceNotAvailable)?;
        let response = control_v1::ProvisionGrantConnectionResponse::decode_from_slice(&existing.response)
            .map_err(|error| AdminError::Internal(error.to_string()))?;
        let receipt = response.receipt.as_option().ok_or(AdminError::ResourceNotAvailable)?;
        if receipt.request_id.as_option() != Some(request_id)
            || receipt.action != request.action
            || receipt.resource_parent.as_option() != Some(parent)
        {
            return Err(AdminError::ResourceNotAvailable);
        }
        Ok(control_v1::GetControlRequestResponse {
            receipt: response.receipt,
        })
    }

    pub async fn provision_grant_connection(
        &self,
        context: &AdminContext,
        request: control_v1::ProvisionGrantConnectionRequest,
    ) -> Result<control_v1::ProvisionGrantConnectionResponse, AdminError> {
        let mutation = request
            .mutation
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("mutation is required".to_owned()))?;
        let request_id = mutation
            .request_id
            .as_option()
            .map(|id| id.value.clone())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| AdminError::InvalidArgument("request_id is required".to_owned()))?;
        match request.target.as_ref() {
            Some(control_v1::provision_grant_connection_request::Target::Create(create)) => {
                self.provision_create(context, &request, &mutation, &request_id, create)
                    .await
            }
            Some(control_v1::provision_grant_connection_request::Target::Requalify(requalify)) => {
                self.requalify(context, &request, &mutation, &request_id, requalify)
                    .await
            }
            None => Err(AdminError::InvalidArgument("target is required".to_owned())),
        }
    }

    async fn provision_create(
        &self,
        context: &AdminContext,
        request: &control_v1::ProvisionGrantConnectionRequest,
        mutation: &control_v1::ControlMutation,
        request_id: &str,
        create: &control_v1::NewGrantConnection,
    ) -> Result<control_v1::ProvisionGrantConnectionResponse, AdminError> {
        if mutation.expected_revision.is_some() {
            return Err(AdminError::InvalidArgument(
                "creation requires a new connection stream".to_owned(),
            ));
        }
        let parent = create
            .parent
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("parent is required".to_owned()))?;
        let owner = create
            .owner
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("owner is required".to_owned()))?;
        let release_ref = create
            .connector_release
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("connector release is required".to_owned()))?;
        if let Some(project) = owner_is_project(&owner)
            && Some(project) != parent.project_id.as_option()
        {
            return Err(AdminError::InvalidArgument(
                "the project owner is the custody parent".to_owned(),
            ));
        }
        self.authorize(
            context,
            AdminAction::ProvisionGrant,
            &AdminParent::App(project_parent_for_app(&parent)),
        )?;
        if let Some(existing) = self.recover(context, &parent, request_id, request).await? {
            return Ok(existing);
        }
        let release = resolve_release(&self.store, &release_ref).await?;
        let method = create
            .method
            .as_ref()
            .ok_or_else(|| AdminError::InvalidArgument("method is required".to_owned()))?;
        if let Some(person) = owner_is_person(&owner)
            && context.principal != person.value
        {
            return Err(AdminError::PermissionDenied);
        }
        let exchange = user_exchange_profile(&release, method)?;
        if let control_v1::new_grant_connection::Method::LinkedUserExchange(source) = method {
            let source_parent = source
                .resource_parent
                .as_option()
                .ok_or_else(|| AdminError::InvalidArgument("source parent is required".to_owned()))?;
            let source_id = source
                .connection_id
                .as_option()
                .map(|id| id.value.as_str())
                .unwrap_or_default();
            let (source_connection, _) = self
                .store
                .load_connection(source_parent, source_id)
                .await
                .map_err(|error| AdminError::Unavailable(error.to_string()))?
                .ok_or(AdminError::ResourceNotAvailable)?;
            if source_connection.id != source.connection_id
                || source_connection.resource_parent.as_option() != Some(source_parent)
            {
                return Err(AdminError::ResourceNotAvailable);
            }
            if source_connection.owner.as_option() != Some(&owner) {
                return Err(AdminError::InvalidArgument(
                    "linked source must belong to the same person owner".to_owned(),
                ));
            }
            if source_connection.lifecycle.to_i32() != connections_v1::ConnectionLifecycle::Active as i32 {
                return Err(AdminError::ResourceNotAvailable);
            }
            if source_connection.connector_release_ref.as_option() != Some(&source.connector_release_ref)
                || source_connection
                    .configuration
                    .as_option()
                    .map(|configuration| &configuration.configuration_digest)
                    != Some(&source.configuration_digest)
            {
                return Err(AdminError::InvalidArgument(
                    "linked source pin does not match the current connection".to_owned(),
                ));
            }
            use catalog_v1::user_exchange_profile::SubjectSource;
            let Some(SubjectSource::LinkedGrant(profile)) =
                exchange.and_then(|profile| profile.subject_source.as_ref())
            else {
                return Err(AdminError::ResourceNotAvailable);
            };
            if !source_connection
                .authorization
                .bindings
                .iter()
                .any(|binding| binding.role == profile.role)
            {
                return Err(AdminError::ResourceNotAvailable);
            }
        }
        let requester = resolve_app(
            &self.store,
            &parent,
            &release,
            create.apps.as_option().and_then(|apps| apps.requester.as_option()),
            exchange.is_none(),
        )
        .await?;
        let actor_pin = create.apps.as_option().and_then(|apps| apps.actor.as_option());
        let actor_profile =
            exchange
                .and_then(|profile| profile.protocol.as_ref())
                .and_then(|protocol| match protocol {
                    catalog_v1::user_exchange_profile::Protocol::TokenExchange(profile) => profile.actor.as_option(),
                    catalog_v1::user_exchange_profile::Protocol::JwtBearer(_) => None,
                });
        let actor = if let Some(profile) = actor_profile {
            let actor_release = resolve_release(&self.store, &profile.source.release).await?;
            if actor_release.definition.client_credentials.is_unset()
                || !actor_release.definition.credential_roles.iter().any(|role| {
                    role.role == profile.source.role
                        && role.authentication_method.as_known()
                            == Some(catalog_v1::AuthenticationMethod::ClientCredentials)
                        && role.kind.as_known() == Some(catalog_v1::CredentialRoleKind::OauthTokenSet)
                })
            {
                return Err(AdminError::ResourceNotAvailable);
            }
            Some(resolve_app(&self.store, &parent, &actor_release, actor_pin, true).await?)
        } else {
            if actor_pin.is_some() {
                return Err(AdminError::InvalidArgument(
                    "the reviewed grant profile has no actor app".to_owned(),
                ));
            }
            None
        };
        let configuration = connection_configuration(
            &release,
            &requester,
            &owner,
            create.optional_scopes.clone(),
            method,
            actor.as_ref(),
        )?;
        let configuration = committed_configuration(configuration)?;
        let request_key = self.request_key(context, &parent, request_id);
        let connection_id = types::ConnectionId {
            value: request_identity(&request_key, b"connector.connection.v1"),
        };
        let reserve = ReserveConnection(connections_v1::ReserveConnection {
            connection_id: connection_id.clone().into(),
            owner: owner.clone().into(),
            connector_release_ref: release_ref.into(),
            provider_app_ref: requester.into(),
            resource_parent: parent.clone().into(),
        });
        let provisioning = provisioning_ref(
            request_identity(&request_key, b"connector.qualification.v1"),
            connection_id.clone(),
            &configuration,
            &parent,
            1,
            &owner,
        )?;
        self.authorize_issuance(mutation, &provisioning).await?;
        let connection_name = resources_v1::ConnectionResourceName {
            resource_parent: parent.clone().into(),
            connection_id: connection_id.clone().into(),
        };
        let revision = if let Some((current, revision)) = self
            .store
            .load_connection(&parent, &connection_id.value)
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?
        {
            if current.id != reserve.0.connection_id
                || current.owner != reserve.0.owner
                || current.resource_parent != reserve.0.resource_parent
                || current.connector_release_ref != reserve.0.connector_release_ref
                || current.provider_app_ref != reserve.0.provider_app_ref
            {
                return Err(AdminError::IdempotencyConflict);
            }
            if current.authorization.provisioning.as_option() == Some(&provisioning)
                && current.configuration.as_option() == Some(&configuration)
            {
                return self
                    .finish_create(
                        context,
                        request,
                        request_id,
                        &parent,
                        connection_name,
                        configuration,
                        revision,
                        (control_v1::ControlRequestPhase::Committed, None),
                    )
                    .await;
            }
            if current.lifecycle.as_known() != Some(connections_v1::ConnectionLifecycle::Pending) {
                return Err(AdminError::RevisionConflict);
            }
            revision
        } else {
            self.store
                .reserve_connection(reserve)
                .await
                .map_err(|error| AdminError::Unavailable(error.to_string()))?
        };
        let status = self.request_qualification(&provisioning).await?;
        let outcome = qualification_outcome(status, &provisioning, self.clock.now_seconds())?;
        let response = self
            .finish_create(
                context,
                request,
                request_id,
                &parent,
                connection_name,
                configuration,
                revision,
                outcome,
            )
            .await?;
        Ok(response)
    }

    async fn request_qualification(
        &self,
        provisioning: &types::ProvisioningRef,
    ) -> Result<provisioning_v1::QualificationStatus, AdminError> {
        use provisioning_v1::get_qualification_response::Result as Lookup;
        let write = self
            .store
            .save_provisioning(provisioning.clone())
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?;
        let result = match write {
            ProvisioningWrite::Recorded => self.qualification.qualify(provisioning.clone()).await.ok(),
            ProvisioningWrite::Existing => {
                self.qualification
                    .get(provisioning.clone())
                    .await
                    .ok()
                    .and_then(|response| match response.result {
                        Some(Lookup::Status(status)) => Some(*status),
                        _ => None,
                    })
            }
        };
        Ok(result.unwrap_or_else(|| provisioning_v1::QualificationStatus {
            provisioning: provisioning.clone().into(),
            result: Some(provisioning_v1::qualification_status::Result::OutcomeUnknown(
                Box::default(),
            )),
        }))
    }

    async fn authorize_issuance(
        &self,
        mutation: &control_v1::ControlMutation,
        provisioning: &types::ProvisioningRef,
    ) -> Result<(), AdminError> {
        let issued = mutation
            .issued_at
            .as_option()
            .ok_or_else(|| AdminError::InvalidArgument("mutation issuance time is required".to_owned()))?;
        if !(0..1_000_000_000).contains(&issued.nanos) {
            return Err(AdminError::InvalidArgument("invalid issuance timestamp".to_owned()));
        }
        let now = self.clock.now_seconds();
        if (now.saturating_sub(600)..=now.saturating_add(30)).contains(&issued.seconds) {
            return Ok(());
        }
        match self
            .store
            .load_provisioning(&provisioning.operation_id.value)
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?
        {
            Some(recorded) if recorded == *provisioning => Ok(()),
            Some(_) => Err(AdminError::IdempotencyConflict),
            None => Err(AdminError::RequestExpired),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn finish_create(
        &self,
        context: &AdminContext,
        request: &control_v1::ProvisionGrantConnectionRequest,
        request_id: &str,
        parent: &types::ProjectResourceParent,
        connection: resources_v1::ConnectionResourceName,
        configuration: connections_v1::CommittedConfiguration,
        revision: u64,
        (phase, authorization): (
            control_v1::ControlRequestPhase,
            Option<connections_v1::AuthorizationRecord>,
        ),
    ) -> Result<control_v1::ProvisionGrantConnectionResponse, AdminError> {
        let now = self.clock.now_seconds();
        if let Some(authorization) = authorization {
            if authorization
                .provider_account
                .as_option()
                .map(|account| account.subject_kind)
                != Some(configuration.configuration.actor_subject_kind)
            {
                return Err(AdminError::Internal(
                    "qualified account does not match the configured subject kind".to_owned(),
                ));
            }
            let activate = UpdateConnection::Activate(connections_v1::ActivateConnection {
                connection_id: connection.connection_id.clone(),
                configuration: configuration.into(),
                authorization: authorization.into(),
                mcp_protected_resource: Default::default(),
                egress_acknowledgement: Default::default(),
                resource_parent: parent.clone().into(),
            });
            self.store
                .update_connection(activate, revision)
                .await
                .map_err(|error| AdminError::Unavailable(error.to_string()))?;
        }
        let record = receipt(request_id, phase, connection, parent, now);
        let response = control_v1::ProvisionGrantConnectionResponse { receipt: record.into() };
        self.record(context, parent, request_id, request, &response).await?;
        Ok(response)
    }

    async fn requalify(
        &self,
        context: &AdminContext,
        request: &control_v1::ProvisionGrantConnectionRequest,
        mutation: &control_v1::ControlMutation,
        request_id: &str,
        requalify: &control_v1::RequalifyGrantConnection,
    ) -> Result<control_v1::ProvisionGrantConnectionResponse, AdminError> {
        let expected_revision = mutation
            .expected_revision
            .ok_or_else(|| AdminError::InvalidArgument("expected revision is required".to_owned()))?;
        let resource = requalify
            .connection
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("connection is required".to_owned()))?;
        let parent = resource
            .resource_parent
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("connection parent is required".to_owned()))?;
        let connection_id = resource
            .connection_id
            .as_option()
            .cloned()
            .ok_or_else(|| AdminError::InvalidArgument("connection id is required".to_owned()))?;
        self.authorize(
            context,
            AdminAction::ProvisionGrant,
            &AdminParent::App(project_parent_for_app(&parent)),
        )?;
        if let Some(existing) = self.recover(context, &parent, request_id, request).await? {
            return Ok(existing);
        }
        let (connection, observed_revision) = self
            .store
            .load_connection(&parent, &connection_id.value)
            .await
            .map_err(|error| AdminError::Unavailable(error.to_string()))?
            .ok_or(AdminError::ResourceNotAvailable)?;
        if connection.id.as_option() != Some(&connection_id) || connection.resource_parent.as_option() != Some(&parent)
        {
            return Err(AdminError::ResourceNotAvailable);
        }
        let authorization = connection
            .authorization
            .as_option()
            .ok_or(AdminError::ResourceNotAvailable)?;
        let owner = connection
            .owner
            .as_option()
            .cloned()
            .ok_or(AdminError::ResourceNotAvailable)?;
        if let Some(person) = owner_is_person(&owner)
            && context.principal != person.value
        {
            return Err(AdminError::PermissionDenied);
        }
        let configuration = connection
            .configuration
            .as_option()
            .cloned()
            .ok_or(AdminError::ResourceNotAvailable)?;
        let generation = requalify
            .expected_authorization_generation
            .checked_add(1)
            .ok_or(AdminError::RevisionConflict)?;
        let provisioning = provisioning_ref(
            request_identity(
                &self.request_key(context, &parent, request_id),
                b"connector.qualification.v1",
            ),
            connection_id.clone(),
            &configuration,
            &parent,
            generation,
            &owner,
        )?;
        if authorization.provisioning.as_option() == Some(&provisioning)
            && authorization.authorization_generation == generation
        {
            let response = control_v1::ProvisionGrantConnectionResponse {
                receipt: receipt(
                    request_id,
                    control_v1::ControlRequestPhase::Committed,
                    resource,
                    &parent,
                    self.clock.now_seconds(),
                )
                .into(),
            };
            self.record(context, &parent, request_id, request, &response).await?;
            return Ok(response);
        }
        if observed_revision != expected_revision
            || authorization.authorization_generation != requalify.expected_authorization_generation
        {
            return Err(AdminError::RevisionConflict);
        }
        self.authorize_issuance(mutation, &provisioning).await?;
        let status = self.request_qualification(&provisioning).await?;
        let now = self.clock.now_seconds();
        let (phase, qualified) = qualification_outcome(status, &provisioning, now)?;
        if let Some(qualified) = qualified {
            let account = authorization
                .provider_account
                .as_option()
                .ok_or(AdminError::ResourceNotAvailable)?;
            let renewed = qualified
                .provider_account
                .as_option()
                .ok_or(AdminError::ResourceNotAvailable)?;
            if account.subject_kind != renewed.subject_kind
                || !account.fingerprint.is_set()
                || account.fingerprint != renewed.fingerprint
                || !authorization.account_claim_id.is_set()
                || authorization.account_claim_id != qualified.account_claim_id
            {
                return Err(AdminError::Internal(
                    "requalification did not retain the account claim".to_owned(),
                ));
            }
            let complete = UpdateConnection::CompleteReconnect(connections_v1::CompleteReconnect {
                connection_id: connection_id.into(),
                authorization: qualified.into(),
                mcp_protected_resource: Default::default(),
                resource_parent: parent.clone().into(),
            });
            self.store
                .update_connection(complete, expected_revision)
                .await
                .map_err(|error| AdminError::Unavailable(error.to_string()))?;
        }
        let record = receipt(request_id, phase, resource, &parent, now);
        let response = control_v1::ProvisionGrantConnectionResponse { receipt: record.into() };
        self.record(context, &parent, request_id, request, &response).await?;
        Ok(response)
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use crate::admin::{AdminNamespace, AllowAll, InMemoryAdminRequests};
    use crate::connections::{
        ConnectionState, ReserveConnection as ReserveConnectionCommand, UpdateConnection as UpdateConnectionCommand,
    };
    use std::collections::HashMap;
    use std::sync::Mutex;
    use trogon_decider::{Decider as _, Evolve as _};
    use trogonai_proto::connections::catalog::v1alpha1 as catalog_v1;

    struct FixedClock;

    impl Clock for FixedClock {
        fn now_seconds(&self) -> i64 {
            1_000
        }
    }

    #[derive(Default)]
    struct FakeStore {
        releases: Mutex<HashMap<String, (ConnectorRelease, u64)>>,
        apps: Mutex<HashMap<(String, String), (ProviderApp, u64)>>,
        connections: Mutex<HashMap<(String, String), (Connection, u64)>>,
        provisioning: Mutex<HashMap<String, types::ProvisioningRef>>,
    }

    fn project_parent(project: &str) -> types::ProjectResourceParent {
        types::ProjectResourceParent {
            project_id: ProjectId {
                value: project.to_owned(),
            }
            .into(),
        }
    }

    fn app_parent(project: &str) -> types::ProviderAppParent {
        types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Project(Box::new(project_parent(
                project,
            )))),
        }
    }

    fn release() -> ConnectorRelease {
        let definition = catalog_v1::ConnectorDefinition {
            authentication_methods: vec![
                catalog_v1::AuthenticationMethod::ClientCredentials.into(),
                catalog_v1::AuthenticationMethod::UserExchange.into(),
            ],
            oauth: catalog_v1::OAuthProfile {
                endpoints: Some(catalog_v1::o_auth_profile::Endpoints::Declared(Box::new(
                    catalog_v1::OAuthEndpoints {
                        issuer: types::Issuer {
                            value: "https://issuer.example.invalid".to_owned(),
                        }
                        .into(),
                        exchange_url: "https://issuer.example.invalid/token".to_owned(),
                        ..Default::default()
                    },
                ))),
                client_authentication_methods: vec![types::ClientAuthenticationMethod::ClientSecretBasic.into()],
                ..Default::default()
            }
            .into(),
            identity_probe: catalog_v1::IdentityProbe {
                subject_kind: types::ProviderSubjectKind::App.into(),
                ..Default::default()
            }
            .into(),
            client_credentials: catalog_v1::GrantAccessTarget {
                expected_recipient: "https://api.example.invalid".into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        let bytes = definition.encode_to_vec();
        ConnectorRelease {
            release_id: types::ConnectorReleaseId {
                value: "release".to_owned(),
            }
            .into(),
            definition: definition.into(),
            definition_digest: types::Digest {
                algorithm: "sha256".to_owned(),
                value: Sha256::digest(&bytes).to_vec(),
            }
            .into(),
            definition_bytes: bytes,
            standing: catalog_v1::ConnectorReleaseStanding::Published.into(),
            deprecation: Default::default(),
            block_reason: None,
            resource_parent: types::ConnectorReleaseParent {
                connector_id: types::ConnectorId {
                    value: "example".to_owned(),
                }
                .into(),
            }
            .into(),
        }
    }

    fn release_ref(release: &ConnectorRelease) -> types::ConnectorReleaseRef {
        types::ConnectorReleaseRef {
            release_id: release.release_id.clone(),
            definition_digest: release.definition_digest.clone(),
            resource_parent: release.resource_parent.clone(),
        }
    }

    fn update_release_definition(release: &mut ConnectorRelease, definition: catalog_v1::ConnectorDefinition) {
        let bytes = definition.encode_to_vec();
        release.definition_digest = types::Digest {
            algorithm: "sha256".into(),
            value: Sha256::digest(&bytes).to_vec(),
        }
        .into();
        release.definition_bytes = bytes;
        release.definition = definition.into();
    }

    fn app(project: &str, app_id: &str) -> ProviderApp {
        ProviderApp {
            provider_app_id: types::ProviderAppId {
                value: app_id.to_owned(),
            }
            .into(),
            origin: apps_v1::ProviderAppOrigin::CustomerSupplied.into(),
            connector_id: types::ConnectorId {
                value: "example".to_owned(),
            }
            .into(),
            issuer: types::Issuer {
                value: "https://issuer.example.invalid".to_owned(),
            }
            .into(),
            lifecycle: apps_v1::ProviderAppLifecycle::Active.into(),
            kind: apps_v1::ProviderAppKind {
                kind: Some(apps_v1::provider_app_kind::Kind::GrantClient(Box::new(
                    apps_v1::GrantClientApp {
                        client_id: "client".to_owned(),
                        issuer: types::Issuer {
                            value: "https://issuer.example.invalid".to_owned(),
                        }
                        .into(),
                        client_authentication: Some(
                            apps_v1::grant_client_app::ClientAuthentication::ClientSecretBasic(Box::new(
                                trogonai_proto::secrets::v1alpha1::SecretRef {
                                    id: "secret".to_owned(),
                                },
                            )),
                        ),
                        ..Default::default()
                    },
                ))),
            }
            .into(),
            resource_parent: app_parent(project).into(),
            ..Default::default()
        }
    }

    impl OnboardingStore for FakeStore {
        type Error = std::convert::Infallible;

        async fn load_release(
            &self,
            _parent: &types::ConnectorReleaseParent,
            release_id: &str,
        ) -> Result<Option<(ConnectorRelease, u64)>, Self::Error> {
            Ok(self.releases.lock().expect("lock").get(release_id).cloned())
        }

        async fn load_app(
            &self,
            parent: &types::ProviderAppParent,
            app_id: &str,
        ) -> Result<Option<(ProviderApp, u64)>, Self::Error> {
            Ok(self
                .apps
                .lock()
                .expect("lock")
                .get(&(format!("{parent:?}"), app_id.to_owned()))
                .cloned())
        }

        async fn list_apps(
            &self,
            parent: &types::ProviderAppParent,
            _page_size: u32,
            _page_token: Option<&str>,
        ) -> Result<(Vec<resources_v1::ProviderAppResource>, Option<String>), Self::Error> {
            let key = format!("{parent:?}");
            let resources = self
                .apps
                .lock()
                .expect("lock")
                .iter()
                .filter(|((parent, _), _)| parent == &key)
                .map(|(_, (app, revision))| resources_v1::ProviderAppResource {
                    resource: resources_v1::ProviderAppResourceName {
                        resource_parent: app.resource_parent.clone(),
                        provider_app_id: app.provider_app_id.clone(),
                    }
                    .into(),
                    state: app.clone().into(),
                    stream_revision: *revision,
                })
                .collect();
            Ok((resources, None))
        }

        async fn load_connection(
            &self,
            parent: &types::ProjectResourceParent,
            connection_id: &str,
        ) -> Result<Option<(Connection, u64)>, Self::Error> {
            Ok(self
                .connections
                .lock()
                .expect("lock")
                .get(&(format!("{parent:?}"), connection_id.to_owned()))
                .cloned())
        }

        async fn reserve_connection(&self, command: ReserveConnection) -> Result<u64, Self::Error> {
            let parent = command.0.resource_parent.as_option().cloned().unwrap_or_default();
            let id = command
                .0
                .connection_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default();
            let state = ConnectionState::default();
            let event = match ReserveConnectionCommand::decide(&state, &command).expect("decide") {
                trogon_decider::Decision::Events(events) => events.into_iter().next().expect("event"),
                _ => panic!("unexpected act"),
            };
            let state = state.evolve(&event).expect("evolve");
            let connection = state.present().cloned().expect("present");
            self.connections
                .lock()
                .expect("lock")
                .insert((format!("{parent:?}"), id), (connection, 1));
            Ok(1)
        }

        async fn update_connection(
            &self,
            command: UpdateConnection,
            _expected_revision: u64,
        ) -> Result<u64, Self::Error> {
            let (parent, id) = match &command {
                UpdateConnection::Activate(command) => (&command.resource_parent, &command.connection_id),
                UpdateConnection::CompleteReconnect(command) => (&command.resource_parent, &command.connection_id),
                UpdateConnection::ReplaceBindings(command) => (&command.resource_parent, &command.connection_id),
                UpdateConnection::Revoke(command) => (&command.resource_parent, &command.connection_id),
                UpdateConnection::Abort(command) => (&command.resource_parent, &command.connection_id),
            };
            let parent = parent.as_option().cloned().unwrap_or_default();
            let id = id.as_option().map(|id| id.value.clone()).unwrap_or_default();
            let key = (format!("{parent:?}"), id);
            let mut connections = self.connections.lock().expect("lock");
            let (connection, revision) = connections.get_mut(&key).expect("connection");
            let state = ConnectionState(trogonai_proto::connections::connections::state::v1alpha1::State {
                state: Some(
                    trogonai_proto::connections::connections::state::v1alpha1::state::State::Present(Box::new(
                        connection.clone(),
                    )),
                ),
            });
            let event = match UpdateConnectionCommand::decide(&state, &command).expect("decide") {
                trogon_decider::Decision::Events(events) => events.into_iter().next().expect("event"),
                _ => panic!("unexpected act"),
            };
            let state = state.evolve(&event).expect("evolve");
            *connection = state.present().cloned().expect("present");
            *revision += 1;
            Ok(*revision)
        }

        async fn save_provisioning(
            &self,
            provisioning: types::ProvisioningRef,
        ) -> Result<ProvisioningWrite, Self::Error> {
            let id = provisioning
                .operation_id
                .as_option()
                .map(|id| id.value.clone())
                .unwrap_or_default();
            let mut intents = self.provisioning.lock().expect("lock");
            Ok(match intents.entry(id) {
                std::collections::hash_map::Entry::Occupied(existing) => {
                    assert_eq!(existing.get(), &provisioning);
                    ProvisioningWrite::Existing
                }
                std::collections::hash_map::Entry::Vacant(existing) => {
                    existing.insert(provisioning);
                    ProvisioningWrite::Recorded
                }
            })
        }

        async fn load_provisioning(&self, operation_id: &str) -> Result<Option<types::ProvisioningRef>, Self::Error> {
            Ok(self.provisioning.lock().expect("lock").get(operation_id).cloned())
        }
    }

    struct FakeQualification;

    struct UnrelatedQualification;

    #[derive(Default)]
    struct LostQualification {
        calls: std::sync::atomic::AtomicUsize,
    }

    impl QualificationClient for LostQualification {
        type Error = std::io::Error;

        async fn qualify(
            &self,
            _provisioning: types::ProvisioningRef,
        ) -> Result<provisioning_v1::QualificationStatus, Self::Error> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(std::io::Error::from(std::io::ErrorKind::TimedOut))
        }

        async fn get(
            &self,
            provisioning: types::ProvisioningRef,
        ) -> Result<provisioning_v1::GetQualificationResponse, Self::Error> {
            let status = FakeQualification.qualify(provisioning).await.expect("status");
            Ok(provisioning_v1::GetQualificationResponse {
                result: Some(provisioning_v1::get_qualification_response::Result::Status(Box::new(
                    status,
                ))),
            })
        }
    }

    impl QualificationClient for UnrelatedQualification {
        type Error = std::convert::Infallible;

        async fn qualify(
            &self,
            mut provisioning: types::ProvisioningRef,
        ) -> Result<provisioning_v1::QualificationStatus, Self::Error> {
            provisioning.operation_id = types::CredentialOperationId {
                value: "different-operation".into(),
            }
            .into();
            FakeQualification.qualify(provisioning).await
        }

        async fn get(
            &self,
            provisioning: types::ProvisioningRef,
        ) -> Result<provisioning_v1::GetQualificationResponse, Self::Error> {
            FakeQualification.get(provisioning).await
        }
    }

    impl QualificationClient for FakeQualification {
        type Error = std::convert::Infallible;

        async fn qualify(
            &self,
            provisioning: types::ProvisioningRef,
        ) -> Result<provisioning_v1::QualificationStatus, Self::Error> {
            let subject_kind = if owner_is_person(&provisioning.owner).is_some() {
                types::ProviderSubjectKind::User
            } else {
                types::ProviderSubjectKind::App
            };
            let authorization = connections_v1::AuthorizationRecord {
                provider_account: types::ProviderAccount {
                    subject_kind: subject_kind.into(),
                    fingerprint: types::ProviderAccountFingerprint {
                        value: vec![7; 32],
                        generation: 1,
                    }
                    .into(),
                    ..Default::default()
                }
                .into(),
                account_claim_id: types::ProviderAccountClaimId {
                    value: "claim".to_owned(),
                }
                .into(),
                granted_authority: types::GrantedAuthority {
                    scopes: Vec::new(),
                    resource_refs: Vec::new(),
                    evidence: types::ScopeEvidence::ProviderReported.into(),
                }
                .into(),
                bindings: vec![types::CredentialBinding {
                    role: types::CredentialRoleName {
                        value: "access".to_owned(),
                    }
                    .into(),
                    secret_ref: trogonai_proto::secrets::v1alpha1::SecretRef {
                        id: "credential".to_owned(),
                    }
                    .into(),
                    binding_generation: 1,
                    borrowed: false,
                }],
                authorization_generation: provisioning.authorization_generation,
                provisioning: provisioning.clone().into(),
                ..Default::default()
            };
            let qualified = provisioning_v1::QualifiedConnection {
                authorization: authorization.into(),
                registry_epoch: 1,
                registry_revision: 1,
                valid_until: buffa_types::google::protobuf::Timestamp {
                    seconds: 2_000,
                    nanos: 0,
                    ..Default::default()
                }
                .into(),
            };
            Ok(provisioning_v1::QualificationStatus {
                provisioning: provisioning.into(),
                result: Some(provisioning_v1::qualification_status::Result::Qualified(Box::new(
                    qualified,
                ))),
            })
        }

        async fn get(
            &self,
            _provisioning: types::ProvisioningRef,
        ) -> Result<provisioning_v1::GetQualificationResponse, Self::Error> {
            Ok(Default::default())
        }
    }

    fn context(principal: &str) -> AdminContext {
        AdminContext {
            namespace: AdminNamespace::Tenant("tenant".to_owned()),
            principal: principal.to_owned(),
        }
    }

    fn mutation(request_id: &str, expected_revision: Option<u64>) -> control_v1::ControlMutation {
        control_v1::ControlMutation {
            request_id: control_v1::ControlRequestId {
                value: request_id.to_owned(),
            }
            .into(),
            issued_at: buffa_types::google::protobuf::Timestamp {
                seconds: 1_000,
                nanos: 0,
                ..Default::default()
            }
            .into(),
            expected_revision,
        }
    }

    fn create_request(request_id: &str) -> control_v1::ProvisionGrantConnectionRequest {
        let release = release();
        control_v1::ProvisionGrantConnectionRequest {
            mutation: mutation(request_id, None).into(),
            target: Some(control_v1::provision_grant_connection_request::Target::Create(
                Box::new(control_v1::NewGrantConnection {
                    parent: project_parent("project").into(),
                    owner: types::ConnectionOwner {
                        owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
                            project_id: ProjectId {
                                value: "project".to_owned(),
                            }
                            .into(),
                        }))),
                    }
                    .into(),
                    connector_release: release_ref(&release).into(),
                    optional_scopes: Vec::new(),
                    method: Some(control_v1::new_grant_connection::Method::ClientCredentials(
                        Box::default(),
                    )),
                    apps: Default::default(),
                }),
            )),
        }
    }

    fn provisioning(
        store: FakeStore,
        qualification: FakeQualification,
    ) -> GrantProvisioning<FakeStore, FakeQualification, InMemoryAdminRequests> {
        GrantProvisioning::new(store, qualification, InMemoryAdminRequests::new(), AllowAll).with_clock(FixedClock)
    }

    #[tokio::test]
    async fn provisions_and_activates_a_machine_connection() {
        let release = release();
        let store = FakeStore::default();
        store
            .releases
            .lock()
            .expect("lock")
            .insert("release".to_owned(), (release.clone(), 1));
        store.apps.lock().expect("lock").insert(
            (format!("{:?}", app_parent("project")), "app".to_owned()),
            (app("project", "app"), 1),
        );
        let provisioning = provisioning(store, FakeQualification);
        let response = provisioning
            .provision_grant_connection(
                &context("operator"),
                create_request("00000000-0000-4000-8000-000000000001"),
            )
            .await
            .expect("provision");
        let receipt = response.receipt.as_option().expect("receipt");
        assert_eq!(
            receipt.phase.to_i32(),
            control_v1::ControlRequestPhase::Committed as i32
        );
        let connection_id = receipt
            .connection
            .as_option()
            .and_then(|connection| connection.connection_id.as_option())
            .map(|id| id.value.clone())
            .expect("connection id");
        let (connection, revision) = provisioning
            .store
            .load_connection(&project_parent("project"), &connection_id)
            .await
            .expect("load")
            .expect("connection");
        assert_eq!(revision, 2);
        assert_eq!(
            connection.lifecycle.to_i32(),
            connections_v1::ConnectionLifecycle::Active as i32
        );
        assert_eq!(
            connection
                .authorization
                .as_option()
                .map(|authorization| authorization.authorization_generation),
            Some(1)
        );
    }

    #[tokio::test]
    async fn an_explicit_requester_app_cannot_belong_to_another_project() {
        let store = FakeStore::default();
        store
            .releases
            .lock()
            .expect("lock")
            .insert("release".to_owned(), (release(), 1));
        store.apps.lock().expect("lock").insert(
            (format!("{:?}", app_parent("other-project")), "app".to_owned()),
            (app("other-project", "app"), 1),
        );
        let provisioning = provisioning(store, FakeQualification);
        let mut request = create_request("00000000-0000-4000-8000-000000000011");
        let Some(control_v1::provision_grant_connection_request::Target::Create(create)) = request.target.as_mut()
        else {
            panic!("create request");
        };
        create.apps = control_v1::GrantAppSelection {
            requester: types::ProviderAppRef {
                resource_parent: app_parent("other-project").into(),
                provider_app_id: types::ProviderAppId { value: "app".into() }.into(),
            }
            .into(),
            actor: Default::default(),
        }
        .into();
        let error = provisioning
            .provision_grant_connection(&context("operator"), request)
            .await
            .expect_err("foreign app");
        assert_eq!(error, AdminError::ResourceNotAvailable);
        assert!(provisioning.store.connections.lock().expect("lock").is_empty());
    }

    #[tokio::test]
    async fn an_omitted_actor_pin_uses_the_separately_reviewed_actor_release() {
        use catalog_v1::user_exchange_profile::{Protocol, SubjectSource};

        let actor_connector = types::ConnectorId {
            value: "actor-connector".into(),
        };
        let mut actor_release = release();
        actor_release.release_id = types::ConnectorReleaseId {
            value: "actor-release".into(),
        }
        .into();
        actor_release.resource_parent = types::ConnectorReleaseParent {
            connector_id: actor_connector.clone().into(),
        }
        .into();
        let role = types::CredentialRoleName {
            value: "actor-access".into(),
        };
        let mut actor_definition = actor_release.definition.as_option().expect("definition").clone();
        actor_definition
            .credential_roles
            .push(catalog_v1::CredentialRoleDefinition {
                role: role.clone().into(),
                kind: catalog_v1::CredentialRoleKind::OauthTokenSet.into(),
                authentication_method: catalog_v1::AuthenticationMethod::ClientCredentials.into(),
            });
        update_release_definition(&mut actor_release, actor_definition);

        let mut target = release();
        let mut definition = target.definition.as_option().expect("definition").clone();
        definition.client_credentials = Default::default();
        definition.authentication_methods = vec![catalog_v1::AuthenticationMethod::UserExchange.into()];
        definition.identity_probe.as_option_mut().expect("probe").subject_kind =
            types::ProviderSubjectKind::User.into();
        definition.user_exchange = catalog_v1::UserExchangeProfile {
            protocol: Some(Protocol::TokenExchange(Box::new(catalog_v1::Rfc8693Grant {
                actor: catalog_v1::ExchangeActorProfile {
                    source: catalog_v1::ExchangeSourceRole {
                        release: release_ref(&actor_release).into(),
                        role: role.into(),
                    }
                    .into(),
                    assertion: Default::default(),
                }
                .into(),
            }))),
            subject_source: Some(SubjectSource::FederatedUser(Box::default())),
            ..Default::default()
        }
        .into();
        update_release_definition(&mut target, definition);

        let store = FakeStore::default();
        store.releases.lock().expect("lock").extend([
            ("release".to_owned(), (target.clone(), 1)),
            ("actor-release".to_owned(), (actor_release, 1)),
        ]);
        let mut actor_app = app("project", "actor");
        actor_app.connector_id = actor_connector.into();
        store.apps.lock().expect("lock").extend([
            (
                (format!("{:?}", app_parent("project")), "requester".into()),
                (app("project", "requester"), 1),
            ),
            ((format!("{:?}", app_parent("project")), "actor".into()), (actor_app, 1)),
        ]);
        let provisioning = provisioning(store, FakeQualification);
        let id = "00000000-0000-4000-8000-000000000013";
        let mut request = create_request(id);
        let Some(control_v1::provision_grant_connection_request::Target::Create(create)) = request.target.as_mut()
        else {
            panic!("create request");
        };
        create.connector_release = release_ref(&target).into();
        create.owner = types::ConnectionOwner {
            owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
                principal_id: types::PrincipalId {
                    value: "operator".into(),
                }
                .into(),
            }))),
        }
        .into();
        create.method = Some(control_v1::new_grant_connection::Method::FederatedUserExchange(
            Box::default(),
        ));
        let response = provisioning
            .provision_grant_connection(&context("operator"), request)
            .await
            .expect("qualified connection");
        let connection_id = &response.receipt.connection.connection_id.value;
        let (connection, _) = provisioning
            .store
            .load_connection(&project_parent("project"), connection_id)
            .await
            .expect("load")
            .expect("connection");
        assert_eq!(connection.provider_app_ref.provider_app_id.value, "requester");
        let Some(connections_v1::authentication::Method::UserExchange(exchange)) =
            connection.configuration.configuration.authentication.method.as_ref()
        else {
            panic!("user exchange");
        };
        assert_eq!(exchange.actor_app_ref.provider_app_id.value, "actor");
    }

    #[tokio::test]
    async fn qualification_for_another_operation_cannot_activate_the_connection() {
        let store = FakeStore::default();
        store
            .releases
            .lock()
            .expect("lock")
            .insert("release".into(), (release(), 1));
        store.apps.lock().expect("lock").insert(
            (format!("{:?}", app_parent("project")), "app".into()),
            (app("project", "app"), 1),
        );
        let provisioning =
            GrantProvisioning::new(store, UnrelatedQualification, InMemoryAdminRequests::new(), AllowAll)
                .with_clock(FixedClock);
        let id = "00000000-0000-4000-8000-000000000012";
        assert!(
            provisioning
                .provision_grant_connection(&context("operator"), create_request(id))
                .await
                .is_err()
        );
        let parent = project_parent("project");
        let connection_id = request_identity(
            &provisioning.request_key(&context("operator"), &parent, id),
            b"connector.connection.v1",
        );
        let (connection, _) = provisioning
            .store
            .load_connection(&parent, &connection_id)
            .await
            .expect("load")
            .expect("reserved");
        assert_eq!(
            connection.lifecycle.as_known(),
            Some(connections_v1::ConnectionLifecycle::Pending)
        );
    }

    #[tokio::test]
    async fn lost_qualification_reply_recovers_through_status_without_redispatch() {
        let store = FakeStore::default();
        store
            .releases
            .lock()
            .expect("lock")
            .insert("release".into(), (release(), 1));
        store.apps.lock().expect("lock").insert(
            (format!("{:?}", app_parent("project")), "app".into()),
            (app("project", "app"), 1),
        );
        let service = GrantProvisioning::new(
            store,
            LostQualification::default(),
            InMemoryAdminRequests::new(),
            AllowAll,
        )
        .with_clock(FixedClock);
        let request = create_request("00000000-0000-4000-8000-000000000014");
        let first = service
            .provision_grant_connection(&context("operator"), request.clone())
            .await
            .expect("uncertain receipt");
        assert_eq!(
            first.receipt.phase.as_known(),
            Some(control_v1::ControlRequestPhase::OutcomeUnknown)
        );
        let second = service
            .provision_grant_connection(&context("operator"), request)
            .await
            .expect("recover receipt");
        assert_eq!(
            second.receipt.phase.as_known(),
            Some(control_v1::ControlRequestPhase::Committed)
        );
        assert_eq!(first.receipt.connection, second.receipt.connection);
        assert_eq!(service.qualification.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        let lookup = control_v1::GetControlRequestRequest {
            parent: project_parent("project").into(),
            request_id: first.receipt.request_id.clone(),
            action: control_v1::ControlAction::ProvisionGrantConnection.into(),
        };
        let status = service
            .get_control_request(&context("operator"), lookup.clone())
            .await
            .expect("receipt");
        assert_eq!(status.receipt, second.receipt);
        assert_eq!(
            service.get_control_request(&context("other-operator"), lookup).await,
            Err(AdminError::ResourceNotAvailable)
        );
        assert_eq!(service.qualification.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn requalification_retains_owner_and_advances_generation() {
        let release = release();
        let store = FakeStore::default();
        store
            .releases
            .lock()
            .expect("lock")
            .insert("release".to_owned(), (release.clone(), 1));
        store.apps.lock().expect("lock").insert(
            (format!("{:?}", app_parent("project")), "app".to_owned()),
            (app("project", "app"), 1),
        );
        let provisioning = provisioning(store, FakeQualification);
        let created = provisioning
            .provision_grant_connection(
                &context("operator"),
                create_request("00000000-0000-4000-8000-000000000002"),
            )
            .await
            .expect("create");
        let connection = created
            .receipt
            .as_option()
            .and_then(|receipt| receipt.connection.as_option())
            .cloned()
            .expect("connection");
        let request = control_v1::ProvisionGrantConnectionRequest {
            mutation: mutation("00000000-0000-4000-8000-000000000003", Some(2)).into(),
            target: Some(control_v1::provision_grant_connection_request::Target::Requalify(
                Box::new(control_v1::RequalifyGrantConnection {
                    connection: connection.into(),
                    expected_authorization_generation: 1,
                }),
            )),
        };
        let response = provisioning
            .provision_grant_connection(&context("operator"), request)
            .await
            .expect("requalify");
        assert_eq!(
            response.receipt.as_option().map(|receipt| receipt.phase.to_i32()),
            Some(control_v1::ControlRequestPhase::Committed as i32)
        );
        let connection_id = response
            .receipt
            .as_option()
            .and_then(|receipt| receipt.connection.as_option())
            .and_then(|connection| connection.connection_id.as_option())
            .map(|id| id.value.clone())
            .expect("connection id");
        let (connection, _) = provisioning
            .store
            .load_connection(&project_parent("project"), &connection_id)
            .await
            .expect("load")
            .expect("connection");
        assert_eq!(
            connection
                .authorization
                .as_option()
                .map(|authorization| authorization.authorization_generation),
            Some(2)
        );
    }

    #[tokio::test]
    async fn person_owner_must_be_the_authenticated_principal() {
        let release = release();
        let store = FakeStore::default();
        store
            .releases
            .lock()
            .expect("lock")
            .insert("release".to_owned(), (release.clone(), 1));
        store.apps.lock().expect("lock").insert(
            (format!("{:?}", app_parent("project")), "app".to_owned()),
            (app("project", "app"), 1),
        );
        let provisioning = provisioning(store, FakeQualification);
        let mut request = create_request("00000000-0000-4000-8000-000000000004");
        let Some(control_v1::provision_grant_connection_request::Target::Create(create)) = request.target.as_mut()
        else {
            panic!("create target");
        };
        create.owner = types::ConnectionOwner {
            owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
                principal_id: types::PrincipalId {
                    value: "alice".to_owned(),
                }
                .into(),
            }))),
        }
        .into();
        create.method = Some(control_v1::new_grant_connection::Method::FederatedUserExchange(
            Box::default(),
        ));
        let error = provisioning
            .provision_grant_connection(&context("bob"), request)
            .await
            .expect_err("person mismatch");
        assert_eq!(error, AdminError::PermissionDenied);
    }
}
