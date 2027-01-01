use std::convert::Infallible;
use std::sync::{Arc, Mutex, PoisonError};

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use sha2::Sha256;
use trogon_credential_domain::{CredentialOwnerId, CredentialVersion};
use trogon_secret_store::{TokenSetId, TokenSetLocator, TokenSetRef};
use trogon_std::{NowV7, SecretString};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, CanonicalResourceUri, ClientAuthenticationMethod, ConnectionId, ConnectionOwner, ConnectionRef,
    ConnectorId, ConnectorReleaseId, ConnectorReleaseParent, ConnectorReleaseRef, CredentialBinding,
    CredentialOperationId, CredentialRoleName, Digest, DiscoverySnapshot, GrantedAuthority, Issuer,
    McpSpecificationRevision, ProjectResourceParent, ProviderAppId, ProviderAppParent, ProviderAppRef, ProviderScope,
    ProviderSubjectKind, ScopeEvidence, provider_app_parent,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::catalog::v1alpha1::{
    AuthenticationMethod, ConnectorDefinition, ConnectorReleaseStanding, CredentialRoleDefinition, CredentialRoleKind,
    OAuthEndpoints, OAuthFixedParameter, OAuthProfile, OAuthRequestParameters, PkceRequirement, RefreshBehaviour,
    ScopeNormalization, ScopeOmission, ScopeSeparator, o_auth_profile,
};
use trogonai_connections_proto::connections::v1alpha1::{
    Authentication, AuthorizationRecord, ConnectionConfiguration, ConnectionLifecycle, McpOAuthAuthorization,
    authentication,
};
use trogonai_connections_proto::provider_apps::state::v1alpha1::ProviderApp;
use trogonai_connections_proto::provider_apps::v1alpha1::{
    AuthorizationServerDiscovery, ClientIdMetadataDocumentApp, OAuthClientApp, ProviderAppKind, ProviderAppLifecycle,
    ProviderAppOrigin, provider_app_kind,
};
use trogonai_credential_broker_proto::custody::v1alpha1::CustodyOperationRef;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionEvidence, AcquisitionMethod, AcquisitionPurpose, AcquisitionRecipient, AcquisitionRef, StoredOAuthGrant,
    acquisition_method, acquisition_purpose,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::{CredentialKind, CredentialLifecycle, CredentialPurpose};
use uuid::Uuid;

use crate::broker::admission::{AdmissionError, AppObservation, ConnectionObservation, ReleaseObservation};
use crate::broker::ports::CustodyMaterialRequest;
use crate::broker_material::{
    AuthoritativeCredential, CredentialLifecycleView, RefreshTokenOmission, TokenSetSealBinding,
};
use crate::provider_grants::ClientAuthentication;

use super::*;

const ISSUER: &str = "https://issuer.example.invalid";
const TOKEN_ENDPOINT: &str = "https://issuer.example.invalid/token";

fn secret_ref() -> SecretRef {
    SecretRef { id: "a".repeat(43) }
}

fn client_secret_ref() -> SecretRef {
    SecretRef { id: "b".repeat(43) }
}

fn tenant() -> NodeId {
    NodeId {
        value: "tenant-node".to_owned(),
    }
}

fn correlation() -> AuditCorrelationId {
    AuditCorrelationId {
        value: "audit-1".to_owned(),
    }
}

fn role() -> CredentialRoleName {
    CredentialRoleName {
        value: "access".to_owned(),
    }
}

fn project_parent() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: "project".to_owned(),
        }),
    }
}

fn app_parent() -> ProviderAppParent {
    ProviderAppParent {
        scope: Some(provider_app_parent::Scope::Project(Box::new(project_parent()))),
    }
}

fn app_ref() -> ProviderAppRef {
    ProviderAppRef {
        provider_app_id: MessageField::some(ProviderAppId {
            value: "app".to_owned(),
        }),
        resource_parent: MessageField::some(app_parent()),
    }
}

fn release_ref() -> ConnectorReleaseRef {
    ConnectorReleaseRef {
        release_id: MessageField::some(ConnectorReleaseId { value: "v1".to_owned() }),
        definition_digest: MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: vec![1; 32],
        }),
        resource_parent: MessageField::some(ConnectorReleaseParent {
            connector_id: MessageField::some(ConnectorId {
                value: "linear".to_owned(),
            }),
        }),
    }
}

fn connection_ref() -> ConnectionRef {
    ConnectionRef {
        connection_id: MessageField::some(ConnectionId {
            value: "conn".to_owned(),
        }),
        configuration_digest: MessageField::some(Digest::default()),
        connector_release_ref: MessageField::some(release_ref()),
        resource_parent: MessageField::some(project_parent()),
    }
}

fn binding() -> CredentialBinding {
    CredentialBinding {
        role: MessageField::some(role()),
        secret_ref: MessageField::some(secret_ref()),
        binding_generation: 1,
        borrowed: false,
    }
}

fn granted_authority() -> GrantedAuthority {
    GrantedAuthority {
        scopes: vec![ProviderScope {
            value: "read".to_owned(),
        }],
        resource_refs: Vec::new(),
        evidence: ScopeEvidence::ProviderReported.into(),
    }
}

fn seal_binding(generation: u64) -> TokenSetSealBinding {
    TokenSetSealBinding {
        tenant_id: tenant(),
        secret_ref: secret_ref(),
        purpose: CredentialPurpose::Live,
        bundle_generation: generation,
    }
}

fn store_ref(version: u64) -> TokenSetRef {
    TokenSetRef::new(
        TokenSetLocator::live(
            CredentialOwnerId::new("project").expect("owner"),
            TokenSetId::new(secret_ref().id).expect("token-set id"),
        ),
        CredentialVersion::new(version).expect("version"),
    )
}

fn selected() -> SelectedCredential {
    SelectedCredential {
        secret_ref: secret_ref(),
        store_ref: store_ref(3),
        binding: binding(),
        lifecycle: CredentialLifecycleView::Active,
        bundle_generation: 1,
        last_fence: 1,
        unsettled_refresh: false,
        seal_binding: seal_binding(1),
    }
}

fn acceptance() -> AcquisitionEvidence {
    AcquisitionEvidence {
        connection_ref: MessageField::some(connection_ref()),
        credential_role: MessageField::some(role()),
        recipient: MessageField::some(AcquisitionRecipient::default()),
        request_digest: MessageField::some(Digest::default()),
        authorization_generation: 1,
        correlation_id: MessageField::some(correlation()),
        purpose: MessageField::some(AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        }),
        method: MessageField::some(AcquisitionMethod {
            method: Some(acquisition_method::Method::StoredOauth(Box::new(StoredOAuthGrant {
                provider_app_ref: MessageField::some(app_ref()),
            }))),
        }),
        ..Default::default()
    }
}

fn request() -> CustodyMaterialRequest {
    CustodyMaterialRequest {
        operation: CustodyOperationRef {
            acquisition_ref: MessageField::some(AcquisitionRef {
                tenant_id: MessageField::some(tenant()),
                resource_parent: MessageField::default(),
                acquisition_id: MessageField::default(),
            }),
            credential_operation_id: MessageField::some(CredentialOperationId {
                value: "custody-op".to_owned(),
            }),
        },
        acceptance: acceptance(),
        credential_generation: 1,
        correlation_id: correlation(),
    }
}

fn oauth() -> OAuthProfile {
    OAuthProfile {
        endpoints: Some(o_auth_profile::Endpoints::Declared(Box::new(OAuthEndpoints {
            issuer: MessageField::some(Issuer {
                value: ISSUER.to_owned(),
            }),
            exchange_url: TOKEN_ENDPOINT.to_owned(),
            ..Default::default()
        }))),
        pkce: PkceRequirement::S256.into(),
        client_authentication_methods: vec![ClientAuthenticationMethod::ClientSecretBasic.into()],
        scope_separator: ScopeSeparator::Space.into(),
        scope_normalization: ScopeNormalization::Exact.into(),
        scope_omission: ScopeOmission::GrantEqualsRequest.into(),
        request_parameters: MessageField::some(OAuthRequestParameters {
            refresh: vec![OAuthFixedParameter {
                key: "audience".to_owned(),
                value: "api".to_owned(),
            }],
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn definition() -> ConnectorDefinition {
    ConnectorDefinition {
        authentication_methods: vec![AuthenticationMethod::OauthAuthorizationCode.into()],
        oauth: MessageField::some(oauth()),
        credential_roles: vec![CredentialRoleDefinition {
            role: MessageField::some(role()),
            kind: CredentialRoleKind::OauthTokenSet.into(),
            authentication_method: AuthenticationMethod::OauthAuthorizationCode.into(),
        }],
        egress_hosts: vec![EgressHost {
            host: "issuer.example.invalid".to_owned(),
            port: 443,
        }],
        ..Default::default()
    }
}

fn oauth_client_app(method: ClientAuthenticationMethod, client_secret: Option<SecretRef>) -> ProviderAppKind {
    ProviderAppKind {
        kind: Some(provider_app_kind::Kind::OauthClient(Box::new(OAuthClientApp {
            client_id: "client".to_owned(),
            client_authentication_method: method.into(),
            client_secret: client_secret.map(MessageField::some).unwrap_or_default(),
            issuer: MessageField::some(Issuer {
                value: ISSUER.to_owned(),
            }),
            ..Default::default()
        }))),
    }
}

fn app_facts() -> RefreshAppFacts {
    RefreshAppFacts {
        app_ref: app_ref(),
        lifecycle: ProviderAppLifecycle::Active,
        issuer: Issuer {
            value: ISSUER.to_owned(),
        },
        kind: Some(oauth_client_app(
            ClientAuthenticationMethod::ClientSecretBasic,
            Some(client_secret_ref()),
        )),
        discovery: None,
        stream_revision: 1,
    }
}

fn connection() -> ConnectionObservation {
    ConnectionObservation {
        connection_ref: connection_ref(),
        configuration_digest: Digest::default(),
        configuration: ConnectionConfiguration {
            contract_version: "1".to_owned(),
            connector_release_ref: MessageField::some(release_ref()),
            provider_app_ref: MessageField::some(app_ref()),
            actor_subject_kind: ProviderSubjectKind::App.into(),
            requested_scopes: Vec::new(),
            authentication: MessageField::some(Authentication {
                method: Some(authentication::Method::OauthAuthorizationGrant(Box::default())),
            }),
        },
        authorization: AuthorizationRecord {
            granted_authority: MessageField::some(granted_authority()),
            bindings: vec![binding()],
            authorization_generation: 1,
            ..Default::default()
        },
        owner: ConnectionOwner::default(),
        provider_app_ref: Some(app_ref()),
        lifecycle: ConnectionLifecycle::Active,
        mcp_endpoint_origins: Vec::new(),
        acknowledged_egress_hosts: Vec::new(),
        stream_revision: 1,
    }
}

fn release() -> ReleaseObservation {
    ReleaseObservation {
        release_ref: release_ref(),
        standing: ConnectorReleaseStanding::Published,
        definition: definition(),
        stream_revision: 1,
    }
}

fn token_credential() -> AuthoritativeCredential {
    AuthoritativeCredential {
        secret_ref: secret_ref(),
        kind: CredentialKind::OauthTokenSet,
        purpose: CredentialPurpose::Live,
        lifecycle: CredentialLifecycle::Active,
        current_version: SecretVersionRef {
            secret: MessageField::some(secret_ref()),
            version: 3,
        },
        bundle_generation: 1,
        last_fence: 1,
        unsettled_refresh: None,
    }
}

fn client_credential() -> AuthoritativeCredential {
    AuthoritativeCredential {
        secret_ref: client_secret_ref(),
        kind: CredentialKind::ClientSecret,
        purpose: CredentialPurpose::Live,
        lifecycle: CredentialLifecycle::Active,
        current_version: SecretVersionRef {
            secret: MessageField::some(client_secret_ref()),
            version: 1,
        },
        bundle_generation: 0,
        last_fence: 0,
        unsettled_refresh: None,
    }
}

#[derive(Clone)]
struct FakeConnections {
    connection: Result<ConnectionObservation, AdmissionError>,
    release: Result<ReleaseObservation, AdmissionError>,
}

impl ConnectionHistory for FakeConnections {
    async fn connection(&self, _reference: &ConnectionRef) -> Result<ConnectionObservation, AdmissionError> {
        self.connection.clone()
    }

    async fn release(&self, _reference: &ConnectorReleaseRef) -> Result<ReleaseObservation, AdmissionError> {
        self.release.clone()
    }

    async fn app(&self, _reference: &ProviderAppRef) -> Result<AppObservation, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

#[derive(Clone)]
struct FakeApps {
    result: Result<RefreshAppFacts, RefreshProfileError>,
}

impl RefreshAppSource for FakeApps {
    async fn app(&self, _reference: &ProviderAppRef) -> Result<RefreshAppFacts, RefreshProfileError> {
        self.result.clone()
    }
}

#[derive(Clone, Default)]
struct FakeCredentials {
    credentials: Arc<Mutex<Vec<(SecretRef, AuthoritativeCredential)>>>,
}

impl FakeCredentials {
    fn with(self, credential: AuthoritativeCredential) -> Self {
        self.credentials
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((credential.secret_ref.clone(), credential));
        self
    }
}

impl AuthoritativeCredentialHistory for FakeCredentials {
    type Error = Infallible;

    async fn load(&self, secret_ref: &SecretRef) -> Result<Option<AuthoritativeCredential>, Self::Error> {
        Ok(self
            .credentials
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(candidate, _)| candidate == secret_ref)
            .map(|(_, credential)| credential.clone()))
    }
}

#[derive(Clone, Default)]
struct FakeClientAuth {
    result: Arc<Mutex<Option<Result<ClientAuthentication, RefreshProfileError>>>>,
    calls: Arc<Mutex<usize>>,
}

impl FakeClientAuth {
    fn returning(result: Result<ClientAuthentication, RefreshProfileError>) -> Self {
        Self {
            result: Arc::new(Mutex::new(Some(result))),
            calls: Arc::new(Mutex::new(0)),
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ClientAuthenticationSource for FakeClientAuth {
    async fn authenticate(
        &self,
        _request: &ClientAuthenticationRequest,
    ) -> Result<ClientAuthentication, RefreshProfileError> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.result
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or(Err(RefreshProfileError::Unavailable))
    }
}

#[derive(Clone)]
struct FakeDiscovered {
    result: Result<DiscoveredOAuthEndpoints, RefreshProfileError>,
    calls: Arc<Mutex<usize>>,
}

impl FakeDiscovered {
    fn new(result: Result<DiscoveredOAuthEndpoints, RefreshProfileError>) -> Self {
        Self {
            result,
            calls: Arc::new(Mutex::new(0)),
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl DiscoveredOAuthEndpointSource for FakeDiscovered {
    async fn endpoints(&self, _app: &RefreshAppFacts) -> Result<DiscoveredOAuthEndpoints, RefreshProfileError> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.result.clone()
    }
}

#[derive(Clone)]
struct FixedIds(Uuid);

impl NowV7 for FixedIds {
    fn now_v7(&self) -> Uuid {
        self.0
    }
}

fn connections() -> FakeConnections {
    FakeConnections {
        connection: Ok(connection()),
        release: Ok(release()),
    }
}

fn apps() -> FakeApps {
    FakeApps {
        result: Ok(app_facts()),
    }
}

fn credentials() -> FakeCredentials {
    FakeCredentials::default()
        .with(token_credential())
        .with(client_credential())
}

fn client_auth() -> FakeClientAuth {
    FakeClientAuth::returning(Ok(ClientAuthentication::ClientSecretBasic {
        client_id: "client".to_owned(),
        client_secret: SecretString::new("secret").expect("secret"),
    }))
}

fn grant_client_auth() -> FakeClientAuth {
    FakeClientAuth::returning(Ok(ClientAuthentication::ClientSecretBasic {
        client_id: "machine".to_owned(),
        client_secret: SecretString::new("secret").expect("secret"),
    }))
}

fn discovered() -> FakeDiscovered {
    FakeDiscovered::new(Err(RefreshProfileError::Unavailable))
}

async fn resolve_with(
    connections: FakeConnections,
    apps: FakeApps,
    credentials: FakeCredentials,
    client_auth: FakeClientAuth,
    discovered: FakeDiscovered,
) -> Result<RefreshProfile, RefreshProfileError> {
    AuthoritativeRefreshProfile::with_operation_ids(
        connections,
        apps,
        credentials,
        client_auth,
        discovered,
        FixedIds(Uuid::from_u128(0x1234)),
    )
    .profile(&request(), &selected())
    .await
}

async fn resolve() -> Result<RefreshProfile, RefreshProfileError> {
    resolve_with(connections(), apps(), credentials(), client_auth(), discovered()).await
}

#[tokio::test]
async fn resolves_a_declared_refresh_profile_from_authoritative_facts() {
    let profile = resolve().await.expect("profile");

    assert_eq!(
        profile.operation_id.value,
        format!("refresh-custody-op-{}", Uuid::from_u128(0x1234))
    );
    assert_eq!(profile.fence, 2);
    assert_eq!(profile.token_endpoint.as_url().as_str(), TOKEN_ENDPOINT);
    assert!(matches!(
        profile.client_authentication,
        ClientAuthentication::ClientSecretBasic { .. }
    ));
    assert_eq!(profile.scope, None);
    assert_eq!(profile.resource, None);
    assert_eq!(
        profile.fixed_parameters,
        vec![("audience".to_owned(), "api".to_owned())]
    );
    assert_eq!(profile.granted_authority, granted_authority());
    assert_eq!(profile.issuer, ISSUER);
    assert_eq!(profile.store_ref, selected().store_ref);
    assert_eq!(profile.seal_binding, selected().seal_binding);
    assert_eq!(profile.refresh_token_omission, RefreshTokenOmission::Consumed);
}

fn discovered_digest() -> Digest {
    Digest {
        algorithm: "sha256".to_owned(),
        value: vec![7; 32],
    }
}

fn discovered_app() -> RefreshAppFacts {
    let digest = discovered_digest();
    let mut app = app_facts();
    app.discovery = Some(AuthorizationServerDiscovery {
        snapshot: MessageField::some(DiscoverySnapshot {
            metadata: vec![1, 2, 3],
            digest: MessageField::some(digest.clone()),
            fetched_at: MessageField::some(Timestamp::default()),
            specification_revision: MessageField::some(McpSpecificationRevision {
                value: "2026-07-28".to_owned(),
            }),
            issuer: MessageField::some(Issuer {
                value: ISSUER.to_owned(),
            }),
        }),
        endpoint_origins: vec![EgressHost {
            host: "issuer.example.invalid".to_owned(),
            port: 443,
        }],
    });
    app.kind = Some(ProviderAppKind {
        kind: Some(provider_app_kind::Kind::OauthClient(Box::new(OAuthClientApp {
            client_id: "client".to_owned(),
            client_authentication_method: ClientAuthenticationMethod::ClientSecretBasic.into(),
            client_secret: MessageField::some(client_secret_ref()),
            issuer: MessageField::some(Issuer {
                value: ISSUER.to_owned(),
            }),
            discovery_snapshot_digest: MessageField::some(digest),
            ..Default::default()
        }))),
    });
    app
}

fn discovered_release() -> ReleaseObservation {
    let mut release = release();
    let mut oauth = oauth();
    oauth.endpoints = Some(o_auth_profile::Endpoints::Discovered(Box::default()));
    release.definition.oauth = MessageField::some(oauth);
    release
}

#[tokio::test]
async fn keep_current_requires_declared_endpoints() {
    let discovered_source = discovered();
    for (mut release, declared) in [(release(), true), (discovered_release(), false)] {
        release.definition.oauth.as_option_mut().expect("OAuth profile").refresh =
            MessageField::some(RefreshBehaviour {
                omission_semantics: RefreshOmissionSemantics::KeepCurrent.into(),
                ..Default::default()
            });
        let result = resolve_with(
            FakeConnections {
                connection: Ok(connection()),
                release: Ok(release),
            },
            apps(),
            credentials(),
            client_auth(),
            discovered_source.clone(),
        )
        .await;
        if declared {
            assert_eq!(
                result.expect("declared profile").refresh_token_omission,
                RefreshTokenOmission::KeepCurrent
            );
        } else {
            assert_eq!(
                result.expect_err("discovered keep-current"),
                RefreshProfileError::Invalid
            );
        }
    }
    assert_eq!(discovered_source.calls(), 0);
}

#[tokio::test]
async fn resolves_discovered_endpoints_through_the_typed_seam() {
    let discovered = FakeDiscovered::new(Ok(DiscoveredOAuthEndpoints {
        issuer: ISSUER.to_owned(),
        token_endpoint: TOKEN_ENDPOINT.to_owned(),
    }));

    let profile = resolve_with(
        FakeConnections {
            connection: Ok(connection()),
            release: Ok(discovered_release()),
        },
        FakeApps {
            result: Ok(discovered_app()),
        },
        credentials(),
        client_auth(),
        discovered.clone(),
    )
    .await
    .expect("profile");

    assert_eq!(profile.token_endpoint.as_url().as_str(), TOKEN_ENDPOINT);
    assert_eq!(discovered.calls(), 1);
}

#[tokio::test]
async fn rejects_a_discovered_endpoint_outside_the_pinned_origins() {
    let discovered = FakeDiscovered::new(Ok(DiscoveredOAuthEndpoints {
        issuer: ISSUER.to_owned(),
        token_endpoint: "https://evil.example.invalid/token".to_owned(),
    }));

    let error = resolve_with(
        FakeConnections {
            connection: Ok(connection()),
            release: Ok(discovered_release()),
        },
        FakeApps {
            result: Ok(discovered_app()),
        },
        credentials(),
        client_auth(),
        discovered,
    )
    .await
    .expect_err("origin");

    assert_eq!(error, RefreshProfileError::Invalid);
}

#[tokio::test]
async fn an_mcp_profile_carries_its_resource_and_discovered_endpoint() {
    let mut mcp_connection = connection();
    mcp_connection.configuration.authentication = MessageField::some(Authentication {
        method: Some(authentication::Method::McpOauth(Box::new(McpOAuthAuthorization {
            resource_uri: MessageField::some(CanonicalResourceUri {
                value: "https://mcp.example.invalid".to_owned(),
            }),
            issuer: MessageField::some(Issuer {
                value: ISSUER.to_owned(),
            }),
        }))),
    });
    let mut release = discovered_release();
    release.definition.authentication_methods = vec![AuthenticationMethod::McpOauth.into()];
    release.definition.credential_roles = vec![CredentialRoleDefinition {
        role: MessageField::some(role()),
        kind: CredentialRoleKind::OauthTokenSet.into(),
        authentication_method: AuthenticationMethod::McpOauth.into(),
    }];
    let discovered = FakeDiscovered::new(Ok(DiscoveredOAuthEndpoints {
        issuer: ISSUER.to_owned(),
        token_endpoint: TOKEN_ENDPOINT.to_owned(),
    }));

    let profile = resolve_with(
        FakeConnections {
            connection: Ok(mcp_connection),
            release: Ok(release),
        },
        FakeApps {
            result: Ok(discovered_app()),
        },
        credentials(),
        client_auth(),
        discovered,
    )
    .await
    .expect("profile");

    assert_eq!(profile.resource.as_deref(), Some("https://mcp.example.invalid"));
    assert_eq!(profile.token_endpoint.as_url().as_str(), TOKEN_ENDPOINT);
}

#[tokio::test]
async fn rejects_a_selected_credential_that_changed_after_selection() {
    let mut stale = token_credential();
    stale.bundle_generation = 2;

    let error = resolve_with(
        connections(),
        apps(),
        FakeCredentials::default().with(stale).with(client_credential()),
        client_auth(),
        discovered(),
    )
    .await
    .expect_err("stale");

    assert_eq!(error, RefreshProfileError::Unavailable);
}

#[tokio::test]
async fn rejects_non_active_connection_release_and_app() {
    let mut degraded = connection();
    degraded.lifecycle = ConnectionLifecycle::Degraded;
    let error = resolve_with(
        FakeConnections {
            connection: Ok(degraded),
            release: Ok(release()),
        },
        apps(),
        credentials(),
        client_auth(),
        discovered(),
    )
    .await
    .expect_err("connection");
    assert_eq!(error, RefreshProfileError::Denied);

    let mut release = release();
    release.standing = ConnectorReleaseStanding::Blocked;
    let error = resolve_with(
        FakeConnections {
            connection: Ok(connection()),
            release: Ok(release),
        },
        apps(),
        credentials(),
        client_auth(),
        discovered(),
    )
    .await
    .expect_err("release");
    assert_eq!(error, RefreshProfileError::Denied);

    let mut app = app_facts();
    app.lifecycle = ProviderAppLifecycle::Disabled;
    let error = resolve_with(
        connections(),
        FakeApps { result: Ok(app) },
        credentials(),
        client_auth(),
        discovered(),
    )
    .await
    .expect_err("app");
    assert_eq!(error, RefreshProfileError::Denied);
}

#[tokio::test]
async fn rejects_an_app_whose_kind_issuer_or_discovery_digest_disagrees() {
    let mut app = app_facts();
    app.issuer = Issuer {
        value: "https://other.example.invalid".to_owned(),
    };
    let error = resolve_with(
        connections(),
        FakeApps { result: Ok(app) },
        credentials(),
        client_auth(),
        discovered(),
    )
    .await
    .expect_err("issuer");
    assert_eq!(error, RefreshProfileError::Invalid);

    let mut app = discovered_app();
    if let Some(provider_app_kind::Kind::OauthClient(client)) = app.kind.as_mut().and_then(|kind| kind.kind.as_mut()) {
        client.discovery_snapshot_digest = MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: vec![9; 32],
        });
    }
    let error = resolve_with(
        FakeConnections {
            connection: Ok(connection()),
            release: Ok(discovered_release()),
        },
        FakeApps { result: Ok(app) },
        credentials(),
        client_auth(),
        FakeDiscovered::new(Ok(DiscoveredOAuthEndpoints {
            issuer: ISSUER.to_owned(),
            token_endpoint: TOKEN_ENDPOINT.to_owned(),
        })),
    )
    .await
    .expect_err("digest");
    assert_eq!(error, RefreshProfileError::Invalid);
}

#[tokio::test]
async fn private_key_jwt_uses_the_app_signing_key_credential() {
    let signing_key = SecretRef { id: "c".repeat(43) };
    let mut app = app_facts();
    app.kind = Some(ProviderAppKind {
        kind: Some(provider_app_kind::Kind::OauthClient(Box::new(OAuthClientApp {
            client_id: "client".to_owned(),
            client_authentication_method: ClientAuthenticationMethod::PrivateKeyJwt.into(),
            signing_key: MessageField::some(signing_key.clone()),
            issuer: MessageField::some(Issuer {
                value: ISSUER.to_owned(),
            }),
            ..Default::default()
        }))),
    });
    let mut release = release();
    let mut oauth = oauth();
    oauth.client_authentication_methods = vec![ClientAuthenticationMethod::PrivateKeyJwt.into()];
    release.definition.oauth = MessageField::some(oauth);
    let signing_credential = AuthoritativeCredential {
        secret_ref: signing_key.clone(),
        kind: CredentialKind::PrivateKey,
        purpose: CredentialPurpose::Live,
        lifecycle: CredentialLifecycle::Active,
        current_version: SecretVersionRef {
            secret: MessageField::some(signing_key),
            version: 1,
        },
        bundle_generation: 0,
        last_fence: 0,
        unsettled_refresh: None,
    };
    let client_auth = FakeClientAuth::returning(Ok(ClientAuthentication::PrivateKeyJwt {
        client_id: "client".to_owned(),
        assertion: SecretString::new("assertion").expect("assertion"),
    }));

    let profile = resolve_with(
        FakeConnections {
            connection: Ok(connection()),
            release: Ok(release),
        },
        FakeApps { result: Ok(app) },
        FakeCredentials::default()
            .with(token_credential())
            .with(signing_credential),
        client_auth,
        discovered(),
    )
    .await
    .expect("profile");

    assert!(matches!(
        profile.client_authentication,
        ClientAuthentication::PrivateKeyJwt { .. }
    ));
}

#[tokio::test]
async fn a_client_authentication_contract_violation_is_invalid() {
    let client_auth = FakeClientAuth::returning(Ok(ClientAuthentication::None {
        client_id: Some("client".to_owned()),
    }));

    let error = resolve_with(connections(), apps(), credentials(), client_auth, discovered())
        .await
        .expect_err("contract");

    assert_eq!(error, RefreshProfileError::Invalid);
}

#[tokio::test]
async fn a_missing_client_credential_is_denied() {
    let error = resolve_with(
        connections(),
        apps(),
        FakeCredentials::default().with(token_credential()),
        client_auth(),
        discovered(),
    )
    .await
    .expect_err("missing");

    assert_eq!(error, RefreshProfileError::Denied);
}

#[tokio::test]
async fn refresh_app_facts_maps_the_protected_fold_and_checks_identity() {
    let app = ProviderApp {
        provider_app_id: MessageField::some(ProviderAppId {
            value: "app".to_owned(),
        }),
        origin: ProviderAppOrigin::CustomerSupplied.into(),
        connector_id: MessageField::some(ConnectorId {
            value: "linear".to_owned(),
        }),
        issuer: MessageField::some(Issuer {
            value: ISSUER.to_owned(),
        }),
        lifecycle: ProviderAppLifecycle::Active.into(),
        kind: MessageField::some(oauth_client_app(
            ClientAuthenticationMethod::ClientSecretBasic,
            Some(client_secret_ref()),
        )),
        resource_parent: MessageField::some(app_parent()),
        ..Default::default()
    };

    let facts = refresh_app_facts(&app_ref(), &app, 7).expect("facts");
    assert_eq!(facts.app_ref, app_ref());
    assert_eq!(facts.lifecycle, ProviderAppLifecycle::Active);
    assert_eq!(facts.issuer.value, ISSUER);
    assert_eq!(facts.stream_revision, 7);
    assert!(facts.kind.is_some());

    let mut other = app;
    other.provider_app_id = MessageField::some(ProviderAppId {
        value: "other".to_owned(),
    });
    assert_eq!(
        refresh_app_facts(&app_ref(), &other, 7),
        Err(RefreshProfileError::Denied)
    );
}

#[tokio::test]
async fn a_public_client_needs_no_material_source() {
    let mut app = app_facts();
    app.kind = Some(oauth_client_app(ClientAuthenticationMethod::None, None));
    let mut release = release();
    let mut oauth = oauth();
    oauth.client_authentication_methods = vec![ClientAuthenticationMethod::None.into()];
    release.definition.oauth = MessageField::some(oauth);
    let client_auth = FakeClientAuth::returning(Err(RefreshProfileError::Unavailable));

    let profile = resolve_with(
        FakeConnections {
            connection: Ok(connection()),
            release: Ok(release),
        },
        FakeApps { result: Ok(app) },
        credentials(),
        client_auth.clone(),
        discovered(),
    )
    .await
    .expect("profile");

    assert!(matches!(
        profile.client_authentication,
        ClientAuthentication::None { client_id: Some(ref client_id) } if client_id == "client"
    ));
    assert_eq!(client_auth.calls(), 0);
}

#[tokio::test]
async fn rejects_a_public_client_that_still_names_a_secret() {
    let mut app = app_facts();
    app.kind = Some(oauth_client_app(
        ClientAuthenticationMethod::None,
        Some(client_secret_ref()),
    ));
    let mut release = release();
    let mut oauth = oauth();
    oauth.client_authentication_methods = vec![ClientAuthenticationMethod::None.into()];
    release.definition.oauth = MessageField::some(oauth);

    let error = resolve_with(
        FakeConnections {
            connection: Ok(connection()),
            release: Ok(release),
        },
        FakeApps { result: Ok(app) },
        credentials(),
        client_auth(),
        discovered(),
    )
    .await
    .expect_err("unexpected secret");

    assert_eq!(error, RefreshProfileError::Invalid);
}

#[tokio::test]
async fn a_metadata_document_client_uses_its_document_url_as_the_public_client_id() {
    let digest = discovered_digest();
    let mut app = discovered_app();
    app.kind = Some(ProviderAppKind {
        kind: Some(provider_app_kind::Kind::ClientIdMetadataDocument(Box::new(
            ClientIdMetadataDocumentApp {
                document_url: "https://client.example.invalid/metadata.json".to_owned(),
                client_authentication_method: ClientAuthenticationMethod::None.into(),
                issuer: MessageField::some(Issuer {
                    value: ISSUER.to_owned(),
                }),
                discovery_snapshot_digest: MessageField::some(digest),
                ..Default::default()
            },
        ))),
    });
    let mut release = discovered_release();
    if let Some(oauth) = release.definition.oauth.as_option_mut() {
        oauth.client_authentication_methods = vec![ClientAuthenticationMethod::None.into()];
    }
    let client_auth = FakeClientAuth::returning(Err(RefreshProfileError::Unavailable));

    let profile = resolve_with(
        FakeConnections {
            connection: Ok(connection()),
            release: Ok(release),
        },
        FakeApps { result: Ok(app) },
        credentials(),
        client_auth.clone(),
        FakeDiscovered::new(Ok(DiscoveredOAuthEndpoints {
            issuer: ISSUER.to_owned(),
            token_endpoint: TOKEN_ENDPOINT.to_owned(),
        })),
    )
    .await
    .expect("profile");

    assert!(matches!(
        profile.client_authentication,
        ClientAuthentication::None { client_id: Some(ref client_id) }
            if client_id == "https://client.example.invalid/metadata.json"
    ));
    assert_eq!(client_auth.calls(), 0);
}

#[tokio::test]
async fn rejects_an_acquisition_method_that_is_not_the_stored_oauth_grant() {
    let mut missing_method = request();
    missing_method.acceptance.method = MessageField::default();
    let error = AuthoritativeRefreshProfile::with_operation_ids(
        connections(),
        apps(),
        credentials(),
        client_auth(),
        discovered(),
        FixedIds(Uuid::from_u128(0x1234)),
    )
    .profile(&missing_method, &selected())
    .await
    .expect_err("method");
    assert_eq!(error, RefreshProfileError::Denied);

    let mut wrong_app = request();
    wrong_app.acceptance.method = MessageField::some(AcquisitionMethod {
        method: Some(acquisition_method::Method::StoredOauth(Box::new(StoredOAuthGrant {
            provider_app_ref: MessageField::some(ProviderAppRef {
                provider_app_id: MessageField::some(ProviderAppId {
                    value: "other".to_owned(),
                }),
                resource_parent: MessageField::some(app_parent()),
            }),
        }))),
    });
    let error = AuthoritativeRefreshProfile::with_operation_ids(
        connections(),
        apps(),
        credentials(),
        client_auth(),
        discovered(),
        FixedIds(Uuid::from_u128(0x1234)),
    )
    .profile(&wrong_app, &selected())
    .await
    .expect_err("app");
    assert_eq!(error, RefreshProfileError::Denied);
}

#[tokio::test]
async fn fails_closed_when_client_authentication_material_is_unavailable() {
    let error = resolve_with(
        connections(),
        apps(),
        credentials(),
        FakeClientAuth::returning(Err(RefreshProfileError::Unavailable)),
        discovered(),
    )
    .await
    .expect_err("unavailable");

    assert_eq!(error, RefreshProfileError::Unavailable);
}

#[tokio::test]
async fn rejects_a_client_secret_with_the_wrong_kind_or_purpose() {
    let mut wrong_kind = client_credential();
    wrong_kind.kind = CredentialKind::OauthTokenSet;
    let error = resolve_with(
        connections(),
        apps(),
        FakeCredentials::default().with(token_credential()).with(wrong_kind),
        client_auth(),
        discovered(),
    )
    .await
    .expect_err("wrong kind");
    assert_eq!(error, RefreshProfileError::Denied);

    let mut wrong_purpose = client_credential();
    wrong_purpose.purpose = CredentialPurpose::Staged;
    let error = resolve_with(
        connections(),
        apps(),
        FakeCredentials::default().with(token_credential()).with(wrong_purpose),
        client_auth(),
        discovered(),
    )
    .await
    .expect_err("wrong purpose");
    assert_eq!(error, RefreshProfileError::Denied);
}

#[tokio::test]
async fn rejects_scope_probe_omission_because_the_coordinator_cannot_probe() {
    let mut release = release();
    let mut oauth = oauth();
    oauth.scope_omission = ScopeOmission::Probe.into();
    release.definition.oauth = MessageField::some(oauth);

    let error = resolve_with(
        FakeConnections {
            connection: Ok(connection()),
            release: Ok(release),
        },
        apps(),
        credentials(),
        client_auth(),
        discovered(),
    )
    .await
    .expect_err("probe");

    assert_eq!(error, RefreshProfileError::Invalid);
}

#[tokio::test]
async fn rejects_a_reserved_refresh_parameter() {
    let mut release = release();
    let mut oauth = oauth();
    oauth.request_parameters = MessageField::some(OAuthRequestParameters {
        refresh: vec![OAuthFixedParameter {
            key: "grant_type".to_owned(),
            value: "refresh_token".to_owned(),
        }],
        ..Default::default()
    });
    release.definition.oauth = MessageField::some(oauth);

    let error = resolve_with(
        FakeConnections {
            connection: Ok(connection()),
            release: Ok(release),
        },
        apps(),
        credentials(),
        client_auth(),
        discovered(),
    )
    .await
    .expect_err("reserved");

    assert_eq!(error, RefreshProfileError::Invalid);
}

fn pinned_metadata() -> (Vec<u8>, Digest) {
    let metadata = serde_json::to_vec(&serde_json::json!({
        "issuer": ISSUER,
        "token_endpoint": TOKEN_ENDPOINT,
    }))
    .expect("metadata");
    let digest = Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256::digest(&metadata).to_vec(),
    };
    (metadata, digest)
}

fn pinned_discovered_app() -> RefreshAppFacts {
    let (metadata, digest) = pinned_metadata();
    let mut app = discovered_app();
    let discovery = app.discovery.as_mut().expect("discovery");
    let snapshot = discovery.snapshot.as_option_mut().expect("snapshot");
    snapshot.metadata = metadata;
    snapshot.digest = MessageField::some(digest.clone());
    if let Some(provider_app_kind::Kind::OauthClient(client)) = app.kind.as_mut().and_then(|kind| kind.kind.as_mut()) {
        client.discovery_snapshot_digest = MessageField::some(digest);
    }
    app
}

#[tokio::test]
async fn pinned_discovery_reads_the_token_endpoint_from_verified_snapshot_bytes() {
    let app = pinned_discovered_app();

    let endpoints = PinnedDiscoveryEndpoints.endpoints(&app).await.expect("endpoints");

    assert_eq!(endpoints.issuer, ISSUER);
    assert_eq!(endpoints.token_endpoint, TOKEN_ENDPOINT);
}

#[tokio::test]
async fn pinned_discovery_refuses_a_digest_or_issuer_mismatch() {
    let mut wrong_digest = pinned_discovered_app();
    let snapshot = wrong_digest
        .discovery
        .as_mut()
        .and_then(|discovery| discovery.snapshot.as_option_mut())
        .expect("snapshot");
    snapshot.digest = MessageField::some(Digest {
        algorithm: "sha256".to_owned(),
        value: vec![0; 32],
    });
    assert_eq!(
        PinnedDiscoveryEndpoints
            .endpoints(&wrong_digest)
            .await
            .expect_err("digest"),
        RefreshProfileError::Invalid
    );

    let mut wrong_issuer = pinned_discovered_app();
    let metadata = serde_json::to_vec(&serde_json::json!({
        "issuer": "https://other.example.invalid",
        "token_endpoint": TOKEN_ENDPOINT,
    }))
    .expect("metadata");
    let digest = Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256::digest(&metadata).to_vec(),
    };
    let snapshot = wrong_issuer
        .discovery
        .as_mut()
        .and_then(|discovery| discovery.snapshot.as_option_mut())
        .expect("snapshot");
    snapshot.metadata = metadata;
    snapshot.digest = MessageField::some(digest);
    assert_eq!(
        PinnedDiscoveryEndpoints
            .endpoints(&wrong_issuer)
            .await
            .expect_err("issuer"),
        RefreshProfileError::Invalid
    );
}

#[tokio::test]
async fn pinned_discovery_refuses_malformed_metadata() {
    let mut app = pinned_discovered_app();
    let snapshot = app
        .discovery
        .as_mut()
        .and_then(|discovery| discovery.snapshot.as_option_mut())
        .expect("snapshot");
    snapshot.metadata = b"not json".to_vec();
    snapshot.digest = MessageField::some(Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256::digest(&snapshot.metadata).to_vec(),
    });

    assert_eq!(
        PinnedDiscoveryEndpoints.endpoints(&app).await.expect_err("json"),
        RefreshProfileError::Invalid
    );
}

#[tokio::test]
async fn unavailable_client_authentication_fails_closed() {
    let error = UnavailableClientAuthentication
        .authenticate(&ClientAuthenticationRequest {
            app_ref: app_ref(),
            client_id: "client".to_owned(),
            method: ClientAuthenticationMethod::ClientSecretBasic,
            credential_ref: client_secret_ref(),
            credential_kind: CredentialKind::ClientSecret,
            token_endpoint: TokenEndpoint::parse(TOKEN_ENDPOINT).expect("endpoint"),
            issuer: ISSUER.to_owned(),
            key_policy: crate::broker_material::read::key_policy_request(&request()).expect("key policy"),
        })
        .await
        .expect_err("unavailable");

    assert_eq!(error, RefreshProfileError::Unavailable);
}

#[tokio::test]
async fn unavailable_discovered_endpoints_fail_closed() {
    let error = UnavailableDiscoveredEndpoints
        .endpoints(&pinned_discovered_app())
        .await
        .expect_err("unavailable");

    assert_eq!(error, RefreshProfileError::Unavailable);
}

fn client_credentials_request() -> CustodyMaterialRequest {
    let mut request = request();
    request.acceptance.method = MessageField::some(AcquisitionMethod {
        method: Some(acquisition_method::Method::ClientCredentials(Box::new(
            trogonai_credential_broker_proto::v1alpha1::ClientCredentialsAcquisition {
                provider_app_ref: MessageField::some(app_ref()),
            },
        ))),
    });
    request
}

fn client_credentials_connection() -> ConnectionObservation {
    let mut connection = connection();
    connection.configuration.authentication = MessageField::some(Authentication {
        method: Some(authentication::Method::ClientCredentials(Box::default())),
    });
    connection
}

fn client_credentials_release() -> ReleaseObservation {
    let mut release = release();
    release.definition.authentication_methods = vec![AuthenticationMethod::ClientCredentials.into()];
    release.definition.credential_roles = vec![CredentialRoleDefinition {
        role: MessageField::some(role()),
        kind: CredentialRoleKind::OauthTokenSet.into(),
        authentication_method: AuthenticationMethod::ClientCredentials.into(),
    }];
    release.definition.client_credentials =
        MessageField::some(trogonai_connections_proto::catalog::v1alpha1::GrantAccessTarget {
            expected_recipient: "https://api.example.invalid".to_owned(),
            resources: vec![CanonicalResourceUri {
                value: "https://api.example.invalid".to_owned(),
            }],
            audiences: vec!["api".to_owned()],
            fixed_parameters: vec![OAuthFixedParameter {
                key: "tenant".to_owned(),
                value: "acme".to_owned(),
            }],
        });
    release
}

fn grant_client_facts() -> RefreshAppFacts {
    let mut app = app_facts();
    app.kind = Some(ProviderAppKind {
        kind: Some(provider_app_kind::Kind::GrantClient(Box::new(
            trogonai_connections_proto::provider_apps::v1alpha1::GrantClientApp {
                client_id: "machine".to_owned(),
                issuer: MessageField::some(Issuer {
                    value: ISSUER.to_owned(),
                }),
                client_authentication: Some(grant_client_app::ClientAuthentication::ClientSecretBasic(Box::new(
                    client_secret_ref(),
                ))),
                scope_ceiling: vec![ProviderScope {
                    value: "read".to_owned(),
                }],
            },
        ))),
    });
    app
}

async fn resolve_client_credentials(
    connection: ConnectionObservation,
    release: ReleaseObservation,
    app: RefreshAppFacts,
) -> Result<ClientCredentialsProfile, RefreshProfileError> {
    AuthoritativeClientCredentialsProfile::with_operation_ids(
        FakeConnections {
            connection: Ok(connection),
            release: Ok(release),
        },
        FakeApps { result: Ok(app) },
        credentials(),
        grant_client_auth(),
        FixedIds(Uuid::from_u128(0x1234)),
    )
    .profile(&client_credentials_request())
    .await
}

#[tokio::test]
async fn resolves_a_reviewed_client_credentials_grant_target() {
    let profile = resolve_client_credentials(
        client_credentials_connection(),
        client_credentials_release(),
        grant_client_facts(),
    )
    .await
    .expect("profile");

    assert_eq!(
        profile.operation_id.value,
        format!("client-credentials-custody-op-{}", Uuid::from_u128(0x1234))
    );
    assert_eq!(profile.token_endpoint.as_url().as_str(), TOKEN_ENDPOINT);
    assert_eq!(profile.scope, vec!["read".to_owned()]);
    assert_eq!(profile.resources, vec!["https://api.example.invalid".to_owned()]);
    assert_eq!(profile.audiences, vec!["api".to_owned()]);
    assert_eq!(profile.fixed_parameters, vec![("tenant".to_owned(), "acme".to_owned())]);
    assert_eq!(profile.issuer, ISSUER);
    assert!(matches!(
        profile.client_authentication,
        ClientAuthentication::ClientSecretBasic { .. }
    ));

    let production = AuthoritativeClientCredentialsProfile::new(
        FakeConnections {
            connection: Ok(client_credentials_connection()),
            release: Ok(client_credentials_release()),
        },
        FakeApps {
            result: Ok(grant_client_facts()),
        },
        credentials(),
        grant_client_auth(),
    )
    .profile(&client_credentials_request())
    .await
    .expect("production profile");
    assert!(
        production
            .operation_id
            .value
            .starts_with("client-credentials-custody-op-")
    );
}

#[tokio::test]
async fn client_credentials_requires_the_reviewed_target_and_confidential_client() {
    let mut release = client_credentials_release();
    release.definition.client_credentials = MessageField::default();
    assert_eq!(
        resolve_client_credentials(client_credentials_connection(), release, grant_client_facts())
            .await
            .expect_err("target"),
        RefreshProfileError::Invalid
    );

    let mut app = grant_client_facts();
    let Some(provider_app_kind::Kind::GrantClient(client)) = app.kind.as_mut().and_then(|kind| kind.kind.as_mut())
    else {
        panic!("grant client");
    };
    client.client_authentication = None;
    assert_eq!(
        resolve_client_credentials(client_credentials_connection(), client_credentials_release(), app)
            .await
            .expect_err("client authentication"),
        RefreshProfileError::Invalid
    );
}

#[tokio::test]
async fn client_credentials_scope_cannot_exceed_the_app_ceiling() {
    let mut connection = client_credentials_connection();
    connection.authorization.granted_authority = MessageField::some(GrantedAuthority {
        scopes: vec![
            ProviderScope {
                value: "read".to_owned(),
            },
            ProviderScope {
                value: "admin".to_owned(),
            },
        ],
        ..granted_authority()
    });

    assert_eq!(
        resolve_client_credentials(connection, client_credentials_release(), grant_client_facts())
            .await
            .expect_err("ceiling"),
        RefreshProfileError::Invalid
    );
}
