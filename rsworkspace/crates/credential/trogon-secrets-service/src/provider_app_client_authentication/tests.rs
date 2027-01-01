use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::{Arc, Mutex, PoisonError};

use buffa::MessageField;
use nkeys::KeyPair;
use trogon_credential_domain::{
    AuditCorrelationId, CredentialIdentity, CredentialKind as StoreKind, CredentialOwnerId, CredentialRef,
    CredentialScope, CredentialVersion, SourceKind,
};
use trogon_secret_store::{SecretMaterial, SecretStoreCorrelatedGet, SecretStoreError};
use trogon_std::SecretString;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ClientAuthenticationMethod, ConnectorReleaseId, ConnectorReleaseParent, ConnectorReleaseRef, CredentialOperationId,
    CredentialResourceParent, Digest, Issuer, ProviderAppId, ProviderAppParent, ProviderAppRef, provider_app_parent,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::authorization_attempts::v1alpha1::{AuthorizationRequest, RedirectUri};
use trogonai_connections_proto::catalog::v1alpha1::{
    AuthenticationMethod, ConnectorDefinition, ConnectorReleaseStanding, OAuthEndpoints, OAuthFixedParameter,
    OAuthProfile, OAuthRequestParameters, PkceRequirement, ScopeNormalization, ScopeOmission, ScopeSeparator,
    o_auth_profile,
};
use trogonai_connections_proto::provider_apps::v1alpha1::{
    GrantClientApp, OAuthClientApp, ProviderAppKind, ProviderAppLifecycle, grant_client_app, provider_app_kind,
};
use trogonai_credential_broker_proto::v1alpha1::AcquisitionRef;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::state::v1alpha1::Credential;
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialKind, CredentialLifecycle, CredentialPurpose, CredentialSubject, credential_subject,
};

use crate::authorization_code_custody::{CodeExchangeProfileSource, ProfileSourceError};
use crate::broker::admission::{
    AdmissionError, AppObservation, ConnectionHistory, ConnectionObservation, ReleaseObservation,
};
use crate::broker::custody_admission::CustodyCredentialHistory;
use crate::broker::ports::{KeyPolicy, KeyPolicyDecision, KeyPolicyRequest};
use crate::broker_material::{
    ClientAuthenticationRequest, ClientAuthenticationSource, KeyPolicyError, RefreshAppFacts, RefreshAppSource,
    RefreshProfileError,
};
use crate::provider_grants::{ClientAuthentication, TokenEndpoint};

use super::credentials::credential_parent;
use super::*;

const ISSUER: &str = "https://linear.app";
const TOKEN_ENDPOINT: &str = "https://api.linear.app/oauth/token";

fn secret_ref(byte: char) -> SecretRef {
    SecretRef {
        id: byte.to_string().repeat(43),
    }
}

fn app_ref() -> ProviderAppRef {
    ProviderAppRef {
        provider_app_id: MessageField::some(ProviderAppId {
            value: "linear-app".to_owned(),
        }),
        resource_parent: MessageField::some(ProviderAppParent {
            scope: Some(provider_app_parent::Scope::Project(Box::new(
                trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProjectResourceParent {
                    project_id: MessageField::some(
                        trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId {
                            value: "project".to_owned(),
                        },
                    ),
                },
            ))),
        }),
    }
}

#[tokio::test]
async fn authoritative_provider_app_credentials_use_the_exact_app_namespace() {
    struct History {
        records: Vec<Credential>,
        reads: Arc<Mutex<Vec<CredentialResourceParent>>>,
    }

    impl CustodyCredentialHistory for History {
        type Error = Infallible;

        async fn load(
            &self,
            parent: &CredentialResourceParent,
            secret_ref: &SecretRef,
        ) -> Result<Option<Credential>, Self::Error> {
            self.reads.lock().unwrap().push(parent.clone());
            Ok(self
                .records
                .iter()
                .find(|record| {
                    record.resource_parent.as_option() == Some(parent)
                        && record.secret_ref.as_option() == Some(secret_ref)
                })
                .cloned())
        }
    }

    let project_app = app_ref();
    let platform_app = ProviderAppRef {
        resource_parent: ProviderAppParent {
            scope: Some(provider_app_parent::Scope::Platform(Box::default())),
        }
        .into(),
        ..project_app.clone()
    };
    let project = credential_parent(&project_app).unwrap();
    let platform = credential_parent(&platform_app).unwrap();
    let secret = secret_ref('b');
    let records = [(&project_app, &project, 2), (&platform_app, &platform, 3)]
        .into_iter()
        .map(|(owner, parent, version)| Credential {
            secret_ref: secret.clone().into(),
            resource_parent: parent.clone().into(),
            subject: CredentialSubject {
                subject: Some(credential_subject::Subject::ProviderApp(Box::new(owner.clone()))),
            }
            .into(),
            current_version: SecretVersionRef {
                secret: secret.clone().into(),
                version,
            }
            .into(),
            ..Default::default()
        })
        .collect();
    let reads = Arc::new(Mutex::new(Vec::new()));
    let credentials = AuthoritativeProviderAppCredentials::new(History {
        records,
        reads: Arc::clone(&reads),
    });

    assert_eq!(
        credentials
            .load(&project_app, &secret)
            .await
            .unwrap()
            .unwrap()
            .current_version
            .version,
        2
    );
    assert_eq!(
        credentials
            .load(&platform_app, &secret)
            .await
            .unwrap()
            .unwrap()
            .current_version
            .version,
        3
    );

    let other_app = ProviderAppRef {
        provider_app_id: ProviderAppId {
            value: "other-app".to_owned(),
        }
        .into(),
        ..project_app
    };
    assert!(credentials.load(&other_app, &secret).await.unwrap().is_none());
    assert!(
        credentials
            .load(&ProviderAppRef::default(), &secret)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(*reads.lock().unwrap(), [project.clone(), platform, project]);
}

fn release_ref() -> ConnectorReleaseRef {
    ConnectorReleaseRef {
        release_id: MessageField::some(ConnectorReleaseId {
            value: "linear-v1".to_owned(),
        }),
        definition_digest: MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: vec![7; 32],
        }),
        resource_parent: MessageField::some(ConnectorReleaseParent {
            connector_id: MessageField::some(
                trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectorId {
                    value: "linear".to_owned(),
                },
            ),
        }),
    }
}

fn app_kind(method: ClientAuthenticationMethod) -> ProviderAppKind {
    let (client_secret, signing_key) = match method {
        ClientAuthenticationMethod::ClientSecretBasic | ClientAuthenticationMethod::ClientSecretPost => {
            (MessageField::some(secret_ref('b')), MessageField::default())
        }
        ClientAuthenticationMethod::PrivateKeyJwt => (MessageField::default(), MessageField::some(secret_ref('b'))),
        _ => (MessageField::default(), MessageField::default()),
    };
    ProviderAppKind {
        kind: Some(provider_app_kind::Kind::OauthClient(Box::new(OAuthClientApp {
            client_id: "linear-client".to_owned(),
            client_authentication_method: method.into(),
            client_secret,
            signing_key,
            redirect_uris: vec!["https://console.example.invalid/oauth/callback".to_owned()],
            scope_ceiling: Vec::new(),
            issuer: MessageField::some(Issuer {
                value: ISSUER.to_owned(),
            }),
            discovery_snapshot_digest: MessageField::default(),
        }))),
    }
}

fn app_facts(method: ClientAuthenticationMethod) -> RefreshAppFacts {
    RefreshAppFacts {
        app_ref: app_ref(),
        lifecycle: ProviderAppLifecycle::Active,
        issuer: Issuer {
            value: ISSUER.to_owned(),
        },
        kind: Some(app_kind(method)),
        discovery: None,
        stream_revision: 3,
    }
}

fn credential(kind: CredentialKind) -> ProviderAppCredential {
    ProviderAppCredential {
        secret_ref: secret_ref('b'),
        kind,
        purpose: CredentialPurpose::Live,
        lifecycle: CredentialLifecycle::Active,
        current_version: SecretVersionRef {
            secret: MessageField::some(secret_ref('b')),
            version: 7,
        },
        subject: CredentialSubject {
            subject: Some(credential_subject::Subject::ProviderApp(Box::new(app_ref()))),
        },
        resource_parent: credential_parent(&app_ref()).expect("parent"),
        unsettled_refresh: false,
    }
}

fn store_ref(version: u64) -> CredentialRef {
    let identity = CredentialIdentity::derive(
        CredentialScope::source(CredentialOwnerId::new("tenant").expect("owner"), SourceKind::Linear),
        StoreKind::SecretToken,
    );
    CredentialRef::new(identity, CredentialVersion::new(version).expect("version"))
}

fn binding() -> ProviderAppStoreBinding {
    ProviderAppStoreBinding {
        secret_ref: secret_ref('b'),
        store_ref: store_ref(7),
    }
}

fn key_policy_request() -> KeyPolicyRequest {
    KeyPolicyRequest {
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
        correlation_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::AuditCorrelationId {
            value: "audit-1".to_owned(),
        },
    }
}

fn request(method: ClientAuthenticationMethod) -> ClientAuthenticationRequest {
    ClientAuthenticationRequest {
        app_ref: app_ref(),
        client_id: "linear-client".to_owned(),
        method,
        credential_ref: secret_ref('b'),
        credential_kind: if method == ClientAuthenticationMethod::PrivateKeyJwt {
            CredentialKind::PrivateKey
        } else {
            CredentialKind::ClientSecret
        },
        token_endpoint: TokenEndpoint::parse(TOKEN_ENDPOINT).expect("endpoint"),
        issuer: ISSUER.to_owned(),
        key_policy: key_policy_request(),
    }
}

#[derive(Clone)]
struct FakeApps {
    results: Arc<Mutex<VecDeque<Result<RefreshAppFacts, RefreshProfileError>>>>,
    calls: Arc<Mutex<usize>>,
}

impl FakeApps {
    fn new(results: impl IntoIterator<Item = Result<RefreshAppFacts, RefreshProfileError>>) -> Self {
        Self {
            results: Arc::new(Mutex::new(results.into_iter().collect())),
            calls: Arc::new(Mutex::new(0)),
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl RefreshAppSource for FakeApps {
    async fn app(&self, _reference: &ProviderAppRef) -> Result<RefreshAppFacts, RefreshProfileError> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.results
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or(Err(RefreshProfileError::Unavailable))
    }
}

#[derive(Clone)]
struct FakeCredentials {
    results: Arc<Mutex<VecDeque<Option<ProviderAppCredential>>>>,
    calls: Arc<Mutex<usize>>,
}

impl FakeCredentials {
    fn new(results: impl IntoIterator<Item = Option<ProviderAppCredential>>) -> Self {
        Self {
            results: Arc::new(Mutex::new(results.into_iter().collect())),
            calls: Arc::new(Mutex::new(0)),
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ProviderAppCredentialSource for FakeCredentials {
    type Error = Infallible;

    async fn load(
        &self,
        _app_ref: &ProviderAppRef,
        _credential_ref: &SecretRef,
    ) -> Result<Option<ProviderAppCredential>, Self::Error> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Ok(self
            .results
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or(None))
    }
}

#[derive(Clone)]
struct FakeBindings {
    result: Option<ProviderAppStoreBinding>,
    calls: Arc<Mutex<usize>>,
}

impl FakeBindings {
    fn new(result: Option<ProviderAppStoreBinding>) -> Self {
        Self {
            result,
            calls: Arc::new(Mutex::new(0)),
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ProviderAppStoreBindingSource for FakeBindings {
    type Error = Infallible;

    async fn bind(
        &self,
        _request: &ProviderAppStoreBindingRequest,
    ) -> Result<Option<ProviderAppStoreBinding>, Self::Error> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Ok(self.result.clone())
    }
}

#[derive(Clone)]
struct FakeStore {
    result: Result<SecretMaterial, SecretStoreError>,
    calls: Arc<Mutex<Vec<(CredentialRef, AuditCorrelationId)>>>,
}

impl FakeStore {
    fn new(result: Result<SecretMaterial, SecretStoreError>) -> Self {
        Self {
            result,
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn calls(&self) -> Vec<(CredentialRef, AuditCorrelationId)> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl SecretStoreCorrelatedGet for FakeStore {
    type Error = SecretStoreError;

    async fn get_correlated(
        &self,
        credential: &CredentialRef,
        correlation_id: &AuditCorrelationId,
    ) -> Result<SecretMaterial, Self::Error> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((credential.clone(), correlation_id.clone()));
        self.result.clone()
    }
}

#[derive(Clone)]
struct FakeKeyPolicy {
    results: Arc<Mutex<VecDeque<Result<KeyPolicyDecision, KeyPolicyError>>>>,
    requests: Arc<Mutex<Vec<KeyPolicyRequest>>>,
}

impl FakeKeyPolicy {
    fn new(results: impl IntoIterator<Item = Result<KeyPolicyDecision, KeyPolicyError>>) -> Self {
        Self {
            results: Arc::new(Mutex::new(results.into_iter().collect())),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn requests(&self) -> Vec<KeyPolicyRequest> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl KeyPolicy for FakeKeyPolicy {
    type Error = KeyPolicyError;

    async fn recheck(&self, request: KeyPolicyRequest) -> Result<KeyPolicyDecision, Self::Error> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request);
        self.results
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or(Err(KeyPolicyError::Unavailable))
    }
}

#[derive(Clone)]
struct FakeSigner {
    result: Result<SecretString, ClientAssertionSigningError>,
    requests: Arc<Mutex<Vec<ClientAssertionSigningRequest>>>,
}

impl FakeSigner {
    fn new(result: Result<SecretString, ClientAssertionSigningError>) -> Self {
        Self {
            result,
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn calls(&self) -> usize {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner).len()
    }
}

impl PrivateKeyJwtSigner for FakeSigner {
    async fn sign_assertion(
        &self,
        request: &ClientAssertionSigningRequest,
    ) -> Result<SecretString, ClientAssertionSigningError> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.clone());
        self.result.clone()
    }
}

type TestAuthentication =
    ProviderAppClientAuthentication<FakeApps, FakeCredentials, FakeBindings, FakeStore, FakeKeyPolicy>;

fn authentication(
    apps: FakeApps,
    credentials: FakeCredentials,
    bindings: FakeBindings,
    store: FakeStore,
    key_policy: FakeKeyPolicy,
) -> TestAuthentication {
    ProviderAppClientAuthentication::new(apps, credentials, bindings, store, key_policy)
}

fn eligible() -> Result<KeyPolicyDecision, KeyPolicyError> {
    Ok(KeyPolicyDecision::Eligible)
}

fn secret() -> Result<SecretMaterial, SecretStoreError> {
    Ok(SecretMaterial::Plaintext(
        SecretString::new("linear-client-secret").expect("secret"),
    ))
}

#[test]
fn linear_fixture_uses_client_secret_post() {
    let fixture: serde_json::Value = serde_json::from_slice(include_bytes!(
        "../../../../../../docs/public/connector-fixtures/linear-connector-definition-v1.json"
    ))
    .expect("linear fixture");

    assert_eq!(fixture["oauth"]["clientAuthenticationMethods"], serde_json::json!([3]));
    assert_eq!(fixture["oauth"]["declared"]["issuer"]["value"].as_str(), Some(ISSUER));
    assert_eq!(
        fixture["oauth"]["declared"]["exchangeUrl"].as_str(),
        Some(TOKEN_ENDPOINT)
    );
}

#[tokio::test]
async fn client_secret_post_reads_the_exact_correlated_version() {
    let apps = FakeApps::new(std::iter::repeat_n(
        Ok(app_facts(ClientAuthenticationMethod::ClientSecretPost)),
        2,
    ));
    let credentials = FakeCredentials::new(std::iter::repeat_n(Some(credential(CredentialKind::ClientSecret)), 2));
    let bindings = FakeBindings::new(Some(binding()));
    let store = FakeStore::new(secret());
    let key_policy = FakeKeyPolicy::new([eligible(), eligible(), eligible()]);
    let adapter = authentication(
        apps.clone(),
        credentials.clone(),
        bindings.clone(),
        store.clone(),
        key_policy.clone(),
    );

    let result = adapter
        .authenticate(&request(ClientAuthenticationMethod::ClientSecretPost))
        .await
        .expect("authentication");

    match result {
        ClientAuthentication::ClientSecretPost {
            client_id,
            client_secret,
        } => {
            assert_eq!(client_id, "linear-client");
            assert_eq!(client_secret.as_str(), "linear-client-secret");
        }
        _ => panic!("expected client_secret_post"),
    }
    let calls = store.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, store_ref(7));
    assert_eq!(calls[0].1.as_str(), "audit-1");
    assert_eq!(apps.calls(), 2);
    assert_eq!(credentials.calls(), 2);
    assert_eq!(bindings.calls(), 1);
    let key_requests = key_policy.requests();
    assert_eq!(key_requests.len(), 3);
    assert!(key_requests.iter().all(|request| request.credential_generation == 7));
}

#[tokio::test]
async fn client_secret_basic_is_supported() {
    let apps = FakeApps::new(std::iter::repeat_n(
        Ok(app_facts(ClientAuthenticationMethod::ClientSecretBasic)),
        2,
    ));
    let credentials = FakeCredentials::new(std::iter::repeat_n(Some(credential(CredentialKind::ClientSecret)), 2));
    let store = FakeStore::new(secret());
    let adapter = authentication(
        apps,
        credentials,
        FakeBindings::new(Some(binding())),
        store,
        FakeKeyPolicy::new([eligible(), eligible(), eligible()]),
    );

    let result = adapter
        .authenticate(&request(ClientAuthenticationMethod::ClientSecretBasic))
        .await
        .expect("authentication");

    assert!(matches!(result, ClientAuthentication::ClientSecretBasic { .. }));
}

#[tokio::test]
async fn reviewed_client_credentials_can_use_a_grant_client() {
    let app = RefreshAppFacts {
        kind: Some(ProviderAppKind {
            kind: Some(provider_app_kind::Kind::GrantClient(Box::new(GrantClientApp {
                client_id: "linear-client".to_owned(),
                issuer: MessageField::some(Issuer {
                    value: ISSUER.to_owned(),
                }),
                scope_ceiling: Vec::new(),
                client_authentication: Some(grant_client_app::ClientAuthentication::ClientSecretBasic(Box::new(
                    secret_ref('b'),
                ))),
            }))),
        }),
        ..app_facts(ClientAuthenticationMethod::ClientSecretBasic)
    };
    let adapter = authentication(
        FakeApps::new([Ok(app.clone()), Ok(app)]),
        FakeCredentials::new([
            Some(credential(CredentialKind::ClientSecret)),
            Some(credential(CredentialKind::ClientSecret)),
        ]),
        FakeBindings::new(Some(binding())),
        FakeStore::new(secret()),
        FakeKeyPolicy::new([eligible(), eligible(), eligible()]),
    );

    let result = adapter
        .authenticate(&request(ClientAuthenticationMethod::ClientSecretBasic))
        .await
        .expect("authentication");

    assert!(matches!(result, ClientAuthentication::ClientSecretBasic { .. }));
}

#[tokio::test]
async fn wrong_app_method_and_ref_deny_before_the_store_read() {
    let wrong_method = authentication(
        FakeApps::new([Ok(app_facts(ClientAuthenticationMethod::ClientSecretPost))]),
        FakeCredentials::new([Some(credential(CredentialKind::ClientSecret))]),
        FakeBindings::new(Some(binding())),
        FakeStore::new(secret()),
        FakeKeyPolicy::new([eligible()]),
    );
    assert_eq!(
        wrong_method
            .authenticate(&request(ClientAuthenticationMethod::ClientSecretBasic))
            .await
            .expect_err("wrong method"),
        RefreshProfileError::Denied
    );

    let wrong_app = authentication(
        FakeApps::new([Ok(RefreshAppFacts {
            app_ref: ProviderAppRef {
                provider_app_id: MessageField::some(ProviderAppId {
                    value: "other".to_owned(),
                }),
                ..app_ref()
            },
            ..app_facts(ClientAuthenticationMethod::ClientSecretPost)
        })]),
        FakeCredentials::new([Some(credential(CredentialKind::ClientSecret))]),
        FakeBindings::new(Some(binding())),
        FakeStore::new(secret()),
        FakeKeyPolicy::new([eligible()]),
    );
    assert_eq!(
        wrong_app
            .authenticate(&request(ClientAuthenticationMethod::ClientSecretPost))
            .await
            .expect_err("wrong app"),
        RefreshProfileError::Denied
    );

    let mut wrong_ref_request = request(ClientAuthenticationMethod::ClientSecretPost);
    wrong_ref_request.credential_ref = secret_ref('c');
    let wrong_ref = authentication(
        FakeApps::new([Ok(app_facts(ClientAuthenticationMethod::ClientSecretPost))]),
        FakeCredentials::new([Some(credential(CredentialKind::ClientSecret))]),
        FakeBindings::new(Some(binding())),
        FakeStore::new(secret()),
        FakeKeyPolicy::new([eligible()]),
    );
    assert_eq!(
        wrong_ref.authenticate(&wrong_ref_request).await.expect_err("wrong ref"),
        RefreshProfileError::Denied
    );
}

#[tokio::test]
async fn credential_subject_must_name_the_requesting_app() {
    let mut other = credential(CredentialKind::ClientSecret);
    other.subject = CredentialSubject {
        subject: Some(credential_subject::Subject::ProviderApp(Box::new(ProviderAppRef {
            provider_app_id: MessageField::some(ProviderAppId {
                value: "other".to_owned(),
            }),
            ..app_ref()
        }))),
    };
    let store = FakeStore::new(secret());
    let adapter = authentication(
        FakeApps::new([Ok(app_facts(ClientAuthenticationMethod::ClientSecretPost))]),
        FakeCredentials::new([Some(other)]),
        FakeBindings::new(Some(binding())),
        store.clone(),
        FakeKeyPolicy::new([eligible()]),
    );

    assert_eq!(
        adapter
            .authenticate(&request(ClientAuthenticationMethod::ClientSecretPost))
            .await
            .expect_err("wrong owner"),
        RefreshProfileError::Denied
    );
    assert!(store.calls().is_empty());
}

#[tokio::test]
async fn key_policy_denial_is_checked_before_the_store_read() {
    let store = FakeStore::new(secret());
    let adapter = authentication(
        FakeApps::new([Ok(app_facts(ClientAuthenticationMethod::ClientSecretPost))]),
        FakeCredentials::new([Some(credential(CredentialKind::ClientSecret))]),
        FakeBindings::new(Some(binding())),
        store.clone(),
        FakeKeyPolicy::new([Ok(KeyPolicyDecision::Denied)]),
    );

    assert_eq!(
        adapter
            .authenticate(&request(ClientAuthenticationMethod::ClientSecretPost))
            .await
            .expect_err("key denied"),
        RefreshProfileError::Denied
    );
    assert!(store.calls().is_empty());
}

#[tokio::test]
async fn post_await_key_policy_veto_wins() {
    let store = FakeStore::new(secret());
    let adapter = authentication(
        FakeApps::new([Ok(app_facts(ClientAuthenticationMethod::ClientSecretPost))]),
        FakeCredentials::new([Some(credential(CredentialKind::ClientSecret))]),
        FakeBindings::new(Some(binding())),
        store.clone(),
        FakeKeyPolicy::new([eligible(), Ok(KeyPolicyDecision::Denied)]),
    );

    assert_eq!(
        adapter
            .authenticate(&request(ClientAuthenticationMethod::ClientSecretPost))
            .await
            .expect_err("post-await key veto"),
        RefreshProfileError::Denied
    );
    assert_eq!(store.calls().len(), 1);
}

#[tokio::test]
async fn post_await_app_standing_veto_wins() {
    let mut disabled = app_facts(ClientAuthenticationMethod::ClientSecretPost);
    disabled.lifecycle = ProviderAppLifecycle::Disabled;
    let store = FakeStore::new(secret());
    let adapter = authentication(
        FakeApps::new([
            Ok(app_facts(ClientAuthenticationMethod::ClientSecretPost)),
            Ok(disabled),
        ]),
        FakeCredentials::new([Some(credential(CredentialKind::ClientSecret))]),
        FakeBindings::new(Some(binding())),
        store.clone(),
        FakeKeyPolicy::new([eligible(), eligible()]),
    );

    assert_eq!(
        adapter
            .authenticate(&request(ClientAuthenticationMethod::ClientSecretPost))
            .await
            .expect_err("post-await app veto"),
        RefreshProfileError::Denied
    );
    assert_eq!(store.calls().len(), 1);
}

#[tokio::test]
async fn private_key_jwt_uses_the_typed_signer_without_reading_the_key() {
    let signer = FakeSigner::new(Ok(SecretString::new("header.payload.signature").expect("assertion")));
    let store = FakeStore::new(secret());
    let adapter = ProviderAppClientAuthentication::with_private_key_signer(
        FakeApps::new(std::iter::repeat_n(
            Ok(app_facts(ClientAuthenticationMethod::PrivateKeyJwt)),
            2,
        )),
        FakeCredentials::new(std::iter::repeat_n(Some(credential(CredentialKind::PrivateKey)), 2)),
        FakeBindings::new(Some(binding())),
        store.clone(),
        FakeKeyPolicy::new([eligible(), eligible(), eligible()]),
        signer.clone(),
    );

    let result = adapter
        .authenticate(&request(ClientAuthenticationMethod::PrivateKeyJwt))
        .await
        .expect("authentication");

    assert!(matches!(result, ClientAuthentication::PrivateKeyJwt { .. }));
    assert!(store.calls().is_empty());
    assert_eq!(signer.calls(), 1);
    let signed = &signer.requests.lock().unwrap_or_else(PoisonError::into_inner)[0];
    assert_eq!(signed.app_ref, app_ref());
    assert_eq!(signed.client_id, "linear-client");
    assert_eq!(signed.private_key_ref, secret_ref('b'));
    assert_eq!(signed.private_key_version.version, 7);
}

#[tokio::test]
async fn private_key_jwt_fails_closed_without_a_custody_signer() {
    let store = FakeStore::new(secret());
    let adapter = ProviderAppClientAuthentication::new(
        FakeApps::new([Ok(app_facts(ClientAuthenticationMethod::PrivateKeyJwt))]),
        FakeCredentials::new([Some(credential(CredentialKind::PrivateKey))]),
        FakeBindings::new(Some(binding())),
        store.clone(),
        FakeKeyPolicy::new([eligible()]),
    );

    assert_eq!(
        adapter
            .authenticate(&request(ClientAuthenticationMethod::PrivateKeyJwt))
            .await
            .expect_err("no signer"),
        RefreshProfileError::Unavailable
    );
    assert!(store.calls().is_empty());
}

#[derive(Clone)]
struct FakeCodeExchangeAuth {
    requests: Arc<Mutex<Vec<ClientAuthenticationRequest>>>,
}

impl ClientAuthenticationSource for FakeCodeExchangeAuth {
    async fn authenticate(
        &self,
        request: &ClientAuthenticationRequest,
    ) -> Result<ClientAuthentication, RefreshProfileError> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.clone());
        Ok(ClientAuthentication::ClientSecretPost {
            client_id: request.client_id.clone(),
            client_secret: SecretString::new("secret").expect("secret"),
        })
    }
}

#[derive(Clone)]
struct FakeReleaseHistory {
    release: ReleaseObservation,
}

impl ConnectionHistory for FakeReleaseHistory {
    async fn connection(
        &self,
        _reference: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionRef,
    ) -> Result<ConnectionObservation, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }

    async fn release(&self, _reference: &ConnectorReleaseRef) -> Result<ReleaseObservation, AdmissionError> {
        Ok(self.release.clone())
    }

    async fn app(&self, _reference: &ProviderAppRef) -> Result<AppObservation, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

#[derive(Clone)]
struct FakeContext {
    result: Result<KeyPolicyRequest, CodeExchangeAuthenticationContextError>,
}

impl CodeExchangeAuthenticationContextSource for FakeContext {
    async fn key_policy(
        &self,
        _tenant: &crate::TenantAccount,
        _connector_release: &ConnectorReleaseRef,
        _provider_app: &ProviderAppRef,
        _request: &AuthorizationRequest,
    ) -> Result<KeyPolicyRequest, CodeExchangeAuthenticationContextError> {
        self.result.clone()
    }
}

fn oauth() -> OAuthProfile {
    OAuthProfile {
        endpoints: Some(o_auth_profile::Endpoints::Declared(Box::new(OAuthEndpoints {
            issuer: MessageField::some(Issuer {
                value: ISSUER.to_owned(),
            }),
            authorization_url: Some("https://linear.app/oauth/authorize".to_owned()),
            exchange_url: TOKEN_ENDPOINT.to_owned(),
            revocation_url: Some("https://api.linear.app/oauth/revoke".to_owned()),
        }))),
        pkce: PkceRequirement::S256.into(),
        client_authentication_methods: vec![ClientAuthenticationMethod::ClientSecretPost.into()],
        scope_separator: ScopeSeparator::Comma.into(),
        scope_normalization: ScopeNormalization::Exact.into(),
        scope_omission: ScopeOmission::GrantEqualsRequest.into(),
        request_parameters: MessageField::some(OAuthRequestParameters {
            code_exchange: vec![OAuthFixedParameter {
                key: "audience".to_owned(),
                value: "linear".to_owned(),
            }],
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn release() -> ReleaseObservation {
    ReleaseObservation {
        release_ref: release_ref(),
        standing: ConnectorReleaseStanding::Published,
        definition: ConnectorDefinition {
            authentication_methods: vec![AuthenticationMethod::OauthAuthorizationCode.into()],
            oauth: MessageField::some(oauth()),
            egress_hosts: vec![EgressHost {
                host: "api.linear.app".to_owned(),
                port: 443,
            }],
            ..Default::default()
        },
        stream_revision: 2,
    }
}

fn authorization_request() -> AuthorizationRequest {
    AuthorizationRequest {
        authority: MessageField::some(Default::default()),
        resource: MessageField::default(),
        redirect_uri: MessageField::some(RedirectUri {
            value: "https://console.example.invalid/oauth/callback".to_owned(),
        }),
        expected_issuer: MessageField::some(Issuer {
            value: ISSUER.to_owned(),
        }),
        response_issuer_required: true,
        discovery: MessageField::default(),
    }
}

#[tokio::test]
async fn code_exchange_profile_uses_declared_linear_endpoint_and_context() {
    let auth = FakeCodeExchangeAuth {
        requests: Arc::new(Mutex::new(Vec::new())),
    };
    let source = ProviderAppCodeExchangeProfiles::new(
        FakeReleaseHistory { release: release() },
        FakeApps::new([Ok(app_facts(ClientAuthenticationMethod::ClientSecretPost))]),
        auth.clone(),
        FakeContext {
            result: Ok(key_policy_request()),
        },
    );
    let tenant = crate::TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant");

    let profile = source
        .profile(&tenant, &release_ref(), &app_ref(), &authorization_request())
        .await
        .expect("profile");

    assert_eq!(profile.token_endpoint.as_url().as_str(), TOKEN_ENDPOINT);
    assert_eq!(profile.issuer, ISSUER);
    assert_eq!(
        profile.fixed_parameters,
        vec![("audience".to_owned(), "linear".to_owned())]
    );
    let request = &auth.requests.lock().unwrap_or_else(PoisonError::into_inner)[0];
    assert_eq!(request.key_policy.correlation_id.value, "audit-1");
    assert_eq!(request.credential_ref, secret_ref('b'));
    assert!(matches!(
        profile.client_authentication,
        ClientAuthentication::ClientSecretPost { .. }
    ));
}

#[tokio::test]
async fn code_exchange_profile_fails_closed_without_operation_context() {
    let source = ProviderAppCodeExchangeProfiles::new(
        FakeReleaseHistory { release: release() },
        FakeApps::new([Ok(app_facts(ClientAuthenticationMethod::ClientSecretPost))]),
        FakeCodeExchangeAuth {
            requests: Arc::new(Mutex::new(Vec::new())),
        },
        UnavailableCodeExchangeAuthenticationContext,
    );
    let tenant = crate::TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant");

    assert_eq!(
        source
            .profile(&tenant, &release_ref(), &app_ref(), &authorization_request())
            .await
            .expect_err("context"),
        ProfileSourceError::Unavailable
    );
}
