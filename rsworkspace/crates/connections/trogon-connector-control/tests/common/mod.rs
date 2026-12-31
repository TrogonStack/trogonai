#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used, dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_connector_control::authorization_attempts::{
    AttemptStore, AttemptTransition, AuthorizationAttemptState, BeginAuthorization, BrowserProof, ConsentAction,
    ConsentAuthorizer, ConsentConnection, ConsentContext, ConsentCustody, ConsentError, ConsentRedirect,
    ResolvedReconnect, ResolvedStartConnect,
};
use trogon_connector_control::consent_control::{
    ConsentCatalogSource, ConsentTrustContext, ConsentTrustError, TrustedConsentContext, TrustedConsentResolver,
};
use trogon_connector_control::consent_redirect::{
    ConsentRedirectAuthority, ConsentStateClaims, ConsentStateSigner, PinnedAuthorizationMetadata,
};
use trogon_decider::Decider as _;
use trogon_decider_runtime::CommandId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::authorization_attempts::state::v1alpha1 as state_v1;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_connections_proto::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_connections_proto::catalog::v1alpha1 as catalog_v1;
use trogonai_connections_proto::connections::state::v1alpha1::Connection;
use trogonai_connections_proto::connections::v1alpha1 as connections_v1;
use trogonai_connections_proto::control::v1alpha1 as control_v1;
use trogonai_connections_proto::provider_apps::state::v1alpha1::ProviderApp;
use trogonai_connections_proto::provider_apps::v1alpha1 as apps_v1;
use trogonai_connections_proto::resources::v1alpha1 as resources_v1;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_exchange_proto::v1alpha1 as exchange_v1;

use trogon_connector_control::admin::{AdminContext, AdminNamespace};
pub const TENANT: &str = "tenant";
pub const PRINCIPAL: &str = "person";
pub const PROJECT: &str = "project";
pub const CONNECTION: &str = "connection";
pub const CALLBACK: &str = "https://console.example.invalid/oauth/callback";
pub const ISSUER: &str = "https://issuer.example.invalid";
pub const AUTHORIZE: &str = "https://issuer.example.invalid/authorize";
pub const REQUEST_ID: &str = "00000000-0000-4000-8000-0000000000a1";
pub const RECONNECT_REQUEST_ID: &str = "00000000-0000-4000-8000-0000000000a2";

pub fn parent() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: PROJECT.to_owned(),
        }
        .into(),
    }
}

pub fn release_parent() -> types::ConnectorReleaseParent {
    types::ConnectorReleaseParent {
        connector_id: types::ConnectorId {
            value: "connector".to_owned(),
        }
        .into(),
    }
}

pub fn app_parent() -> types::ProviderAppParent {
    types::ProviderAppParent {
        scope: Some(types::provider_app_parent::Scope::Project(Box::new(parent()))),
    }
}

pub fn owner() -> types::ConnectionOwner {
    types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
            project_id: parent().project_id,
        }))),
    }
}

pub fn scope(value: &str) -> types::ProviderScope {
    types::ProviderScope {
        value: value.to_owned(),
    }
}

pub fn definition() -> catalog_v1::ConnectorDefinition {
    catalog_v1::ConnectorDefinition {
        authentication_methods: vec![
            catalog_v1::AuthenticationMethod::OauthAuthorizationCode.into(),
            catalog_v1::AuthenticationMethod::UserExchange.into(),
        ],
        oauth: catalog_v1::OAuthProfile {
            endpoints: Some(catalog_v1::o_auth_profile::Endpoints::Declared(Box::new(
                catalog_v1::OAuthEndpoints {
                    issuer: types::Issuer {
                        value: ISSUER.to_owned(),
                    }
                    .into(),
                    authorization_url: Some(AUTHORIZE.to_owned()),
                    exchange_url: format!("{ISSUER}/token"),
                    revocation_url: None,
                },
            ))),
            pkce: catalog_v1::PkceRequirement::S256.into(),
            client_authentication_methods: vec![types::ClientAuthenticationMethod::None.into()],
            scope_separator: catalog_v1::ScopeSeparator::Space.into(),
            scope_normalization: catalog_v1::ScopeNormalization::Exact.into(),
            required_scopes: vec![scope("read")],
            optional_scopes: vec![scope("write")],
            scope_omission: catalog_v1::ScopeOmission::GrantEqualsRequest.into(),
            ..Default::default()
        }
        .into(),
        egress_hosts: vec![EgressHost {
            host: "issuer.example.invalid".to_owned(),
            port: 443,
        }],
        ..Default::default()
    }
}

pub fn release() -> ConnectorRelease {
    let definition = definition();
    let definition_bytes = definition.encode_to_vec();
    let definition_digest = types::Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256::digest(&definition_bytes).to_vec(),
    };
    ConnectorRelease {
        release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
        definition: definition.into(),
        definition_digest: definition_digest.into(),
        definition_bytes,
        standing: catalog_v1::ConnectorReleaseStanding::Published.into(),
        resource_parent: release_parent().into(),
        ..Default::default()
    }
}

pub fn release_ref() -> types::ConnectorReleaseRef {
    let release = release();
    types::ConnectorReleaseRef {
        release_id: release.release_id,
        definition_digest: release.definition_digest,
        resource_parent: release.resource_parent,
    }
}

pub fn app() -> ProviderApp {
    ProviderApp {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        origin: apps_v1::ProviderAppOrigin::CustomerSupplied.into(),
        connector_id: types::ConnectorId {
            value: "connector".to_owned(),
        }
        .into(),
        issuer: types::Issuer {
            value: ISSUER.to_owned(),
        }
        .into(),
        lifecycle: apps_v1::ProviderAppLifecycle::Active.into(),
        kind: apps_v1::ProviderAppKind {
            kind: Some(apps_v1::provider_app_kind::Kind::OauthClient(Box::new(
                apps_v1::OAuthClientApp {
                    client_id: "client".to_owned(),
                    client_authentication_method: types::ClientAuthenticationMethod::None.into(),
                    redirect_uris: vec![CALLBACK.to_owned()],
                    issuer: types::Issuer {
                        value: ISSUER.to_owned(),
                    }
                    .into(),
                    ..Default::default()
                },
            ))),
        }
        .into(),
        resource_parent: app_parent().into(),
        ..Default::default()
    }
}

pub fn app_ref() -> types::ProviderAppRef {
    types::ProviderAppRef {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        resource_parent: app_parent().into(),
    }
}

pub fn browser() -> BrowserProof {
    BrowserProof {
        state_nonce_id: attempts_v1::StateNonceId {
            value: "nonce".to_owned(),
        },
        state_signing_version: attempts_v1::StateSigningKeyVersion { value: 3 },
        browser_binding_digest: attempts_v1::BrowserBindingDigest { value: vec![7; 32] },
        initiator_binding: attempts_v1::SessionInitiatorBinding {
            key_version: 1,
            digest: vec![8; 32],
        },
    }
}

pub fn trusted(principal: &str) -> TrustedConsentContext {
    TrustedConsentContext {
        tenant_account_id: TENANT.to_owned(),
        principal_id: principal.to_owned(),
        project: parent(),
        browser: browser(),
    }
}

pub fn admin_context(principal: &str) -> AdminContext {
    AdminContext {
        namespace: AdminNamespace::Tenant(TENANT.to_owned()),
        principal: principal.to_owned(),
    }
}

pub fn start_request(request_id: &str) -> control_v1::StartConnectRequest {
    control_v1::StartConnectRequest {
        parent: parent().into(),
        mutation: control_v1::ControlMutation {
            request_id: control_v1::ControlRequestId {
                value: request_id.to_owned(),
            }
            .into(),
            issued_at: buffa_types::google::protobuf::Timestamp {
                seconds: 1_000,
                ..Default::default()
            }
            .into(),
            expected_revision: None,
        }
        .into(),
        owner: owner().into(),
        target: control_v1::ConnectTarget {
            connector_release: release_ref().into(),
            method: Some(control_v1::connect_target::Method::Oauth(Box::new(
                control_v1::OAuthConnectOptions {
                    optional_scopes: vec![scope("write")],
                },
            ))),
        }
        .into(),
    }
}

pub fn reconnect_request(request_id: &str, revision: u64) -> control_v1::ReconnectRequest {
    control_v1::ReconnectRequest {
        resource: types::ConnectionResourceName {
            resource_parent: parent().into(),
            connection_id: types::ConnectionId {
                value: CONNECTION.to_owned(),
            }
            .into(),
        }
        .into(),
        mutation: control_v1::ControlMutation {
            request_id: control_v1::ControlRequestId {
                value: request_id.to_owned(),
            }
            .into(),
            issued_at: buffa_types::google::protobuf::Timestamp {
                seconds: 1_000,
                ..Default::default()
            }
            .into(),
            expected_revision: Some(revision),
        }
        .into(),
        expected_authorization_generation: 7,
        additional_scopes: Vec::new(),
    }
}

pub fn resolved_start() -> ResolvedStartConnect {
    ResolvedStartConnect {
        owner: owner(),
        release: release_ref(),
        app: app_ref(),
        authority: attempts_v1::RequestedAuthority {
            required_scopes: vec![scope("read")],
            optional_scopes: vec![scope("write")],
        },
        redirect_uri: attempts_v1::RedirectUri {
            value: CALLBACK.to_owned(),
        },
        expected_issuer: types::Issuer {
            value: ISSUER.to_owned(),
        },
        response_issuer_required: false,
        discovery: None,
        resource: None,
        own_grant: None,
        browser: browser(),
    }
}

pub fn configuration_digest() -> types::Digest {
    types::Digest {
        algorithm: "sha256".to_owned(),
        value: vec![9; 32],
    }
}

pub fn connection() -> Connection {
    Connection {
        id: types::ConnectionId {
            value: CONNECTION.to_owned(),
        }
        .into(),
        owner: owner().into(),
        lifecycle: connections_v1::ConnectionLifecycle::Active.into(),
        connector_release_ref: release_ref().into(),
        provider_app_ref: app_ref().into(),
        resource_parent: parent().into(),
        configuration: connections_v1::CommittedConfiguration {
            configuration: connections_v1::ConnectionConfiguration {
                contract_version: "1".to_owned(),
                connector_release_ref: release_ref().into(),
                provider_app_ref: app_ref().into(),
                actor_subject_kind: types::ProviderSubjectKind::User.into(),
                requested_scopes: vec![scope("read"), scope("write")],
                authentication: connections_v1::Authentication {
                    method: Some(connections_v1::authentication::Method::OauthAuthorizationGrant(
                        Box::default(),
                    )),
                }
                .into(),
            }
            .into(),
            configuration_digest: configuration_digest().into(),
            ..Default::default()
        }
        .into(),
        authorization: connections_v1::AuthorizationRecord {
            authorization_generation: 7,
            provider_account: types::ProviderAccount {
                subject_kind: types::ProviderSubjectKind::User.into(),
                fingerprint: types::ProviderAccountFingerprint {
                    value: vec![1; 32],
                    generation: 1,
                }
                .into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
}

pub fn resolved_reconnect() -> ResolvedReconnect {
    ResolvedReconnect {
        consent: resolved_start(),
        configuration_digest: configuration_digest(),
    }
}

#[derive(Clone, Default)]
pub struct MemoryAttempts {
    inner: Arc<Mutex<HashMap<String, (AuthorizationAttemptState, u64)>>>,
}

impl MemoryAttempts {
    pub fn contains(&self, attempt_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(attempt_id)
    }

    pub fn is_empty(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }

    pub fn insert(&self, attempt_id: &str, state: AuthorizationAttemptState, revision: u64) {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(attempt_id.to_owned(), (state, revision));
    }
}

impl AttemptStore for MemoryAttempts {
    type Error = ConsentError;

    async fn load_attempt(
        &self,
        _parent: &types::ProjectResourceParent,
        attempt_id: &str,
    ) -> Result<(AuthorizationAttemptState, Option<u64>), Self::Error> {
        Ok(self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(attempt_id)
            .cloned()
            .map(|(state, revision)| (state, Some(revision)))
            .unwrap_or_default())
    }

    async fn begin_attempt(&self, _command_id: CommandId, command: BeginAuthorization) -> Result<u64, Self::Error> {
        let attempt_id = command
            .0
            .attempt_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        let mut attempts = self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if attempts.contains_key(&attempt_id) {
            return Err(ConsentError::IdempotencyConflict);
        }
        let (state, _) = trogon_decider_testing::evaluate_decision(AuthorizationAttemptState::default(), &command)
            .map_err(|error| ConsentError::Unavailable(error.to_string()))?;
        attempts.insert(attempt_id, (state, 1));
        Ok(1)
    }

    async fn transition_attempt(
        &self,
        _command_id: CommandId,
        command: AttemptTransition,
        expected_revision: u64,
    ) -> Result<u64, Self::Error> {
        let attempt_id = command.stream_id().to_owned();
        let mut attempts = self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let (state, revision) = attempts
            .get(&attempt_id)
            .cloned()
            .ok_or(ConsentError::ResourceNotAvailable)?;
        if revision != expected_revision {
            return Err(ConsentError::RevisionConflict);
        }
        let (state, _) = trogon_decider_testing::evaluate_decision(state, &command)
            .map_err(|error| ConsentError::Unavailable(error.to_string()))?;
        attempts.insert(attempt_id, (state, revision + 1));
        Ok(revision + 1)
    }

    async fn recover_attempt_command(
        &self,
        _parent: &types::ProjectResourceParent,
        _attempt_id: &str,
        _command_id: CommandId,
    ) -> Result<Option<u64>, Self::Error> {
        Ok(None)
    }
}

#[derive(Clone, Default)]
pub struct MemoryConnections {
    inner: Arc<Mutex<HashMap<String, (Connection, u64)>>>,
}

impl MemoryConnections {
    pub fn insert(&self, connection: Connection, revision: u64) {
        let id = connection.id.as_option().map(|id| id.value.clone()).unwrap_or_default();
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id, (connection, revision));
    }

    pub fn get(&self, connection_id: &str) -> Option<(Connection, u64)> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(connection_id)
            .cloned()
    }

    pub fn is_empty(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }
}

impl ConsentConnection for MemoryConnections {
    type Error = ConsentError;

    async fn reserve_connection(
        &self,
        _command_id: CommandId,
        command: connections_v1::ReserveConnection,
    ) -> Result<u64, Self::Error> {
        let id = command
            .connection_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        let mut connections = self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if connections.contains_key(&id) {
            return Err(ConsentError::IdempotencyConflict);
        }
        let connection = Connection {
            id: command.connection_id,
            owner: command.owner,
            lifecycle: connections_v1::ConnectionLifecycle::Pending.into(),
            connector_release_ref: command.connector_release_ref,
            provider_app_ref: command.provider_app_ref,
            resource_parent: command.resource_parent,
            ..Default::default()
        };
        connections.insert(id, (connection, 1));
        Ok(1)
    }

    async fn load_connection(
        &self,
        _parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> Result<Option<(Connection, u64)>, Self::Error> {
        Ok(self.get(connection_id))
    }

    async fn abort_connection(
        &self,
        _command_id: CommandId,
        command: connections_v1::AbortConnection,
        expected_revision: u64,
    ) -> Result<u64, Self::Error> {
        let id = command
            .connection_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        let mut connections = self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let (connection, revision) = connections.get_mut(&id).ok_or(ConsentError::ResourceNotAvailable)?;
        if *revision != expected_revision {
            return Err(ConsentError::RevisionConflict);
        }
        connection.lifecycle = connections_v1::ConnectionLifecycle::Aborted.into();
        *revision += 1;
        Ok(*revision)
    }
}

#[derive(Clone, Default)]
pub struct MemoryStore {
    pub attempts: MemoryAttempts,
    pub connections: MemoryConnections,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl AttemptStore for MemoryStore {
    type Error = ConsentError;

    async fn load_attempt(
        &self,
        parent: &types::ProjectResourceParent,
        attempt_id: &str,
    ) -> Result<(AuthorizationAttemptState, Option<u64>), Self::Error> {
        self.attempts.load_attempt(parent, attempt_id).await
    }

    async fn begin_attempt(&self, command_id: CommandId, command: BeginAuthorization) -> Result<u64, Self::Error> {
        self.attempts.begin_attempt(command_id, command).await
    }

    async fn transition_attempt(
        &self,
        command_id: CommandId,
        command: AttemptTransition,
        expected_revision: u64,
    ) -> Result<u64, Self::Error> {
        self.attempts
            .transition_attempt(command_id, command, expected_revision)
            .await
    }

    async fn recover_attempt_command(
        &self,
        parent: &types::ProjectResourceParent,
        attempt_id: &str,
        command_id: CommandId,
    ) -> Result<Option<u64>, Self::Error> {
        self.attempts
            .recover_attempt_command(parent, attempt_id, command_id)
            .await
    }
}

impl ConsentConnection for MemoryStore {
    type Error = ConsentError;

    async fn reserve_connection(
        &self,
        command_id: CommandId,
        command: connections_v1::ReserveConnection,
    ) -> Result<u64, Self::Error> {
        self.connections.reserve_connection(command_id, command).await
    }

    async fn load_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> Result<Option<(Connection, u64)>, Self::Error> {
        self.connections.load_connection(parent, connection_id).await
    }

    async fn abort_connection(
        &self,
        command_id: CommandId,
        command: connections_v1::AbortConnection,
        expected_revision: u64,
    ) -> Result<u64, Self::Error> {
        self.connections
            .abort_connection(command_id, command, expected_revision)
            .await
    }
}

pub struct AllowAll;

impl ConsentAuthorizer for AllowAll {
    fn authorize(
        &self,
        _context: &ConsentContext,
        _action: ConsentAction,
        _parent: &types::ProjectResourceParent,
        _owner: Option<&types::ConnectionOwner>,
    ) -> Result<(), ConsentError> {
        Ok(())
    }
}

pub struct TestCustody;

impl ConsentCustody for TestCustody {
    type Error = ConsentError;

    async fn open_capsule(
        &self,
        _request: exchange_v1::OpenTransactionCapsuleRequest,
    ) -> Result<exchange_v1::TransactionCapsule, Self::Error> {
        Ok(exchange_v1::TransactionCapsule {
            capsule_ref: SecretRef { id: "a".repeat(43) }.into(),
            code_challenge: "c".repeat(43),
            code_challenge_method: "S256".to_owned(),
        })
    }
}

pub struct TestRedirect;

impl ConsentRedirect for TestRedirect {
    type Error = ConsentError;

    async fn redirect(
        &self,
        attempt: &state_v1::AuthorizationAttempt,
        capsule: &exchange_v1::TransactionCapsule,
    ) -> Result<control_v1::BrowserAuthorizationRedirect, Self::Error> {
        Ok(control_v1::BrowserAuthorizationRedirect {
            authorization_url: format!(
                "{AUTHORIZE}?code_challenge={}&code_challenge_method={}",
                capsule.code_challenge, capsule.code_challenge_method
            ),
            expires_at: attempt.expires_at.clone(),
        })
    }
}

pub struct TestSigner;

impl ConsentStateSigner for TestSigner {
    type Error = ConsentError;

    async fn sign_state(&self, claims: ConsentStateClaims) -> Result<String, Self::Error> {
        Ok(format!(
            "state.{}.{}.{}",
            claims.attempt_id.value, claims.nonce_id.value, claims.signing_key_version.value
        ))
    }
}

#[derive(Clone, Default)]
pub struct FixtureCatalog {
    releases: Arc<Mutex<HashMap<String, ConnectorRelease>>>,
    apps: Arc<Mutex<HashMap<String, ProviderApp>>>,
}

impl FixtureCatalog {
    pub fn with_release_app() -> Self {
        let catalog = Self::default();
        catalog
            .releases
            .lock()
            .unwrap()
            .insert("connector/v1".to_owned(), release());
        catalog.apps.lock().unwrap().insert("project/app".to_owned(), app());
        catalog
    }

    fn release_key(parent: &types::ConnectorReleaseParent, id: &str) -> String {
        let connector = parent
            .connector_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        format!("{connector}/{id}")
    }

    fn app_key(parent: &types::ProviderAppParent, id: &str) -> String {
        let scope = match parent.scope.as_ref() {
            Some(types::provider_app_parent::Scope::Project(_)) => "project",
            Some(types::provider_app_parent::Scope::Platform(_)) => "platform",
            None => "unknown",
        };
        format!("{scope}/{id}")
    }
}

#[async_trait]
impl ConsentCatalogSource for FixtureCatalog {
    type Error = ConsentError;

    async fn load_release(
        &self,
        parent: &types::ConnectorReleaseParent,
        release_id: &str,
    ) -> Result<Option<(ConnectorRelease, u64)>, Self::Error> {
        Ok(self
            .releases
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&Self::release_key(parent, release_id))
            .cloned()
            .map(|release| (release, 1)))
    }

    async fn load_app(
        &self,
        parent: &types::ProviderAppParent,
        app_id: &str,
    ) -> Result<Option<(ProviderApp, u64)>, Self::Error> {
        Ok(self
            .apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&Self::app_key(parent, app_id))
            .cloned()
            .map(|app| (app, 1)))
    }

    async fn list_apps(
        &self,
        parent: &types::ProviderAppParent,
        _page_size: u32,
        _page_token: Option<&str>,
    ) -> Result<(Vec<resources_v1::ProviderAppResource>, Option<String>), Self::Error> {
        let key = Self::app_key(parent, "");
        let scope = key.trim_end_matches('/');
        let apps = self
            .apps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|(key, _)| key.starts_with(&format!("{scope}/")))
            .map(|(_, app)| resources_v1::ProviderAppResource {
                resource: resources_v1::ProviderAppResourceName {
                    resource_parent: parent.clone().into(),
                    provider_app_id: app.provider_app_id.clone(),
                }
                .into(),
                state: app.clone().into(),
                stream_revision: 1,
            })
            .collect();
        Ok((apps, None))
    }
}

impl ConsentRedirectAuthority for FixtureCatalog {
    type Error = ConsentError;

    async fn load_release(
        &self,
        parent: &types::ConnectorReleaseParent,
        release_id: &str,
    ) -> Result<Option<(ConnectorRelease, u64)>, Self::Error> {
        ConsentCatalogSource::load_release(self, parent, release_id).await
    }

    async fn load_app(
        &self,
        parent: &types::ProviderAppParent,
        app_id: &str,
    ) -> Result<Option<(ProviderApp, u64)>, Self::Error> {
        ConsentCatalogSource::load_app(self, parent, app_id).await
    }
}

pub struct FixtureTrust {
    pub context: TrustedConsentContext,
}

#[async_trait]
impl ConsentTrustContext for FixtureTrust {
    async fn establish(
        &self,
        _context: &AdminContext,
        _requested_project: &types::ProjectResourceParent,
    ) -> Result<TrustedConsentContext, ConsentTrustError> {
        Ok(self.context.clone())
    }
}

pub fn metadata() -> PinnedAuthorizationMetadata {
    PinnedAuthorizationMetadata::new("prod", [(app_ref(), CALLBACK.to_owned())]).expect("metadata")
}

pub fn resolver(
    catalog: FixtureCatalog,
    connections: MemoryStore,
    trust: FixtureTrust,
) -> TrustedConsentResolver<FixtureCatalog, MemoryStore, FixtureTrust, PinnedAuthorizationMetadata> {
    TrustedConsentResolver::new(catalog, connections, trust, metadata())
}

pub fn stable_id(key: &trogon_connector_control::authorization_attempts::ConsentMutationKey, domain: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(domain);
    digest.update((key.storage_key().len() as u64).to_be_bytes());
    digest.update(key.storage_key().as_bytes());
    hex::encode(digest.finalize())
}

pub fn reconnect_slot_key(
    context: &ConsentContext,
) -> trogon_connector_control::authorization_attempts::ConsentMutationKey {
    trogon_connector_control::authorization_attempts::ConsentMutationKey {
        tenant: context.tenant.clone(),
        principal: String::new(),
        action: ConsentAction::Reconnect,
        parent: PROJECT.to_owned(),
        request_id: CONNECTION.to_owned(),
    }
}

pub fn mutation_key(
    context: &ConsentContext,
    action: ConsentAction,
    request_id: &str,
) -> trogon_connector_control::authorization_attempts::ConsentMutationKey {
    trogon_connector_control::authorization_attempts::ConsentMutationKey::new(context, action, &parent(), request_id)
}
