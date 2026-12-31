use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use buffa::MessageField;
use nkeys::KeyPair;
use trogon_connector_control::authorization_attempts::{
    AttemptStore, AttemptTransition, AuthorizationAttemptState, BeginAuthorization,
};
use trogon_decider_runtime::CommandId;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptId, ClientAuthenticationMethod, ConnectorId, ConnectorReleaseId,
    ConnectorReleaseParent, CredentialOperationId, Digest, DiscoverySnapshot, Issuer, McpSpecificationRevision,
    ProjectResourceParent, ProviderAppId, ProviderAppParent, ProviderScope, provider_app_parent,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::authorization_attempts::state::v1alpha1::{AuthorizationAttempt, State, state};
use trogonai_connections_proto::authorization_attempts::v1alpha1::{
    AuthorizationAttemptPhase, AuthorizationRequest, DiscoveryPin, ExchangeOrigin, RedirectUri, RequestedAuthority,
};
use trogonai_connections_proto::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_connections_proto::catalog::v1alpha1::{
    AuthenticationMethod, ConnectorDefinition, ConnectorReleaseStanding, OAuthEndpoints, OAuthProfile, PkceRequirement,
    RefreshBehaviour, ScopeNormalization, ScopeOmission, ScopeSeparator, o_auth_profile,
};
use trogonai_connections_proto::provider_apps::state::v1alpha1::ProviderApp;
use trogonai_connections_proto::provider_apps::v1alpha1::{
    AuthorizationServerDiscovery, OAuthClientApp, ProviderAppKind, ProviderAppLifecycle, ProviderAppOrigin,
    provider_app_kind,
};
use trogonai_credential_broker_proto::v1alpha1::AcquisitionRef;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;

use crate::broker::ports::KeyPolicyRequest;

use super::*;

const ATTEMPT: &str = "attempt-1";
const PROJECT: &str = "project-1";
const ISSUER: &str = "https://provider.example.invalid";
const TOKEN_ENDPOINT: &str = "https://provider.example.invalid/token";
const CALLBACK: &str = "https://console.example.invalid/oauth/callback";

fn tenant() -> TenantAccount {
    static TENANT: OnceLock<TenantAccount> = OnceLock::new();
    TENANT
        .get_or_init(|| TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant"))
        .clone()
}

fn parent() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(
            trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId {
                value: PROJECT.to_owned(),
            },
        ),
    }
}

fn attempt_ref() -> AuthorizationAttemptRef {
    AuthorizationAttemptRef {
        attempt_id: MessageField::some(AuthorizationAttemptId {
            value: ATTEMPT.to_owned(),
        }),
        resource_parent: MessageField::some(parent()),
    }
}

fn app_ref() -> ProviderAppRef {
    ProviderAppRef {
        provider_app_id: MessageField::some(ProviderAppId {
            value: "app".to_owned(),
        }),
        resource_parent: MessageField::some(ProviderAppParent {
            scope: Some(provider_app_parent::Scope::Project(Box::new(parent()))),
        }),
    }
}

fn release_ref() -> ConnectorReleaseRef {
    ConnectorReleaseRef {
        release_id: MessageField::some(ConnectorReleaseId {
            value: "release".to_owned(),
        }),
        definition_digest: MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: vec![9; 32],
        }),
        resource_parent: MessageField::some(ConnectorReleaseParent {
            connector_id: MessageField::some(ConnectorId {
                value: "connector".to_owned(),
            }),
        }),
    }
}

fn oauth() -> OAuthProfile {
    OAuthProfile {
        endpoints: Some(o_auth_profile::Endpoints::Declared(Box::new(OAuthEndpoints {
            issuer: MessageField::some(Issuer {
                value: ISSUER.to_owned(),
            }),
            authorization_url: Some(format!("{ISSUER}/authorize")),
            exchange_url: TOKEN_ENDPOINT.to_owned(),
            revocation_url: None,
        }))),
        pkce: PkceRequirement::S256.into(),
        client_authentication_methods: vec![ClientAuthenticationMethod::ClientSecretBasic.into()],
        scope_separator: ScopeSeparator::Space.into(),
        scope_normalization: ScopeNormalization::Exact.into(),
        required_scopes: vec![ProviderScope {
            value: "read".to_owned(),
        }],
        optional_scopes: vec![ProviderScope {
            value: "write".to_owned(),
        }],
        scope_omission: ScopeOmission::GrantEqualsRequest.into(),
        refresh: MessageField::some(RefreshBehaviour {
            refresh_optional: true,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn definition(oauth: OAuthProfile) -> ConnectorDefinition {
    ConnectorDefinition {
        authentication_methods: vec![AuthenticationMethod::OauthAuthorizationCode.into()],
        oauth: MessageField::some(oauth),
        egress_hosts: vec![EgressHost {
            host: "provider.example.invalid".to_owned(),
            port: 443,
        }],
        ..Default::default()
    }
}

fn discovered_oauth() -> OAuthProfile {
    OAuthProfile {
        endpoints: Some(o_auth_profile::Endpoints::Discovered(Box::default())),
        ..oauth()
    }
}

fn discovered_app(method: ClientAuthenticationMethod) -> (ProviderApp, AuthorizationRequest) {
    let metadata = serde_json::to_vec(&serde_json::json!({
        "issuer": ISSUER,
        "token_endpoint": TOKEN_ENDPOINT,
    }))
    .expect("metadata");
    let digest = Sha256::digest(&metadata).to_vec();
    let snapshot = DiscoverySnapshot {
        metadata,
        digest: MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: digest.clone(),
        }),
        fetched_at: MessageField::default(),
        specification_revision: MessageField::some(McpSpecificationRevision {
            value: "2026-07-28".to_owned(),
        }),
        issuer: MessageField::some(Issuer {
            value: ISSUER.to_owned(),
        }),
    };
    let mut app = app(method);
    app.discovery = MessageField::some(AuthorizationServerDiscovery {
        snapshot: MessageField::some(snapshot),
        endpoint_origins: vec![EgressHost {
            host: "provider.example.invalid".to_owned(),
            port: 443,
        }],
    });
    let mut kind = app.kind.as_option().cloned().expect("kind");
    let Some(provider_app_kind::Kind::OauthClient(client)) = kind.kind.as_mut() else {
        panic!("oauth client");
    };
    client.discovery_snapshot_digest = MessageField::some(Digest {
        algorithm: "sha256".to_owned(),
        value: digest.clone(),
    });
    app.kind = MessageField::some(kind);

    let mut request = request();
    request.discovery = MessageField::some(DiscoveryPin {
        authorization_server_metadata_digest: MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: digest,
        }),
        protected_resource_metadata_digest: MessageField::default(),
    });
    (app, request)
}

fn release_with(definition: ConnectorDefinition) -> (ConnectorRelease, ConnectorReleaseRef) {
    let definition_bytes = definition.encode_to_vec();
    let digest = Sha256::digest(&definition_bytes).to_vec();
    let release = ConnectorRelease {
        release_id: release_ref().release_id,
        definition: MessageField::some(definition),
        definition_digest: MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: digest,
        }),
        definition_bytes,
        standing: ConnectorReleaseStanding::Published.into(),
        resource_parent: release_ref().resource_parent,
        ..Default::default()
    };
    let mut reference = release_ref();
    reference.definition_digest = release.definition_digest.clone();
    (release, reference)
}

fn app_kind(method: ClientAuthenticationMethod) -> ProviderAppKind {
    let (client_secret, signing_key) = match method {
        ClientAuthenticationMethod::ClientSecretBasic | ClientAuthenticationMethod::ClientSecretPost => (
            MessageField::some(SecretRef { id: "b".repeat(43) }),
            MessageField::default(),
        ),
        ClientAuthenticationMethod::PrivateKeyJwt => (
            MessageField::default(),
            MessageField::some(SecretRef { id: "k".repeat(43) }),
        ),
        _ => (MessageField::default(), MessageField::default()),
    };
    ProviderAppKind {
        kind: Some(provider_app_kind::Kind::OauthClient(Box::new(OAuthClientApp {
            client_id: "client".to_owned(),
            client_authentication_method: method.into(),
            client_secret,
            signing_key,
            redirect_uris: vec![CALLBACK.to_owned()],
            scope_ceiling: Vec::new(),
            issuer: MessageField::some(Issuer {
                value: ISSUER.to_owned(),
            }),
            discovery_snapshot_digest: MessageField::default(),
        }))),
    }
}

fn app(method: ClientAuthenticationMethod) -> ProviderApp {
    ProviderApp {
        provider_app_id: app_ref().provider_app_id,
        origin: ProviderAppOrigin::CustomerSupplied.into(),
        connector_id: MessageField::some(ConnectorId {
            value: "connector".to_owned(),
        }),
        issuer: MessageField::some(Issuer {
            value: ISSUER.to_owned(),
        }),
        lifecycle: ProviderAppLifecycle::Active.into(),
        kind: MessageField::some(app_kind(method)),
        discovery: MessageField::default(),
        resource_parent: app_ref().resource_parent,
        ..Default::default()
    }
}

fn request() -> AuthorizationRequest {
    AuthorizationRequest {
        authority: MessageField::some(RequestedAuthority {
            required_scopes: vec![ProviderScope {
                value: "read".to_owned(),
            }],
            optional_scopes: vec![ProviderScope {
                value: "write".to_owned(),
            }],
        }),
        resource: MessageField::default(),
        redirect_uri: MessageField::some(RedirectUri {
            value: CALLBACK.to_owned(),
        }),
        expected_issuer: MessageField::some(Issuer {
            value: ISSUER.to_owned(),
        }),
        response_issuer_required: false,
        discovery: MessageField::default(),
    }
}

fn attempt(phase: AuthorizationAttemptPhase) -> AuthorizationAttempt {
    AuthorizationAttempt {
        attempt_id: MessageField::some(AuthorizationAttemptId {
            value: ATTEMPT.to_owned(),
        }),
        phase: phase.into(),
        exchange_origin: MessageField::some(ExchangeOrigin {
            host: "provider.example.invalid".to_owned(),
            port: 443,
        }),
        resource_parent: MessageField::some(parent()),
        ..Default::default()
    }
}

fn present(attempt: AuthorizationAttempt) -> AuthorizationAttemptState {
    AuthorizationAttemptState(State {
        state: Some(state::State::Present(Box::new(attempt))),
    })
}

#[derive(Clone, Debug, thiserror::Error)]
#[error("fake attempt store failure")]
struct FakeAttemptError;

#[derive(Clone)]
struct FakeAttempts {
    result: Result<(AuthorizationAttemptState, Option<u64>), FakeAttemptError>,
}

impl AttemptStore for FakeAttempts {
    type Error = FakeAttemptError;

    async fn load_attempt(
        &self,
        _parent: &ProjectResourceParent,
        _attempt_id: &str,
    ) -> Result<(AuthorizationAttemptState, Option<u64>), Self::Error> {
        self.result.clone()
    }

    async fn begin_attempt(&self, _command_id: CommandId, _command: BeginAuthorization) -> Result<u64, Self::Error> {
        Err(FakeAttemptError)
    }

    async fn transition_attempt(
        &self,
        _command_id: CommandId,
        _command: AttemptTransition,
        _expected_revision: u64,
    ) -> Result<u64, Self::Error> {
        Err(FakeAttemptError)
    }

    async fn recover_attempt_command(
        &self,
        _parent: &ProjectResourceParent,
        _attempt_id: &str,
        _command_id: CommandId,
    ) -> Result<Option<u64>, Self::Error> {
        Err(FakeAttemptError)
    }
}

#[derive(Clone)]
struct FakeHistory {
    release: Option<(ConnectorRelease, u64)>,
    app: Option<(ProviderApp, u64)>,
    calls: Arc<Mutex<usize>>,
}

impl FakeHistory {
    fn new(release: ConnectorRelease, app: ProviderApp) -> Self {
        Self {
            release: Some((release, 3)),
            app: Some((app, 2)),
            calls: Arc::new(Mutex::new(0)),
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ConnectorExchangeHistory for FakeHistory {
    async fn release(
        &self,
        _reference: &ConnectorReleaseRef,
    ) -> Result<Option<(ConnectorRelease, u64)>, ConnectorExchangeHistoryError> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Ok(self.release.clone())
    }

    async fn app(
        &self,
        _reference: &ProviderAppRef,
    ) -> Result<Option<(ProviderApp, u64)>, ConnectorExchangeHistoryError> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Ok(self.app.clone())
    }
}

#[derive(Clone)]
struct FakeClientAuthentication {
    result: Result<ClientAuthentication, RefreshProfileError>,
    calls: Arc<Mutex<usize>>,
}

impl FakeClientAuthentication {
    fn new(result: Result<ClientAuthentication, RefreshProfileError>) -> Self {
        Self {
            result,
            calls: Arc::new(Mutex::new(0)),
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ClientAuthenticationSource for FakeClientAuthentication {
    async fn authenticate(
        &self,
        _request: &ClientAuthenticationRequest,
    ) -> Result<ClientAuthentication, RefreshProfileError> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.result.clone()
    }
}

#[derive(Clone)]
struct FakeContexts {
    result: Result<KeyPolicyRequest, CodeExchangeAuthenticationContextError>,
}

impl FakeContexts {
    fn ok() -> Self {
        Self {
            result: Ok(KeyPolicyRequest {
                tenant_id: NodeId {
                    value: "tenant-node".to_owned(),
                },
                acquisition_ref: AcquisitionRef {
                    tenant_id: MessageField::some(NodeId {
                        value: "tenant-node".to_owned(),
                    }),
                    resource_parent: MessageField::default(),
                    acquisition_id: MessageField::default(),
                },
                credential_operation_id: CredentialOperationId {
                    value: "operation-1".to_owned(),
                },
                credential_generation: 1,
                correlation_id: AuditCorrelationId {
                    value: "audit-1".to_owned(),
                },
            }),
        }
    }
}

impl CodeExchangeAuthenticationContextSource for FakeContexts {
    async fn key_policy(
        &self,
        _tenant: &TenantAccount,
        _connector_release: &ConnectorReleaseRef,
        _provider_app: &ProviderAppRef,
        _request: &AuthorizationRequest,
    ) -> Result<KeyPolicyRequest, CodeExchangeAuthenticationContextError> {
        self.result.clone()
    }
}

#[derive(Clone)]
struct FakeCallbacks {
    result: Result<AuthorizationMetadata, UnavailableCallbackMetadata>,
}

impl FakeCallbacks {
    fn ok() -> Self {
        Self {
            result: Ok(AuthorizationMetadata {
                environment: "test".to_owned(),
                callback_uri: CALLBACK.to_owned(),
            }),
        }
    }
}

impl AuthorizationMetadataSource for FakeCallbacks {
    type Error = UnavailableCallbackMetadata;

    async fn authorization_metadata(&self, _app: &ProviderAppRef) -> Result<AuthorizationMetadata, Self::Error> {
        self.result.clone()
    }
}

fn client_authentication() -> ClientAuthentication {
    ClientAuthentication::ClientSecretBasic {
        client_id: "client".to_owned(),
        client_secret: trogon_std::SecretString::new("secret").expect("secret"),
    }
}

fn profile_source(
    release: ConnectorRelease,
    app: ProviderApp,
    client_authentication: FakeClientAuthentication,
    callbacks: FakeCallbacks,
) -> ConnectorCodeExchangeProfileSource<
    FakeHistory,
    FakeClientAuthentication,
    FakeContexts,
    PinnedDiscoveryEndpoints,
    FakeCallbacks,
> {
    ConnectorCodeExchangeProfileSource::new(
        tenant(),
        parent(),
        FakeHistory::new(release, app),
        client_authentication,
        FakeContexts::ok(),
        callbacks,
    )
}

async fn resolve(
    source: &ConnectorCodeExchangeProfileSource<
        FakeHistory,
        FakeClientAuthentication,
        FakeContexts,
        PinnedDiscoveryEndpoints,
        FakeCallbacks,
    >,
    reference: &ConnectorReleaseRef,
) -> Result<ReviewedCodeExchangeProfile, ProfileSourceError> {
    source.profile(&tenant(), reference, &app_ref(), &request()).await
}

#[tokio::test]
async fn the_attempt_source_is_scoped_and_can_require_the_exchange_stage() {
    let source = ConnectorAuthorizationAttemptSource::for_exchange(
        tenant(),
        parent(),
        FakeAttempts {
            result: Ok((present(attempt(AuthorizationAttemptPhase::Exchanging)), Some(4))),
        },
    );

    let loaded = source.load(&tenant(), &attempt_ref()).await.expect("load");
    assert_eq!(
        loaded.and_then(|attempt| attempt.attempt_id.as_option().map(|id| id.value.clone())),
        Some(ATTEMPT.to_owned())
    );

    let wrong_tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant");
    assert!(
        source
            .load(&wrong_tenant, &attempt_ref())
            .await
            .expect("load")
            .is_none()
    );

    let mut wrong_parent = attempt_ref();
    wrong_parent.resource_parent = MessageField::some(ProjectResourceParent {
        project_id: MessageField::some(
            trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId {
                value: "other-project".to_owned(),
            },
        ),
    });
    assert!(source.load(&tenant(), &wrong_parent).await.expect("load").is_none());

    let awaiting = ConnectorAuthorizationAttemptSource::for_exchange(
        tenant(),
        parent(),
        FakeAttempts {
            result: Ok((present(attempt(AuthorizationAttemptPhase::AwaitingConsent)), Some(2))),
        },
    );
    assert!(awaiting.load(&tenant(), &attempt_ref()).await.expect("load").is_none());

    let any_stage = ConnectorAuthorizationAttemptSource::new(
        tenant(),
        parent(),
        FakeAttempts {
            result: Ok((present(attempt(AuthorizationAttemptPhase::AwaitingConsent)), Some(2))),
        },
    );
    assert!(any_stage.load(&tenant(), &attempt_ref()).await.expect("load").is_some());
}

#[tokio::test]
async fn public_exchange_profile_does_not_require_private_key_policy_context() {
    let mut oauth = oauth();
    oauth.client_authentication_methods = vec![ClientAuthenticationMethod::None.into()];
    let (release, reference) = release_with(definition(oauth));
    let authentication = FakeClientAuthentication::new(Err(RefreshProfileError::Unavailable));
    let source = ConnectorCodeExchangeProfileSource::new(
        tenant(),
        parent(),
        FakeHistory::new(release, app(ClientAuthenticationMethod::None)),
        authentication.clone(),
        FakeContexts {
            result: Err(CodeExchangeAuthenticationContextError::Unavailable),
        },
        FakeCallbacks::ok(),
    );
    let profile = resolve(&source, &reference)
        .await
        .expect("reviewed public exchange profile");
    assert!(matches!(
        profile.client_authentication,
        ClientAuthentication::None { client_id } if client_id.as_deref() == Some("client")
    ));
    assert_eq!(authentication.calls(), 0);
}

#[tokio::test]
async fn the_profile_source_resolves_the_reviewed_declared_profile() {
    let (release, reference) = release_with(definition(oauth()));
    let source = profile_source(
        release,
        app(ClientAuthenticationMethod::ClientSecretBasic),
        FakeClientAuthentication::new(Ok(client_authentication())),
        FakeCallbacks::ok(),
    );

    let profile = resolve(&source, &reference).await.expect("profile");

    assert_eq!(profile.connector_release, reference);
    assert_eq!(profile.provider_app, app_ref());
    assert_eq!(profile.token_endpoint.as_url().as_str(), TOKEN_ENDPOINT);
    assert_eq!(profile.issuer, ISSUER);
    assert_eq!(profile.pkce, PkceRequirement::S256);
    assert_eq!(profile.scope_omission, ScopeOmission::GrantEqualsRequest);
    assert!(profile.refresh_optional);
    assert!(profile.fixed_parameters.is_empty());
    assert!(matches!(
        profile.client_authentication,
        ClientAuthentication::ClientSecretBasic { .. }
    ));
}

#[tokio::test]
async fn the_profile_source_reads_the_pinned_discovery_snapshot() {
    let (release, reference) = release_with(definition(discovered_oauth()));
    let (app, request) = discovered_app(ClientAuthenticationMethod::ClientSecretBasic);
    let source = profile_source(
        release,
        app,
        FakeClientAuthentication::new(Ok(client_authentication())),
        FakeCallbacks::ok(),
    );

    let profile = source
        .profile(&tenant(), &reference, &app_ref(), &request)
        .await
        .expect("profile");

    assert_eq!(profile.token_endpoint.as_url().as_str(), TOKEN_ENDPOINT);
    assert_eq!(profile.issuer, ISSUER);
}

#[tokio::test]
async fn the_profile_source_rechecks_release_digest_app_issuer_and_scope() {
    let (release, reference) = release_with(definition(oauth()));

    let mut tampered = release.clone();
    tampered.definition_bytes[0] ^= 0xff;
    let source = profile_source(
        tampered,
        app(ClientAuthenticationMethod::ClientSecretBasic),
        FakeClientAuthentication::new(Ok(client_authentication())),
        FakeCallbacks::ok(),
    );
    assert_eq!(
        resolve(&source, &reference).await.err(),
        Some(ProfileSourceError::Invalid)
    );

    let mut wrong_issuer_request = request();
    wrong_issuer_request.expected_issuer = MessageField::some(Issuer {
        value: "https://attacker.example.invalid".to_owned(),
    });
    let source = profile_source(
        release.clone(),
        app(ClientAuthenticationMethod::ClientSecretBasic),
        FakeClientAuthentication::new(Ok(client_authentication())),
        FakeCallbacks::ok(),
    );
    assert_eq!(
        source
            .profile(&tenant(), &reference, &app_ref(), &wrong_issuer_request)
            .await
            .err(),
        Some(ProfileSourceError::Invalid)
    );

    let mut wrong_scope = request();
    wrong_scope.authority = MessageField::some(RequestedAuthority {
        required_scopes: vec![ProviderScope {
            value: "admin".to_owned(),
        }],
        optional_scopes: Vec::new(),
    });
    assert_eq!(
        source
            .profile(&tenant(), &reference, &app_ref(), &wrong_scope)
            .await
            .err(),
        Some(ProfileSourceError::Invalid)
    );
}

#[tokio::test]
async fn the_profile_source_rejects_unreviewed_endpoint_callback_and_pkce() {
    let (_release, _reference) = release_with(definition(oauth()));

    let mut wrong_endpoint = definition(oauth());
    let Some(o_auth_profile::Endpoints::Declared(endpoints)) = wrong_endpoint
        .oauth
        .as_option()
        .and_then(|oauth| oauth.endpoints.as_ref())
    else {
        panic!("declared endpoints");
    };
    let mut endpoints = endpoints.clone();
    endpoints.exchange_url = "https://attacker.example.invalid/token".to_owned();
    wrong_endpoint.oauth = MessageField::some(OAuthProfile {
        endpoints: Some(o_auth_profile::Endpoints::Declared(endpoints)),
        ..oauth()
    });
    let (release_with_wrong_endpoint, wrong_reference) = release_with(wrong_endpoint);
    let client = FakeClientAuthentication::new(Ok(client_authentication()));
    let source = profile_source(
        release_with_wrong_endpoint,
        app(ClientAuthenticationMethod::ClientSecretBasic),
        client.clone(),
        FakeCallbacks::ok(),
    );
    assert_eq!(
        resolve(&source, &wrong_reference).await.err(),
        Some(ProfileSourceError::Invalid)
    );
    assert_eq!(client.calls(), 0, "client authentication must not be read");

    let mut wrong_pkce = oauth();
    wrong_pkce.pkce = PkceRequirement::ConfidentialClientExemption.into();
    let (release, reference) = release_with(definition(wrong_pkce));
    let source = profile_source(
        release,
        app(ClientAuthenticationMethod::ClientSecretBasic),
        FakeClientAuthentication::new(Ok(client_authentication())),
        FakeCallbacks::ok(),
    );
    assert_eq!(
        resolve(&source, &reference).await.err(),
        Some(ProfileSourceError::Invalid)
    );

    let (release, reference) = release_with(definition(oauth()));
    let source = profile_source(
        release,
        app(ClientAuthenticationMethod::ClientSecretBasic),
        FakeClientAuthentication::new(Ok(client_authentication())),
        FakeCallbacks {
            result: Err(UnavailableCallbackMetadata),
        },
    );
    assert_eq!(
        resolve(&source, &reference).await.err(),
        Some(ProfileSourceError::Unavailable)
    );

    let (release, reference) = release_with(definition(oauth()));
    let mut wrong_callback = request();
    wrong_callback.redirect_uri = MessageField::some(RedirectUri {
        value: "https://attacker.example.invalid/callback".to_owned(),
    });
    let client = FakeClientAuthentication::new(Ok(client_authentication()));
    let source = profile_source(
        release,
        app(ClientAuthenticationMethod::ClientSecretBasic),
        client.clone(),
        FakeCallbacks::ok(),
    );
    assert_eq!(
        source
            .profile(&tenant(), &reference, &app_ref(), &wrong_callback)
            .await
            .err(),
        Some(ProfileSourceError::Invalid)
    );
    assert_eq!(client.calls(), 0, "client authentication must not be read");
}

#[tokio::test]
async fn the_profile_source_rejects_scope_ceiling_and_client_auth_mismatch() {
    let (mut release, reference) = release_with(definition(oauth()));
    let mut scoped_app = app(ClientAuthenticationMethod::ClientSecretBasic);
    let mut app_kind = scoped_app.kind.as_option().cloned().expect("kind");
    let Some(provider_app_kind::Kind::OauthClient(client)) = app_kind.kind.as_mut() else {
        panic!("oauth client");
    };
    client.scope_ceiling = vec![ProviderScope {
        value: "read".to_owned(),
    }];
    scoped_app.kind = MessageField::some(app_kind);
    let source = profile_source(
        release.clone(),
        scoped_app,
        FakeClientAuthentication::new(Ok(client_authentication())),
        FakeCallbacks::ok(),
    );
    assert_eq!(
        resolve(&source, &reference).await.err(),
        Some(ProfileSourceError::Invalid)
    );

    let source = profile_source(
        release.clone(),
        app(ClientAuthenticationMethod::ClientSecretBasic),
        FakeClientAuthentication::new(Ok(ClientAuthentication::None {
            client_id: Some("client".to_owned()),
        })),
        FakeCallbacks::ok(),
    );
    assert_eq!(
        resolve(&source, &reference).await.err(),
        Some(ProfileSourceError::Invalid)
    );

    release.standing = ConnectorReleaseStanding::Blocked.into();
    let source = profile_source(
        release,
        app(ClientAuthenticationMethod::ClientSecretBasic),
        FakeClientAuthentication::new(Err(RefreshProfileError::Denied)),
        FakeCallbacks::ok(),
    );
    assert_eq!(
        resolve(&source, &reference).await.err(),
        Some(ProfileSourceError::Invalid)
    );
}

#[tokio::test]
async fn the_profile_source_refuses_a_different_tenant_before_history_reads() {
    let (release, reference) = release_with(definition(oauth()));
    let history = FakeHistory::new(release, app(ClientAuthenticationMethod::ClientSecretBasic));
    let source = ConnectorCodeExchangeProfileSource::new(
        tenant(),
        parent(),
        history.clone(),
        FakeClientAuthentication::new(Ok(client_authentication())),
        FakeContexts::ok(),
        FakeCallbacks::ok(),
    );
    let other = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant");

    assert_eq!(
        source.profile(&other, &reference, &app_ref(), &request()).await.err(),
        Some(ProfileSourceError::Invalid)
    );
    assert_eq!(history.calls(), 0);
}

#[tokio::test]
async fn the_profile_source_maps_client_authentication_failures_closed() {
    let (release, reference) = release_with(definition(oauth()));
    let source = profile_source(
        release.clone(),
        app(ClientAuthenticationMethod::ClientSecretBasic),
        FakeClientAuthentication::new(Err(RefreshProfileError::Unavailable)),
        FakeCallbacks::ok(),
    );
    assert_eq!(
        resolve(&source, &reference).await.err(),
        Some(ProfileSourceError::Unavailable)
    );

    let source = profile_source(
        release,
        app(ClientAuthenticationMethod::ClientSecretBasic),
        FakeClientAuthentication::new(Err(RefreshProfileError::Denied)),
        FakeCallbacks::ok(),
    );
    assert_eq!(
        resolve(&source, &reference).await.err(),
        Some(ProfileSourceError::Invalid)
    );
}

#[tokio::test]
async fn the_profile_source_checks_the_app_registered_callback_list() {
    let (release, reference) = release_with(definition(oauth()));
    let mut app = app(ClientAuthenticationMethod::ClientSecretBasic);
    let mut kind = app.kind.as_option().cloned().expect("kind");
    let Some(provider_app_kind::Kind::OauthClient(client)) = kind.kind.as_mut() else {
        panic!("oauth client");
    };
    client.redirect_uris = vec!["https://console.example.invalid/different".to_owned()];
    app.kind = MessageField::some(kind);
    let mut request = request();
    request.redirect_uri = MessageField::some(RedirectUri {
        value: "https://console.example.invalid/other".to_owned(),
    });
    let source = profile_source(
        release,
        app,
        FakeClientAuthentication::new(Ok(client_authentication())),
        FakeCallbacks {
            result: Ok(AuthorizationMetadata {
                environment: "test".to_owned(),
                callback_uri: "https://console.example.invalid/other".to_owned(),
            }),
        },
    );

    assert_eq!(
        source.profile(&tenant(), &reference, &app_ref(), &request).await.err(),
        Some(ProfileSourceError::Invalid)
    );
}

#[test]
fn connector_runtime_is_the_production_history() {
    fn assert_history<T: ConnectorExchangeHistory>() {}
    assert_history::<ConnectorRuntime>();
}

#[test]
fn the_attempt_store_is_the_production_attempt_history() {
    fn assert_store<T: AttemptStore>() {}
    assert_store::<trogon_connector_control::authorization_attempts::AuthorizationAttemptStore>();
}
