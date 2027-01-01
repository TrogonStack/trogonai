#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_connector_control::authorization_attempts::{CallbackExchangeRoutes, ConsentRedirect};
use trogon_connector_control::consent_redirect::{
    AuthorizationMetadata, AuthorizationMetadataSource, ConsentRedirectAuthority, ConsentRedirectError,
    ConsentStateClaims, ConsentStateSigner, PinnedConsentRedirect, PinnedConsentRoutes, StaticAuthorizationMetadata,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::authorization_attempts::state::v1alpha1 as state_v1;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_connections_proto::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_connections_proto::catalog::v1alpha1 as catalog_v1;
use trogonai_connections_proto::control::v1alpha1 as control_v1;
use trogonai_connections_proto::provider_apps::state::v1alpha1::ProviderApp;
use trogonai_connections_proto::provider_apps::v1alpha1 as apps_v1;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_exchange_proto::v1alpha1 as exchange_v1;

const CALLBACK: &str = "https://console.example.invalid/oauth/callback";
const ISSUER: &str = "https://issuer.example.invalid";
const AUTHORIZE: &str = "https://issuer.example.invalid/authorize";

fn issuer() -> types::Issuer {
    types::Issuer {
        value: ISSUER.to_owned(),
    }
}

fn scope(value: &str) -> types::ProviderScope {
    types::ProviderScope {
        value: value.to_owned(),
    }
}

fn parent() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: "project".to_owned(),
        }
        .into(),
    }
}

fn release_parent() -> types::ConnectorReleaseParent {
    types::ConnectorReleaseParent {
        connector_id: types::ConnectorId {
            value: "connector".to_owned(),
        }
        .into(),
    }
}

fn app_parent() -> types::ProviderAppParent {
    types::ProviderAppParent {
        scope: Some(types::provider_app_parent::Scope::Project(Box::new(parent()))),
    }
}

fn expiry() -> buffa_types::google::protobuf::Timestamp {
    buffa_types::google::protobuf::Timestamp {
        seconds: 2_000_000_000,
        nanos: 0,
        ..Default::default()
    }
}

fn capsule() -> exchange_v1::TransactionCapsule {
    exchange_v1::TransactionCapsule {
        capsule_ref: SecretRef { id: "a".repeat(43) }.into(),
        code_challenge: "c".repeat(43),
        code_challenge_method: "S256".to_owned(),
    }
}

fn definition() -> catalog_v1::ConnectorDefinition {
    catalog_v1::ConnectorDefinition {
        authentication_methods: vec![catalog_v1::AuthenticationMethod::OauthAuthorizationCode.into()],
        oauth: catalog_v1::OAuthProfile {
            endpoints: Some(catalog_v1::o_auth_profile::Endpoints::Declared(Box::new(
                catalog_v1::OAuthEndpoints {
                    issuer: issuer().into(),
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
            request_parameters: catalog_v1::OAuthRequestParameters {
                authorization: vec![catalog_v1::OAuthFixedParameter {
                    key: "audience".to_owned(),
                    value: "api".to_owned(),
                }],
                ..Default::default()
            }
            .into(),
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

fn release(definition: catalog_v1::ConnectorDefinition) -> ConnectorRelease {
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

fn release_ref(release: &ConnectorRelease) -> types::ConnectorReleaseRef {
    types::ConnectorReleaseRef {
        release_id: release.release_id.clone(),
        definition_digest: release.definition_digest.clone(),
        resource_parent: release.resource_parent.clone(),
    }
}

fn app(release: &ConnectorRelease) -> ProviderApp {
    ProviderApp {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        origin: apps_v1::ProviderAppOrigin::CustomerSupplied.into(),
        connector_id: release
            .resource_parent
            .as_option()
            .and_then(|parent| parent.connector_id.as_option())
            .cloned()
            .into(),
        issuer: issuer().into(),
        lifecycle: apps_v1::ProviderAppLifecycle::Active.into(),
        kind: apps_v1::ProviderAppKind {
            kind: Some(apps_v1::provider_app_kind::Kind::OauthClient(Box::new(
                apps_v1::OAuthClientApp {
                    client_id: "client".to_owned(),
                    client_authentication_method: types::ClientAuthenticationMethod::None.into(),
                    redirect_uris: vec![CALLBACK.to_owned()],
                    issuer: issuer().into(),
                    ..Default::default()
                },
            ))),
        }
        .into(),
        resource_parent: app_parent().into(),
        ..Default::default()
    }
}

fn app_ref(app: &ProviderApp) -> types::ProviderAppRef {
    types::ProviderAppRef {
        provider_app_id: app.provider_app_id.clone(),
        resource_parent: app.resource_parent.clone(),
    }
}

fn attempt(
    release: &ConnectorRelease,
    app: &ProviderApp,
    capsule: &exchange_v1::TransactionCapsule,
) -> state_v1::AuthorizationAttempt {
    state_v1::AuthorizationAttempt {
        attempt_id: types::AuthorizationAttemptId {
            value: "attempt".to_owned(),
        }
        .into(),
        target: attempts_v1::AuthorizationTarget {
            connection_id: types::ConnectionId {
                value: "connection".to_owned(),
            }
            .into(),
            owner: Default::default(),
            connector_release: release_ref(release).into(),
            provider_app: app_ref(app).into(),
            reconnect: Default::default(),
            resource_parent: parent().into(),
            own_grant: Default::default(),
        }
        .into(),
        request: attempts_v1::AuthorizationRequest {
            authority: attempts_v1::RequestedAuthority {
                required_scopes: vec![scope("read")],
                optional_scopes: vec![scope("write")],
            }
            .into(),
            resource: Default::default(),
            redirect_uri: attempts_v1::RedirectUri {
                value: CALLBACK.to_owned(),
            }
            .into(),
            expected_issuer: issuer().into(),
            response_issuer_required: false,
            discovery: Default::default(),
        }
        .into(),
        callback: attempts_v1::CallbackBinding {
            state_nonce_id: attempts_v1::StateNonceId {
                value: "nonce".to_owned(),
            }
            .into(),
            state_signing_version: attempts_v1::StateSigningKeyVersion { value: 3 }.into(),
            browser_binding_digest: attempts_v1::BrowserBindingDigest { value: vec![7; 32] }.into(),
            initiator_binding: attempts_v1::SessionInitiatorBinding {
                key_version: 1,
                digest: vec![8; 32],
            }
            .into(),
        }
        .into(),
        capsule_ref: capsule.capsule_ref.clone(),
        expires_at: expiry().into(),
        phase: attempts_v1::AuthorizationAttemptPhase::AwaitingConsent.into(),
        resource_parent: parent().into(),
        ..Default::default()
    }
}

#[derive(Clone)]
struct FakeAuthority {
    release: Option<ConnectorRelease>,
    app: Option<ProviderApp>,
}

impl ConsentRedirectAuthority for FakeAuthority {
    type Error = Infallible;

    async fn load_release(
        &self,
        _parent: &types::ConnectorReleaseParent,
        _release_id: &str,
    ) -> Result<Option<(ConnectorRelease, u64)>, Self::Error> {
        Ok(self.release.clone().map(|release| (release, 1)))
    }

    async fn load_app(
        &self,
        _parent: &types::ProviderAppParent,
        _app_id: &str,
    ) -> Result<Option<(ProviderApp, u64)>, Self::Error> {
        Ok(self.app.clone().map(|app| (app, 1)))
    }
}

#[derive(Clone)]
struct RecordingSigner {
    claims: Arc<Mutex<Vec<ConsentStateClaims>>>,
    state: String,
}

impl RecordingSigner {
    fn new(state: &str) -> Self {
        Self {
            claims: Arc::new(Mutex::new(Vec::new())),
            state: state.to_owned(),
        }
    }
}

impl ConsentStateSigner for RecordingSigner {
    type Error = Infallible;

    async fn sign_state(&self, claims: ConsentStateClaims) -> Result<String, Self::Error> {
        self.claims.lock().unwrap().push(claims);
        Ok(self.state.clone())
    }
}

fn metadata() -> StaticAuthorizationMetadata {
    StaticAuthorizationMetadata::new(AuthorizationMetadata {
        environment: "test".to_owned(),
        callback_uri: CALLBACK.to_owned(),
    })
}

async fn redirect_with(
    release: ConnectorRelease,
    app: ProviderApp,
    metadata: StaticAuthorizationMetadata,
    signer: RecordingSigner,
) -> Result<control_v1::BrowserAuthorizationRedirect, ConsentRedirectError> {
    let capsule = capsule();
    let attempt = attempt(&release, &app, &capsule);
    let adapter = PinnedConsentRedirect::new(
        FakeAuthority {
            release: Some(release),
            app: Some(app),
        },
        metadata,
        signer,
    );
    adapter.redirect(&attempt, &capsule).await
}

fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap();
            decoded.push(u8::from_str_radix(hex, 16).unwrap());
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).unwrap()
}

fn query(url: &str) -> BTreeMap<String, String> {
    let (base, query) = url.split_once('?').expect("query");
    assert_eq!(base, AUTHORIZE);
    query
        .split('&')
        .map(|pair| {
            let (key, value) = pair.split_once('=').expect("pair");
            (decode(key), decode(value))
        })
        .collect()
}

#[tokio::test]
async fn builds_the_declared_authorization_url_from_pinned_authorities() {
    let release = release(definition());
    let app = app(&release);
    let signer = RecordingSigner::new("signed-state");
    let redirect = redirect_with(release, app, metadata(), signer.clone())
        .await
        .expect("redirect");
    let parameters = query(&redirect.authorization_url);

    assert_eq!(parameters.get("response_type").map(String::as_str), Some("code"));
    assert_eq!(parameters.get("client_id").map(String::as_str), Some("client"));
    assert_eq!(parameters.get("redirect_uri").map(String::as_str), Some(CALLBACK));
    assert_eq!(parameters.get("scope").map(String::as_str), Some("read write"));
    assert_eq!(parameters.get("state").map(String::as_str), Some("signed-state"));
    let challenge = "c".repeat(43);
    assert_eq!(
        parameters.get("code_challenge").map(String::as_str),
        Some(challenge.as_str())
    );
    assert_eq!(
        parameters.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert_eq!(parameters.get("audience").map(String::as_str), Some("api"));
    assert!(!parameters.contains_key("resource"));
    assert_eq!(redirect.expires_at.as_option().cloned(), Some(expiry()));

    let claims = signer.claims.lock().unwrap();
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].attempt_id.value, "attempt");
    assert_eq!(claims[0].nonce_id.value, "nonce");
    assert_eq!(claims[0].audience.environment, "test");
    assert_eq!(claims[0].audience.callback_host, "console.example.invalid");
    assert_eq!(claims[0].signing_key_version.value, 3);
    assert_eq!(claims[0].expires_at, expiry());
}

#[tokio::test]
async fn encodes_fixed_parameters_once_and_uses_the_release_separator() {
    let mut definition = definition();
    let mut oauth = definition.oauth.as_option().cloned().unwrap();
    oauth.scope_separator = catalog_v1::ScopeSeparator::Comma.into();
    oauth.request_parameters = catalog_v1::OAuthRequestParameters {
        authorization: vec![catalog_v1::OAuthFixedParameter {
            key: "audience".to_owned(),
            value: "a b&c".to_owned(),
        }],
        ..Default::default()
    }
    .into();
    definition.oauth = oauth.into();
    let release = release(definition);
    let app = app(&release);

    let redirect = redirect_with(release, app, metadata(), RecordingSigner::new("state"))
        .await
        .expect("redirect");
    let parameters = query(&redirect.authorization_url);

    assert_eq!(parameters.get("scope").map(String::as_str), Some("read,write"));
    assert_eq!(parameters.get("audience").map(String::as_str), Some("a b&c"));
}

#[tokio::test]
async fn refuses_a_reserved_authorization_parameter_collision() {
    let mut definition = definition();
    let mut oauth = definition.oauth.as_option().cloned().unwrap();
    oauth.request_parameters = catalog_v1::OAuthRequestParameters {
        authorization: vec![catalog_v1::OAuthFixedParameter {
            key: "state".to_owned(),
            value: "attacker".to_owned(),
        }],
        ..Default::default()
    }
    .into();
    definition.oauth = oauth.into();
    let release = release(definition);
    let app = app(&release);

    let error = redirect_with(release, app, metadata(), RecordingSigner::new("state"))
        .await
        .expect_err("collision");

    assert!(matches!(error, ConsentRedirectError::ParameterCollision(key) if key == "state"));
}

#[tokio::test]
async fn refuses_an_untrusted_environment_or_registered_redirect() {
    let release = release(definition());
    let app = app(&release);
    let wrong_environment = StaticAuthorizationMetadata::new(AuthorizationMetadata {
        environment: "test".to_owned(),
        callback_uri: "https://attacker.example/callback".to_owned(),
    });
    let error = redirect_with(
        release.clone(),
        app.clone(),
        wrong_environment,
        RecordingSigner::new("state"),
    )
    .await
    .expect_err("environment redirect");
    assert!(matches!(error, ConsentRedirectError::UntrustedRedirect));

    let mut wrong_app = app;
    let apps_v1::provider_app_kind::Kind::OauthClient(client) = wrong_app
        .kind
        .as_option_mut()
        .and_then(|kind| kind.kind.as_mut())
        .expect("client")
    else {
        panic!("oauth client");
    };
    client.redirect_uris = vec!["https://attacker.example/callback".to_owned()];
    let error = redirect_with(release, wrong_app, metadata(), RecordingSigner::new("state"))
        .await
        .expect_err("registered redirect");
    assert!(matches!(error, ConsentRedirectError::UntrustedRedirect));
}

#[tokio::test]
async fn refuses_an_authorization_endpoint_outside_the_release_egress_hosts() {
    let mut definition = definition();
    let mut oauth = definition.oauth.as_option().cloned().unwrap();
    let Some(catalog_v1::o_auth_profile::Endpoints::Declared(endpoints)) = oauth.endpoints.as_mut() else {
        panic!("declared endpoints");
    };
    endpoints.authorization_url = Some("https://attacker.example/authorize".to_owned());
    oauth.endpoints = Some(catalog_v1::o_auth_profile::Endpoints::Declared(endpoints.clone()));
    definition.oauth = oauth.into();
    let release = release(definition);
    let app = app(&release);

    let error = redirect_with(release, app, metadata(), RecordingSigner::new("state"))
        .await
        .expect_err("untrusted endpoint");

    assert!(matches!(error, ConsentRedirectError::UntrustedEndpoint));
}

#[tokio::test]
async fn refuses_a_release_whose_committed_bytes_do_not_match_the_pin() {
    let release = release(definition());
    let app = app(&release);
    let mut tampered = release.clone();
    tampered.definition_bytes = definition().encode_to_vec();
    tampered.definition_bytes.push(0);
    let capsule = capsule();
    let attempt = attempt(&release, &app, &capsule);
    let adapter = PinnedConsentRedirect::new(
        FakeAuthority {
            release: Some(tampered),
            app: Some(app),
        },
        metadata(),
        RecordingSigner::new("state"),
    );

    let error = adapter.redirect(&attempt, &capsule).await.expect_err("pin");

    assert!(matches!(error, ConsentRedirectError::ReleasePinMismatch));
}

#[tokio::test]
async fn refuses_blocked_releases_and_inactive_apps() {
    let mut blocked = release(definition());
    blocked.standing = catalog_v1::ConnectorReleaseStanding::Blocked.into();
    let blocked_app = app(&blocked);
    let error = redirect_with(blocked, blocked_app, metadata(), RecordingSigner::new("state"))
        .await
        .expect_err("blocked");
    assert!(matches!(error, ConsentRedirectError::ReleaseNotUsable));

    let active_release = release(definition());
    let mut inactive = app(&active_release);
    inactive.lifecycle = apps_v1::ProviderAppLifecycle::Disabled.into();
    let error = redirect_with(active_release, inactive, metadata(), RecordingSigner::new("state"))
        .await
        .expect_err("inactive");
    assert!(matches!(error, ConsentRedirectError::ProviderAppNotUsable));
}

#[tokio::test]
async fn refuses_non_s256_capsules_and_pkce_exemption_profiles() {
    let s256_release = release(definition());
    let s256_app = app(&s256_release);
    let mut plain = capsule();
    plain.code_challenge_method = "plain".to_owned();
    let attempt = attempt(&s256_release, &s256_app, &plain);
    let adapter = PinnedConsentRedirect::new(
        FakeAuthority {
            release: Some(s256_release),
            app: Some(s256_app),
        },
        metadata(),
        RecordingSigner::new("state"),
    );
    let error = adapter.redirect(&attempt, &plain).await.expect_err("capsule");
    assert!(matches!(
        error,
        ConsentRedirectError::InconsistentAttempt("pkce challenge")
    ));

    let mut definition = definition();
    let mut oauth = definition.oauth.as_option().cloned().unwrap();
    oauth.pkce = catalog_v1::PkceRequirement::ConfidentialClientExemption.into();
    definition.oauth = oauth.into();
    let exemption_release = release(definition);
    let exemption_app = app(&exemption_release);
    let error = redirect_with(
        exemption_release,
        exemption_app,
        metadata(),
        RecordingSigner::new("state"),
    )
    .await
    .expect_err("pkce profile");
    assert!(matches!(error, ConsentRedirectError::UnsupportedProfile("pkce")));
}

#[tokio::test]
async fn refuses_scopes_outside_the_release_review() {
    let release = release(definition());
    let app = app(&release);
    let capsule = capsule();
    let mut attempt = attempt(&release, &app, &capsule);
    attempt.request.as_option_mut().unwrap().authority = attempts_v1::RequestedAuthority {
        required_scopes: vec![scope("read")],
        optional_scopes: vec![scope("admin")],
    }
    .into();
    let adapter = PinnedConsentRedirect::new(
        FakeAuthority {
            release: Some(release),
            app: Some(app),
        },
        metadata(),
        RecordingSigner::new("state"),
    );

    let error = adapter.redirect(&attempt, &capsule).await.expect_err("scope");

    assert!(matches!(
        error,
        ConsentRedirectError::UnsupportedProfile("requested scopes")
    ));
}

#[tokio::test]
async fn refuses_to_downgrade_an_mcp_only_release_to_plain_oauth() {
    let mut definition = definition();
    definition.authentication_methods = vec![catalog_v1::AuthenticationMethod::McpOauth.into()];
    definition.mcp = catalog_v1::McpProfile {
        specification_revision: types::McpSpecificationRevision {
            value: "2026-07-28".to_owned(),
        }
        .into(),
        per_connection_server_url: false,
        executor_profiles: Vec::new(),
    }
    .into();
    let release = release(definition);
    let app = app(&release);
    let capsule = capsule();
    let attempt = attempt(&release, &app, &capsule);
    let adapter = PinnedConsentRedirect::new(
        FakeAuthority {
            release: Some(release),
            app: Some(app),
        },
        metadata(),
        RecordingSigner::new("state"),
    );

    let error = adapter.redirect(&attempt, &capsule).await.expect_err("resource");

    assert!(matches!(error, ConsentRedirectError::InconsistentAttempt("resource")));
}

#[tokio::test]
async fn builds_a_discovered_mcp_redirect_from_the_pinned_snapshot() {
    let metadata_bytes = format!(
        r#"{{"issuer":"{ISSUER}","authorization_endpoint":"https://mcp-auth.example.invalid/authorize","token_endpoint":"https://mcp-auth.example.invalid/token","code_challenge_methods_supported":["S256"],"authorization_response_iss_parameter_supported":true}}"#
    )
    .into_bytes();
    let metadata_digest = types::Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256::digest(&metadata_bytes).to_vec(),
    };
    let mut definition = definition();
    definition.authentication_methods = vec![catalog_v1::AuthenticationMethod::McpOauth.into()];
    definition.egress_hosts = Vec::new();
    definition.mcp = catalog_v1::McpProfile {
        specification_revision: types::McpSpecificationRevision {
            value: "2026-07-28".to_owned(),
        }
        .into(),
        per_connection_server_url: true,
        executor_profiles: Vec::new(),
    }
    .into();
    let mut oauth = definition.oauth.as_option().cloned().unwrap();
    oauth.endpoints = Some(catalog_v1::o_auth_profile::Endpoints::Discovered(Box::default()));
    definition.oauth = oauth.into();
    let release = release(definition);
    let mut app = app(&release);
    let apps_v1::provider_app_kind::Kind::OauthClient(client) = app
        .kind
        .as_option_mut()
        .and_then(|kind| kind.kind.as_mut())
        .expect("client")
    else {
        panic!("oauth client");
    };
    client.discovery_snapshot_digest = metadata_digest.clone().into();
    app.discovery = apps_v1::AuthorizationServerDiscovery {
        snapshot: types::DiscoverySnapshot {
            metadata: metadata_bytes,
            digest: metadata_digest.clone().into(),
            fetched_at: expiry().into(),
            specification_revision: types::McpSpecificationRevision {
                value: "2026-07-28".to_owned(),
            }
            .into(),
            issuer: issuer().into(),
        }
        .into(),
        endpoint_origins: vec![EgressHost {
            host: "mcp-auth.example.invalid".to_owned(),
            port: 443,
        }],
    }
    .into();
    let capsule = capsule();
    let mut attempt = attempt(&release, &app, &capsule);
    let request = attempt.request.as_option_mut().unwrap();
    request.resource = types::CanonicalResourceUri {
        value: "https://mcp.example.invalid/mcp".to_owned(),
    }
    .into();
    request.response_issuer_required = true;
    request.discovery = attempts_v1::DiscoveryPin {
        authorization_server_metadata_digest: metadata_digest.into(),
        protected_resource_metadata_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: vec![9; 32],
        }
        .into(),
    }
    .into();
    let routes = PinnedConsentRoutes::new(
        FakeAuthority {
            release: Some(release.clone()),
            app: Some(app.clone()),
        },
        metadata(),
    );
    let origin = routes
        .exchange_origin(&attempt, None)
        .await
        .expect("lookup")
        .expect("origin");
    assert_eq!(origin.host, "mcp-auth.example.invalid");
    assert_eq!(origin.port, 443);
    let adapter = PinnedConsentRedirect::new(
        FakeAuthority {
            release: Some(release),
            app: Some(app),
        },
        metadata(),
        RecordingSigner::new("state"),
    );

    let redirect = adapter.redirect(&attempt, &capsule).await.expect("redirect");
    let (base, query) = redirect.authorization_url.split_once('?').expect("query");
    assert_eq!(base, "https://mcp-auth.example.invalid/authorize");
    let parameters = query
        .split('&')
        .map(|pair| {
            let (key, value) = pair.split_once('=').expect("pair");
            (decode(key), decode(value))
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        parameters.get("resource").map(String::as_str),
        Some("https://mcp.example.invalid/mcp")
    );
}

#[tokio::test]
async fn refuses_discovered_metadata_without_s256_or_with_the_wrong_issuer() {
    let metadata_bytes = r#"{"issuer":"https://attacker.example","authorization_endpoint":"https://mcp-auth.example.invalid/authorize","code_challenge_methods_supported":["plain"]}"#.to_owned().into_bytes();
    let metadata_digest = types::Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256::digest(&metadata_bytes).to_vec(),
    };
    let mut definition = definition();
    definition.mcp = catalog_v1::McpProfile {
        specification_revision: types::McpSpecificationRevision {
            value: "2026-07-28".to_owned(),
        }
        .into(),
        per_connection_server_url: true,
        executor_profiles: Vec::new(),
    }
    .into();
    let mut oauth = definition.oauth.as_option().cloned().unwrap();
    oauth.endpoints = Some(catalog_v1::o_auth_profile::Endpoints::Discovered(Box::default()));
    definition.oauth = oauth.into();
    let release = release(definition);
    let mut app = app(&release);
    let apps_v1::provider_app_kind::Kind::OauthClient(client) = app
        .kind
        .as_option_mut()
        .and_then(|kind| kind.kind.as_mut())
        .expect("client")
    else {
        panic!("oauth client");
    };
    client.discovery_snapshot_digest = metadata_digest.clone().into();
    app.discovery = apps_v1::AuthorizationServerDiscovery {
        snapshot: types::DiscoverySnapshot {
            metadata: metadata_bytes,
            digest: metadata_digest.clone().into(),
            fetched_at: expiry().into(),
            specification_revision: types::McpSpecificationRevision {
                value: "2026-07-28".to_owned(),
            }
            .into(),
            issuer: issuer().into(),
        }
        .into(),
        endpoint_origins: vec![EgressHost {
            host: "mcp-auth.example.invalid".to_owned(),
            port: 443,
        }],
    }
    .into();
    let capsule = capsule();
    let mut attempt = attempt(&release, &app, &capsule);
    let request = attempt.request.as_option_mut().unwrap();
    request.resource = types::CanonicalResourceUri {
        value: "https://mcp.example.invalid/mcp".to_owned(),
    }
    .into();
    request.discovery = attempts_v1::DiscoveryPin {
        authorization_server_metadata_digest: metadata_digest.into(),
        protected_resource_metadata_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: vec![9; 32],
        }
        .into(),
    }
    .into();
    let adapter = PinnedConsentRedirect::new(
        FakeAuthority {
            release: Some(release),
            app: Some(app),
        },
        metadata(),
        RecordingSigner::new("state"),
    );

    let error = adapter.redirect(&attempt, &capsule).await.expect_err("metadata");

    assert!(matches!(error, ConsentRedirectError::ProviderAppPinMismatch));
}

#[tokio::test]
async fn refuses_a_capsule_that_belongs_to_another_attempt() {
    let release = release(definition());
    let app = app(&release);
    let capsule = capsule();
    let mut attempt = attempt(&release, &app, &capsule);
    attempt.capsule_ref = SecretRef { id: "b".repeat(43) }.into();
    let adapter = PinnedConsentRedirect::new(
        FakeAuthority {
            release: Some(release),
            app: Some(app),
        },
        metadata(),
        RecordingSigner::new("state"),
    );

    let error = adapter.redirect(&attempt, &capsule).await.expect_err("capsule");

    assert!(matches!(error, ConsentRedirectError::InconsistentAttempt("capsule")));
}

#[tokio::test]
async fn a_deprecated_release_can_finish_an_existing_reconnect_only() {
    let mut release = release(definition());
    release.standing = catalog_v1::ConnectorReleaseStanding::Deprecated.into();
    let app = app(&release);
    let capsule = capsule();
    let mut attempt = attempt(&release, &app, &capsule);
    let adapter = PinnedConsentRedirect::new(
        FakeAuthority {
            release: Some(release.clone()),
            app: Some(app.clone()),
        },
        metadata(),
        RecordingSigner::new("state"),
    );

    let error = adapter.redirect(&attempt, &capsule).await.expect_err("new");
    assert!(matches!(error, ConsentRedirectError::ReleaseNotUsable));

    attempt.target.as_option_mut().unwrap().reconnect = attempts_v1::Reconnect {
        expected_authorization_generation: 1,
        expected_fingerprint: Default::default(),
    }
    .into();
    let redirect = adapter.redirect(&attempt, &capsule).await.expect("reconnect");
    assert!(redirect.authorization_url.starts_with(AUTHORIZE));
}

#[tokio::test]
async fn a_missing_authority_or_metadata_source_fails_closed() {
    let base_release = release(definition());
    let base_app = app(&base_release);
    let capsule = capsule();
    let attempt = attempt(&base_release, &base_app, &capsule);
    let adapter = PinnedConsentRedirect::new(
        FakeAuthority {
            release: None,
            app: Some(base_app.clone()),
        },
        metadata(),
        RecordingSigner::new("state"),
    );
    let error = adapter.redirect(&attempt, &capsule).await.expect_err("release");
    assert!(matches!(error, ConsentRedirectError::ReleaseNotAvailable));

    struct FailingMetadata;
    impl AuthorizationMetadataSource for FailingMetadata {
        type Error = Infallible;

        async fn authorization_metadata(
            &self,
            _app: &types::ProviderAppRef,
        ) -> Result<AuthorizationMetadata, Self::Error> {
            Ok(AuthorizationMetadata {
                environment: "test".to_owned(),
                callback_uri: "not a uri".to_owned(),
            })
        }
    }
    let adapter = PinnedConsentRedirect::new(
        FakeAuthority {
            release: Some(base_release),
            app: Some(base_app),
        },
        FailingMetadata,
        RecordingSigner::new("state"),
    );
    let error = adapter.redirect(&attempt, &capsule).await.expect_err("metadata");
    assert!(matches!(error, ConsentRedirectError::UntrustedRedirect));
}

fn discovery_snapshot(metadata: Vec<u8>) -> (types::Digest, apps_v1::AuthorizationServerDiscovery) {
    let digest = types::Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256::digest(&metadata).to_vec(),
    };
    let discovery = apps_v1::AuthorizationServerDiscovery {
        snapshot: types::DiscoverySnapshot {
            metadata,
            digest: digest.clone().into(),
            fetched_at: expiry().into(),
            specification_revision: types::McpSpecificationRevision {
                value: "2026-07-28".to_owned(),
            }
            .into(),
            issuer: issuer().into(),
        }
        .into(),
        endpoint_origins: vec![EgressHost {
            host: "issuer.example.invalid".to_owned(),
            port: 443,
        }],
    };
    (digest, discovery)
}

#[tokio::test]
async fn a_metadata_document_client_uses_its_document_url_as_the_client_id() {
    let release = release(definition());
    let (digest, discovery) = discovery_snapshot(br#"{"issuer":"https://issuer.example.invalid"}"#.to_vec());
    let app = ProviderApp {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        origin: apps_v1::ProviderAppOrigin::PlatformManaged.into(),
        connector_id: release
            .resource_parent
            .as_option()
            .and_then(|parent| parent.connector_id.as_option())
            .cloned()
            .into(),
        issuer: issuer().into(),
        lifecycle: apps_v1::ProviderAppLifecycle::Active.into(),
        kind: apps_v1::ProviderAppKind {
            kind: Some(apps_v1::provider_app_kind::Kind::ClientIdMetadataDocument(Box::new(
                apps_v1::ClientIdMetadataDocumentApp {
                    document_url: "https://console.example.invalid/client.json".to_owned(),
                    client_authentication_method: types::ClientAuthenticationMethod::None.into(),
                    issuer: issuer().into(),
                    discovery_snapshot_digest: digest.into(),
                    ..Default::default()
                },
            ))),
        }
        .into(),
        discovery: discovery.into(),
        resource_parent: types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Platform(Box::new(
                types::PlatformResourceParent {},
            ))),
        }
        .into(),
        ..Default::default()
    };

    let redirect = redirect_with(release, app, metadata(), RecordingSigner::new("state"))
        .await
        .expect("redirect");
    let parameters = query(&redirect.authorization_url);

    assert_eq!(
        parameters.get("client_id").map(String::as_str),
        Some("https://console.example.invalid/client.json")
    );
}

fn registered_app(
    release: &ConnectorRelease,
    digest: types::Digest,
    discovery: apps_v1::AuthorizationServerDiscovery,
) -> ProviderApp {
    ProviderApp {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        origin: apps_v1::ProviderAppOrigin::DynamicallyRegistered.into(),
        connector_id: release
            .resource_parent
            .as_option()
            .and_then(|parent| parent.connector_id.as_option())
            .cloned()
            .into(),
        issuer: issuer().into(),
        lifecycle: apps_v1::ProviderAppLifecycle::Active.into(),
        kind: apps_v1::ProviderAppKind {
            kind: Some(apps_v1::provider_app_kind::Kind::DynamicClient(Box::new(
                apps_v1::DynamicClient {
                    client_id: "dynamic-client".to_owned(),
                    issuer: issuer().into(),
                    discovery_snapshot_digest: digest.into(),
                    client_authentication_method: types::ClientAuthenticationMethod::None.into(),
                    registration_client_uri: apps_v1::RegistrationClientUriHandling::NotIssued.into(),
                    redirect_uris: vec![CALLBACK.to_owned()],
                    ..Default::default()
                },
            ))),
        }
        .into(),
        discovery: discovery.into(),
        resource_parent: app_parent().into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn callback_correlates_an_already_registered_dynamic_client_and_exact_redirect() {
    let mut definition = definition();
    definition.oauth.as_option_mut().unwrap().endpoints =
        Some(catalog_v1::o_auth_profile::Endpoints::Discovered(Box::default()));
    let release = release(definition);
    let (digest, discovery) = discovery_snapshot(
        serde_json::to_vec(&serde_json::json!({
            "issuer": ISSUER,
            "authorization_endpoint": AUTHORIZE,
            "token_endpoint": format!("{ISSUER}/token"),
            "code_challenge_methods_supported": ["S256"]
        }))
        .unwrap(),
    );
    let app = registered_app(&release, digest.clone(), discovery);
    let mut callback_attempt = attempt(&release, &app, &capsule());
    callback_attempt.request.as_option_mut().unwrap().discovery = attempts_v1::DiscoveryPin {
        authorization_server_metadata_digest: digest.into(),
        protected_resource_metadata_digest: Default::default(),
    }
    .into();
    let routes = PinnedConsentRoutes::new(
        FakeAuthority {
            release: Some(release),
            app: Some(app),
        },
        metadata(),
    );
    for returned in [None, Some("dynamic-client")] {
        let origin = routes
            .exchange_origin(&callback_attempt, returned)
            .await
            .expect("lookup")
            .expect("origin");
        assert_eq!(origin.host, "issuer.example.invalid");
        assert_eq!(origin.port, 443);
    }
    for other in ["dynamic_agent_client", "other-client", "DYNAMIC-CLIENT"] {
        assert!(
            routes
                .exchange_origin(&callback_attempt, Some(other))
                .await
                .expect("lookup")
                .is_none()
        );
    }
    callback_attempt
        .request
        .as_option_mut()
        .unwrap()
        .redirect_uri
        .as_option_mut()
        .unwrap()
        .value = "https://other.example.invalid/callback".into();
    assert!(
        routes
            .exchange_origin(&callback_attempt, Some("dynamic-client"))
            .await
            .expect("lookup")
            .is_none()
    );
}

#[tokio::test]
async fn a_dynamic_client_uses_its_registered_redirect() {
    let release = release(definition());
    let (digest, discovery) = discovery_snapshot(br#"{"issuer":"https://issuer.example.invalid"}"#.to_vec());
    let app = registered_app(&release, digest, discovery);
    let redirect = redirect_with(release, app, metadata(), RecordingSigner::new("state"))
        .await
        .expect("redirect");
    let parameters = query(&redirect.authorization_url);

    assert_eq!(parameters.get("client_id").map(String::as_str), Some("dynamic-client"));
}

#[tokio::test]
async fn refuses_a_grant_client_for_browser_consent() {
    let release = release(definition());
    let app = ProviderApp {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        origin: apps_v1::ProviderAppOrigin::CustomerSupplied.into(),
        connector_id: release
            .resource_parent
            .as_option()
            .and_then(|parent| parent.connector_id.as_option())
            .cloned()
            .into(),
        issuer: issuer().into(),
        lifecycle: apps_v1::ProviderAppLifecycle::Active.into(),
        kind: apps_v1::ProviderAppKind {
            kind: Some(apps_v1::provider_app_kind::Kind::GrantClient(Box::new(
                apps_v1::GrantClientApp {
                    client_id: "grant-client".to_owned(),
                    issuer: issuer().into(),
                    ..Default::default()
                },
            ))),
        }
        .into(),
        resource_parent: app_parent().into(),
        ..Default::default()
    };

    let error = redirect_with(release, app, metadata(), RecordingSigner::new("state"))
        .await
        .expect_err("grant client");

    assert!(matches!(error, ConsentRedirectError::UnsupportedProfile("app kind")));
}

#[tokio::test]
async fn refuses_scopes_above_the_app_ceiling() {
    let release = release(definition());
    let mut app = app(&release);
    let apps_v1::provider_app_kind::Kind::OauthClient(client) = app
        .kind
        .as_option_mut()
        .and_then(|kind| kind.kind.as_mut())
        .expect("client")
    else {
        panic!("oauth client");
    };
    client.scope_ceiling = vec![scope("read")];

    let error = redirect_with(release, app, metadata(), RecordingSigner::new("state"))
        .await
        .expect_err("ceiling");

    assert!(matches!(
        error,
        ConsentRedirectError::UnsupportedProfile("scope ceiling")
    ));
}

#[tokio::test]
async fn a_state_signer_failure_is_typed() {
    struct FailingSigner;
    impl ConsentStateSigner for FailingSigner {
        type Error = ConsentRedirectError;

        async fn sign_state(&self, _claims: ConsentStateClaims) -> Result<String, Self::Error> {
            Err(ConsentRedirectError::StateSigning)
        }
    }

    let release = release(definition());
    let app = app(&release);
    let capsule = capsule();
    let attempt = attempt(&release, &app, &capsule);
    let adapter = PinnedConsentRedirect::new(
        FakeAuthority {
            release: Some(release),
            app: Some(app),
        },
        metadata(),
        FailingSigner,
    );

    let error = adapter.redirect(&attempt, &capsule).await.expect_err("signer");

    assert!(matches!(error, ConsentRedirectError::StateSigning));
}

#[tokio::test]
async fn callback_resolves_the_token_origin_only_from_the_committed_release() {
    let mut definition = definition();
    let oauth = definition.oauth.as_option_mut().expect("profile");
    let Some(catalog_v1::o_auth_profile::Endpoints::Declared(endpoints)) = oauth.endpoints.as_mut() else {
        panic!("declared endpoints");
    };
    endpoints.exchange_url = "https://exchange.example.invalid:9443/token".into();
    definition.egress_hosts.push(EgressHost {
        host: "exchange.example.invalid".into(),
        port: 9443,
    });
    let release = release(definition);
    let app = app(&release);
    let mut attempt = attempt(&release, &app, &capsule());
    let routes = PinnedConsentRoutes::new(
        FakeAuthority {
            release: Some(release),
            app: Some(app),
        },
        metadata(),
    );
    let origin = routes
        .exchange_origin(&attempt, Some("client"))
        .await
        .expect("lookup")
        .expect("origin");
    assert_eq!(origin.host, "exchange.example.invalid");
    assert_eq!(origin.port, 9443);
    attempt
        .target
        .as_option_mut()
        .unwrap()
        .connector_release
        .as_option_mut()
        .unwrap()
        .definition_digest
        .as_option_mut()
        .unwrap()
        .value[0] ^= 1;
    assert!(
        routes
            .exchange_origin(&attempt, Some("client"))
            .await
            .expect("lookup")
            .is_none()
    );
}
