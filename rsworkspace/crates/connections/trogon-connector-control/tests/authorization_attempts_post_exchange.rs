#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::str::FromStr as _;
use std::sync::{Arc, Mutex};

use async_nats::jetstream::{self, kv};
use buffa::Message as _;
use futures::StreamExt as _;
use sha2::{Digest as _, Sha256};
use trogon_connector_control::authorization_attempts::{
    AccountIdentity, AttemptTransition, AuthorizationAttemptStore, BeginAuthorization, IdentityError,
    IdentityProbeRequest, JetStreamPostExchangeStore, MissingAccountIdentity, MissingReleaseReader,
    MissingStageCustody, NatsAccountIdentityReceipts, NatsSecretExchangeClient, NatsStageCustody, PostExchangeError,
    PostExchangeOutcome, PostExchangeRequest, PostExchangeService, ProbedIdentity, ReleaseError, ReleaseReader,
    RuntimeReleaseReader, StageCustody, StageError, StagedBundleFacts, post_exchange_correlation,
};
use trogon_connector_control::catalog::PublishRelease;
use trogon_connector_control::connections::ReserveConnection;
use trogon_connector_control::provider_account_claims::{
    HoldProviderAccount, ProviderAccountClaimStore, claim_id_for_fingerprint,
};
use trogon_connector_control::runtime::ConnectorRuntime;
use trogon_decider_runtime::CommandId;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::account_claims::v1alpha1 as claims_v1;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_connections_proto::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_connections_proto::catalog::v1alpha1 as catalog_v1;
use trogonai_connections_proto::connections::v1alpha1 as connections_v1;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1 as credentials_v1;
use trogonai_secrets_exchange_proto::v1alpha1 as exchange_v1;

const ATTEMPT_ID: &str = "attempt";
const CONNECTION_ID: &str = "connection";
const CUSTODY_TENANT: &str = "tenant";
const CUSTODY_RUNTIME_SERVICE: &str = "connections";
const STAGE_SUBJECT: &str = "tenant.secrets.v1.service.connections.SecretExchangeService.GetStagedTokenBundle";
const PROTECT_SUBJECT: &str = "tenant.secrets.v1.service.connections.SecretExchangeService.ProtectStagePromotion";
const PROMOTE_SUBJECT: &str = "tenant.secrets.v1.service.connections.SecretExchangeService.PromoteTokenBundle";
const IDENTITY_SUBJECT: &str = "tenant.secrets.v1.service.connections.SecretExchangeService.GetAccountIdentityReceipt";

fn parent() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: "project".to_owned(),
        }
        .into(),
    }
}

fn issuer() -> types::Issuer {
    types::Issuer {
        value: "https://issuer.example.invalid".to_owned(),
    }
}

fn release_ref() -> types::ConnectorReleaseRef {
    types::ConnectorReleaseRef {
        release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
        definition_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: vec![3; 32],
        }
        .into(),
        resource_parent: types::ConnectorReleaseParent {
            connector_id: types::ConnectorId {
                value: "connector".to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn app() -> types::ProviderAppRef {
    types::ProviderAppRef {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        resource_parent: types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Project(Box::new(parent()))),
        }
        .into(),
    }
}

fn owner() -> types::ConnectionOwner {
    types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
            project_id: parent().project_id,
        }))),
    }
}

fn scope(value: &str) -> types::ProviderScope {
    types::ProviderScope {
        value: value.to_owned(),
    }
}

fn role(value: &str) -> types::CredentialRoleName {
    types::CredentialRoleName {
        value: value.to_owned(),
    }
}

fn target(reconnect: Option<attempts_v1::Reconnect>) -> attempts_v1::AuthorizationTarget {
    attempts_v1::AuthorizationTarget {
        connection_id: types::ConnectionId {
            value: CONNECTION_ID.to_owned(),
        }
        .into(),
        owner: owner().into(),
        connector_release: release_ref().into(),
        provider_app: app().into(),
        reconnect: reconnect.into(),
        resource_parent: parent().into(),
        own_grant: None.into(),
    }
}

fn request() -> attempts_v1::AuthorizationRequest {
    attempts_v1::AuthorizationRequest {
        authority: attempts_v1::RequestedAuthority {
            required_scopes: vec![scope("read")],
            optional_scopes: vec![scope("write")],
        }
        .into(),
        resource: None.into(),
        redirect_uri: attempts_v1::RedirectUri {
            value: "https://console.example.invalid/oauth/callback".to_owned(),
        }
        .into(),
        expected_issuer: issuer().into(),
        response_issuer_required: false,
        discovery: None.into(),
    }
}

fn callback_binding() -> attempts_v1::CallbackBinding {
    attempts_v1::CallbackBinding {
        state_nonce_id: attempts_v1::StateNonceId {
            value: "nonce".to_owned(),
        }
        .into(),
        state_signing_version: attempts_v1::StateSigningKeyVersion { value: 1 }.into(),
        browser_binding_digest: attempts_v1::BrowserBindingDigest { value: vec![7; 32] }.into(),
        initiator_binding: attempts_v1::SessionInitiatorBinding {
            key_version: 1,
            digest: vec![8; 32],
        }
        .into(),
    }
}

fn capsule_ref() -> SecretRef {
    SecretRef { id: "a".repeat(43) }
}

fn staged_ref() -> SecretVersionRef {
    SecretVersionRef {
        secret: SecretRef { id: "b".repeat(43) }.into(),
        version: 1,
    }
}

fn live_ref() -> SecretRef {
    SecretRef { id: "c".repeat(43) }
}

fn fingerprint() -> types::ProviderAccountFingerprint {
    types::ProviderAccountFingerprint {
        value: vec![7; 32],
        generation: 1,
    }
}

fn other_fingerprint() -> types::ProviderAccountFingerprint {
    types::ProviderAccountFingerprint {
        value: vec![9; 32],
        generation: 1,
    }
}

fn claim_id() -> types::ProviderAccountClaimId {
    claim_id_for_fingerprint(&fingerprint()).expect("claim id")
}

fn expiry() -> buffa_types::google::protobuf::Timestamp {
    buffa_types::google::protobuf::Timestamp {
        seconds: 2_000_000_000,
        nanos: 0,
        ..Default::default()
    }
}

fn begin_command(attempt_id: &str, reconnect: Option<attempts_v1::Reconnect>) -> attempts_v1::BeginAuthorization {
    attempts_v1::BeginAuthorization {
        attempt_id: types::AuthorizationAttemptId {
            value: attempt_id.to_owned(),
        }
        .into(),
        target: target(reconnect).into(),
        request: request().into(),
        callback: callback_binding().into(),
        capsule_ref: capsule_ref().into(),
        expires_at: expiry().into(),
        resource_parent: parent().into(),
    }
}

fn cid(n: u128) -> CommandId {
    CommandId::from_str(&format!("00000000-0000-4000-8000-{n:012x}")).expect("command id")
}

fn attempt_cid(attempt_id: &str, step: &str) -> CommandId {
    let namespace = cid(0);
    CommandId::derive(&namespace.as_uuid(), format!("{attempt_id}:{step}").as_bytes())
}

fn reviewed_release() -> ConnectorRelease {
    let definition = catalog_v1::ConnectorDefinition {
        authentication_methods: vec![catalog_v1::AuthenticationMethod::OauthAuthorizationCode.into()],
        oauth: catalog_v1::OAuthProfile {
            endpoints: Some(catalog_v1::o_auth_profile::Endpoints::Declared(Box::new(
                catalog_v1::OAuthEndpoints {
                    issuer: issuer().into(),
                    authorization_url: Some("https://issuer.example.invalid/authorize".to_owned()),
                    exchange_url: "https://issuer.example.invalid/token".to_owned(),
                    revocation_url: None,
                },
            ))),
            pkce: catalog_v1::PkceRequirement::S256.into(),
            client_authentication_methods: vec![types::ClientAuthenticationMethod::ClientSecretBasic.into()],
            scope_separator: catalog_v1::ScopeSeparator::Space.into(),
            scope_normalization: catalog_v1::ScopeNormalization::Exact.into(),
            required_scopes: vec![scope("read")],
            optional_scopes: vec![scope("write")],
            scope_omission: catalog_v1::ScopeOmission::GrantEqualsRequest.into(),
            ..Default::default()
        }
        .into(),
        credential_roles: vec![catalog_v1::CredentialRoleDefinition {
            role: role("access").into(),
            kind: catalog_v1::CredentialRoleKind::OauthTokenSet.into(),
            authentication_method: catalog_v1::AuthenticationMethod::OauthAuthorizationCode.into(),
        }],
        egress_hosts: vec![EgressHost {
            host: "issuer.example.invalid".to_owned(),
            port: 443,
        }],
        identity_probe: catalog_v1::IdentityProbe {
            subject_kind: types::ProviderSubjectKind::User.into(),
            fields: vec![catalog_v1::IdentityProbeField {
                response_field: "/id".to_owned(),
                attribute: catalog_v1::ProviderAccountAttribute::AccountId.into(),
            }],
            request: Some(catalog_v1::identity_probe::Request::HttpGet(Box::new(
                catalog_v1::IdentityHttpGet {
                    host: EgressHost {
                        host: "issuer.example.invalid".to_owned(),
                        port: 443,
                    }
                    .into(),
                    path: "/user".to_owned(),
                },
            ))),
        }
        .into(),
        revocation: catalog_v1::RevocationSupport::Unsupported.into(),
        uninstall: catalog_v1::UninstallSignal::None.into(),
        webhook_capable: false,
        ..Default::default()
    };
    ConnectorRelease {
        release_id: release_ref().release_id,
        definition: definition.into(),
        definition_digest: release_ref().definition_digest,
        definition_bytes: vec![1],
        standing: catalog_v1::ConnectorReleaseStanding::Published.into(),
        resource_parent: release_ref().resource_parent,
        ..Default::default()
    }
}

fn granted(scopes: &[&str]) -> types::GrantedAuthority {
    types::GrantedAuthority {
        scopes: scopes.iter().map(|value| scope(value)).collect(),
        resource_refs: Vec::new(),
        evidence: types::ScopeEvidence::ProviderReported.into(),
    }
}

fn staged_facts(
    staged_bundle_ref: SecretVersionRef,
    live_secret_ref: SecretRef,
    live_bundle_generation: u64,
    granted_authority: types::GrantedAuthority,
) -> StagedBundleFacts {
    StagedBundleFacts {
        staged_bundle_ref: staged_bundle_ref.clone(),
        bundle: credentials_v1::TokenBundle {
            secret_version_ref: staged_bundle_ref.into(),
            granted_authority: granted_authority.into(),
            ..Default::default()
        },
        live_secret_ref,
        live_bundle_generation,
    }
}

fn provider_account(fingerprint: &types::ProviderAccountFingerprint) -> types::ProviderAccount {
    types::ProviderAccount {
        subject_kind: types::ProviderSubjectKind::User.into(),
        fingerprint: fingerprint.clone().into(),
        ..Default::default()
    }
}

fn identity_receipt(
    attempt_id: &str,
    staged_bundle_ref: &SecretVersionRef,
    fingerprint: &types::ProviderAccountFingerprint,
) -> exchange_v1::AccountIdentityReceipt {
    exchange_v1::AccountIdentityReceipt {
        attempt_ref: exchange_v1::AttemptRef {
            attempt: types::AuthorizationAttemptRef {
                attempt_id: types::AuthorizationAttemptId {
                    value: attempt_id.to_owned(),
                }
                .into(),
                resource_parent: parent().into(),
            }
            .into(),
            staged_bundle_ref: staged_bundle_ref.clone().into(),
        }
        .into(),
        provider_account: provider_account(fingerprint).into(),
        claim_id: claim_id_for_fingerprint(fingerprint).expect("claim id").into(),
        registry_epoch: 1,
        registry_revision: 1,
        valid_until: expiry().into(),
    }
}

struct Fixture {
    _server: JetStreamTestServer,
    runtime: ConnectorRuntime,
    attempts: AuthorizationAttemptStore,
    claims: ProviderAccountClaimStore,
}

async fn fixture() -> Fixture {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let events = js
        .create_stream(jetstream::stream::Config {
            name: "POST_EXCHANGE_EVENTS".to_owned(),
            subjects: vec![
                "post.attempts.>".to_owned(),
                "post.claims.>".to_owned(),
                "post.catalog.>".to_owned(),
                "post.apps.>".to_owned(),
                "post.connections.>".to_owned(),
            ],
            storage: jetstream::stream::StorageType::File,
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .expect("events stream");
    let attempt_snapshots = js
        .create_key_value(kv::Config {
            bucket: "POST_EXCHANGE_ATTEMPT_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("attempt snapshots");
    let claim_snapshots = js
        .create_key_value(kv::Config {
            bucket: "POST_EXCHANGE_CLAIM_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("claim snapshots");
    let connection_snapshots = js
        .create_key_value(kv::Config {
            bucket: "POST_EXCHANGE_CONNECTION_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("connection snapshots");
    let projections = js
        .create_key_value(kv::Config {
            bucket: "POST_EXCHANGE_PROJECTIONS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("projections");
    let attempts = AuthorizationAttemptStore::new(
        js.clone(),
        events.clone(),
        attempt_snapshots,
        "post.attempts",
        &parent(),
    )
    .expect("attempt store");
    let claims = ProviderAccountClaimStore::new(js.clone(), events.clone(), claim_snapshots, "post.claims", &parent())
        .expect("claim store");
    let runtime = ConnectorRuntime::new(
        js,
        events,
        connection_snapshots,
        projections,
        "post.catalog",
        "post.apps",
        "post.connections",
    )
    .expect("connection runtime");
    Fixture {
        _server: server,
        runtime,
        attempts,
        claims,
    }
}

async fn reserve(fixture: &Fixture, connection_id: &str) -> u64 {
    reserve_with_owner(fixture, connection_id, owner()).await
}

async fn reserve_with_owner(fixture: &Fixture, connection_id: &str, owner: types::ConnectionOwner) -> u64 {
    fixture
        .runtime
        .reserve_connection(
            &ReserveConnection::try_from(connections_v1::ReserveConnection {
                connection_id: types::ConnectionId {
                    value: connection_id.to_owned(),
                }
                .into(),
                owner: owner.into(),
                connector_release_ref: release_ref().into(),
                provider_app_ref: app().into(),
                resource_parent: parent().into(),
            })
            .expect("valid command"),
        )
        .await
        .expect("reserve")
}

async fn drive_to_exchanging(fixture: &Fixture, attempt_id: &str, reconnect: Option<attempts_v1::Reconnect>) -> u64 {
    drive_to_exchanging_with_begin(fixture, attempt_id, begin_command(attempt_id, reconnect)).await
}

async fn drive_to_exchanging_with_begin(
    fixture: &Fixture,
    attempt_id: &str,
    begin: attempts_v1::BeginAuthorization,
) -> u64 {
    let revision = fixture
        .attempts
        .begin(
            attempt_cid(attempt_id, "begin"),
            &BeginAuthorization::try_from(begin).expect("valid command"),
        )
        .await
        .expect("begin");
    let claim = attempts_v1::ClaimOAuthCallback {
        attempt_id: types::AuthorizationAttemptId {
            value: attempt_id.to_owned(),
        }
        .into(),
        state_nonce_id: callback_binding().state_nonce_id,
        state_signing_version: callback_binding().state_signing_version,
        browser_binding_digest: callback_binding().browser_binding_digest,
        response_issuer: None.into(),
        initiator_binding: callback_binding().initiator_binding,
        resource_parent: parent().into(),
    };
    let revision = fixture
        .attempts
        .transition(
            attempt_cid(attempt_id, "claim"),
            &AttemptTransition::try_from(claim).expect("valid command"),
            revision,
        )
        .await
        .expect("claim");
    let start = attempts_v1::StartCodeExchange {
        attempt_id: types::AuthorizationAttemptId {
            value: attempt_id.to_owned(),
        }
        .into(),
        exchange_origin: attempts_v1::ExchangeOrigin {
            host: "issuer.example.invalid".to_owned(),
            port: 443,
        }
        .into(),
        resource_parent: parent().into(),
    };
    fixture
        .attempts
        .transition(
            attempt_cid(attempt_id, "start"),
            &AttemptTransition::try_from(start).expect("valid command"),
            revision,
        )
        .await
        .expect("start exchange")
}

#[derive(Clone, Default)]
struct FakeIdentity {
    receipt: Arc<Mutex<Option<exchange_v1::AccountIdentityReceipt>>>,
    granted_scopes: Arc<Mutex<Option<Vec<types::ProviderScope>>>>,
    probes: Arc<Mutex<Vec<IdentityProbeRequest>>>,
    error: Arc<Mutex<Option<IdentityError>>>,
}

impl FakeIdentity {
    fn new(receipt: exchange_v1::AccountIdentityReceipt) -> Self {
        Self {
            receipt: Arc::new(Mutex::new(Some(receipt))),
            ..Self::default()
        }
    }
}

impl AccountIdentity for FakeIdentity {
    async fn probe(&self, request: IdentityProbeRequest) -> Result<ProbedIdentity, IdentityError> {
        self.probes.lock().expect("probes").push(request);
        if let Some(error) = self.error.lock().expect("error").clone() {
            return Err(error);
        }
        Ok(ProbedIdentity {
            receipt: self.receipt.lock().expect("receipt").clone().expect("receipt set"),
            granted_scopes: self.granted_scopes.lock().expect("scopes").clone(),
        })
    }

    async fn receipt(
        &self,
        _attempt_ref: &types::AuthorizationAttemptRef,
        _staged_bundle_ref: &SecretVersionRef,
        _correlation_id: &types::AuditCorrelationId,
    ) -> Result<Option<exchange_v1::AccountIdentityReceipt>, IdentityError> {
        if let Some(error) = self.error.lock().expect("error").clone() {
            return Err(error);
        }
        Ok(self.receipt.lock().expect("receipt").clone())
    }
}

#[derive(Clone, Default)]
struct FakeStage {
    facts: Arc<Mutex<Option<StagedBundleFacts>>>,
    protected: Arc<Mutex<Vec<types::StagePromotionBinding>>>,
    promoted: Arc<Mutex<Vec<types::StagePromotionProtection>>>,
    discarded: Arc<Mutex<Vec<(u64, types::StageDiscardTerminalOutcome)>>>,
    fail_promote: Arc<Mutex<bool>>,
}

impl FakeStage {
    fn new(facts: StagedBundleFacts) -> Self {
        Self {
            facts: Arc::new(Mutex::new(Some(facts))),
            ..Self::default()
        }
    }
}

impl StageCustody for FakeStage {
    async fn staged(
        &self,
        _attempt_ref: &types::AuthorizationAttemptRef,
        _staged_bundle_ref: Option<&SecretVersionRef>,
    ) -> Result<Option<StagedBundleFacts>, StageError> {
        Ok(self.facts.lock().expect("facts").clone())
    }

    async fn protect(
        &self,
        binding: types::StagePromotionBinding,
    ) -> Result<types::StagePromotionProtection, StageError> {
        self.protected.lock().expect("protected").push(binding.clone());
        Ok(types::StagePromotionProtection {
            binding: binding.into(),
            stage_stream_revision: 1,
        })
    }

    async fn promote(&self, protection: types::StagePromotionProtection) -> Result<(), StageError> {
        if std::mem::replace(&mut *self.fail_promote.lock().expect("fail"), false) {
            return Err(StageError::Unavailable("promotion interrupted".to_owned()));
        }
        self.promoted.lock().expect("promoted").push(protection);
        Ok(())
    }

    async fn discard(
        &self,
        _attempt_ref: &types::AuthorizationAttemptRef,
        _staged_bundle_ref: &SecretVersionRef,
        terminal_attempt_revision: u64,
        terminal_outcome: types::StageDiscardTerminalOutcome,
    ) -> Result<(), StageError> {
        self.discarded
            .lock()
            .expect("discarded")
            .push((terminal_attempt_revision, terminal_outcome));
        Ok(())
    }
}

#[derive(Clone)]
struct FakeReleases {
    release: ConnectorRelease,
}

impl ReleaseReader for FakeReleases {
    async fn release(
        &self,
        _release_ref: &types::ConnectorReleaseRef,
    ) -> Result<Option<ConnectorRelease>, ReleaseError> {
        Ok(Some(self.release.clone()))
    }
}

fn service(
    fixture: &Fixture,
    identity: FakeIdentity,
    stage: FakeStage,
) -> PostExchangeService<JetStreamPostExchangeStore, FakeIdentity, FakeStage, FakeReleases> {
    let store = JetStreamPostExchangeStore::new(
        fixture.attempts.clone(),
        fixture.runtime.clone(),
        fixture.claims.clone(),
    );
    PostExchangeService::new(
        parent(),
        store,
        identity,
        stage,
        FakeReleases {
            release: reviewed_release(),
        },
    )
    .with_clock(|| 1_000)
}

#[tokio::test]
async fn staged_exchange_captures_claims_activates_and_completes() {
    let fixture = fixture().await;
    reserve(&fixture, CONNECTION_ID).await;
    drive_to_exchanging(&fixture, ATTEMPT_ID, None).await;
    let staged = staged_ref();
    let facts = staged_facts(staged.clone(), live_ref(), 1, granted(&["read", "write"]));
    let identity = FakeIdentity::new(identity_receipt(ATTEMPT_ID, &staged, &fingerprint()));
    let stage = FakeStage::new(facts);
    let service = service(&fixture, identity.clone(), stage.clone());
    let request = PostExchangeRequest::new(
        types::AuthorizationAttemptId {
            value: ATTEMPT_ID.to_owned(),
        },
        staged.clone(),
    );
    assert_eq!(request.correlation_id, post_exchange_correlation(&request.attempt_id));

    let outcome = service.continue_exchange(request.clone()).await.expect("continue");
    let PostExchangeOutcome::Completed {
        authorization_generation,
        ..
    } = outcome
    else {
        panic!("expected completed, got {outcome:?}");
    };
    assert_eq!(authorization_generation, 1);

    let (attempt, attempt_revision) = fixture.attempts.load(ATTEMPT_ID).await.expect("attempt");
    let attempt = attempt.present().expect("present");
    assert_eq!(
        attempt.phase.as_known(),
        Some(attempts_v1::AuthorizationAttemptPhase::Completed)
    );
    assert_eq!(attempt.authorization_generation, Some(1));
    assert!(attempt_revision.is_some());
    let captured = attempt.captured.as_option().expect("captured");
    assert_eq!(captured.staged_bundle_ref.as_option(), Some(&staged));
    assert_eq!(
        captured.granted_authority.as_option(),
        Some(&granted(&["read", "write"]))
    );

    let (connection, connection_revision) = fixture
        .runtime
        .load_connection(&parent(), CONNECTION_ID)
        .await
        .expect("connection");
    let connection = connection.present().expect("present");
    assert_eq!(
        connection.lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Active)
    );
    assert!(connection_revision.is_some());
    let authorization = connection.authorization.as_option().expect("authorization");
    assert_eq!(authorization.authorization_generation, 1);
    assert_eq!(
        authorization.attempt_id.as_option(),
        Some(&types::AuthorizationAttemptId {
            value: ATTEMPT_ID.to_owned()
        })
    );
    assert_eq!(authorization.account_claim_id.as_option(), Some(&claim_id()));
    assert_eq!(authorization.bindings.len(), 1);
    assert_eq!(authorization.bindings[0].role.as_option(), Some(&role("access")));
    assert_eq!(authorization.bindings[0].secret_ref.as_option(), Some(&live_ref()));
    assert_eq!(authorization.bindings[0].binding_generation, 1);
    assert_eq!(
        authorization
            .stage_promotion_protection
            .as_option()
            .and_then(|protection| protection.binding.as_option())
            .map(|binding| binding.authorization_generation),
        Some(1)
    );
    let configuration = connection
        .configuration
        .as_option()
        .and_then(|committed| committed.configuration.as_option())
        .expect("configuration");
    assert_eq!(configuration.contract_version, "1");
    assert_eq!(configuration.requested_scopes, vec![scope("read"), scope("write")]);
    assert_eq!(
        configuration.actor_subject_kind.as_known(),
        Some(types::ProviderSubjectKind::User)
    );

    let (claim_state, claim_revision) = fixture.claims.load(&claim_id().value).await.expect("claim");
    let claim = claim_state.present().expect("present");
    assert_eq!(
        claim.lifecycle.as_known(),
        Some(claims_v1::ProviderAccountClaimLifecycle::Bound)
    );
    assert_eq!(
        claim.holder.as_option(),
        Some(&types::ConnectionId {
            value: CONNECTION_ID.to_owned()
        })
    );
    assert!(claim_revision.is_some());

    assert_eq!(stage.protected.lock().expect("protected").len(), 1);
    assert_eq!(stage.promoted.lock().expect("promoted").len(), 1);
    assert!(stage.discarded.lock().expect("discarded").is_empty());
    let probes = identity.probes.lock().expect("probes");
    assert_eq!(probes.len(), 1);
    assert_eq!(
        probes[0].attempt_ref.attempt_id.as_option().expect("id").value,
        ATTEMPT_ID
    );
    assert_eq!(probes[0].staged_bundle_ref, staged);
    assert_eq!(probes[0].connector_release, release_ref());
    assert_eq!(probes[0].correlation_id, post_exchange_correlation(&request.attempt_id));
}

#[tokio::test]
async fn reconnect_requires_the_same_account_and_advances_generation() {
    let fixture = fixture().await;
    reserve(&fixture, CONNECTION_ID).await;
    drive_to_exchanging(&fixture, ATTEMPT_ID, None).await;
    let staged = staged_ref();
    let first = service(
        &fixture,
        FakeIdentity::new(identity_receipt(ATTEMPT_ID, &staged, &fingerprint())),
        FakeStage::new(staged_facts(staged.clone(), live_ref(), 1, granted(&["read", "write"]))),
    );
    assert!(matches!(
        first
            .continue_exchange(PostExchangeRequest::new(
                types::AuthorizationAttemptId {
                    value: ATTEMPT_ID.to_owned()
                },
                staged.clone()
            ))
            .await
            .expect("first"),
        PostExchangeOutcome::Completed { .. }
    ));

    let reconnect = attempts_v1::Reconnect {
        expected_authorization_generation: 1,
        expected_fingerprint: fingerprint().into(),
    };
    drive_to_exchanging(&fixture, "attempt-2", Some(reconnect)).await;
    let second_staged = SecretVersionRef {
        secret: SecretRef { id: "d".repeat(43) }.into(),
        version: 1,
    };
    let identity = FakeIdentity::new(identity_receipt("attempt-2", &second_staged, &fingerprint()));
    let stage = FakeStage::new(staged_facts(second_staged.clone(), live_ref(), 2, granted(&["read"])));
    let service = service(&fixture, identity, stage.clone());
    let outcome = service
        .continue_exchange(PostExchangeRequest::new(
            types::AuthorizationAttemptId {
                value: "attempt-2".to_owned(),
            },
            second_staged,
        ))
        .await
        .expect("reconnect");
    assert!(matches!(
        outcome,
        PostExchangeOutcome::Completed {
            authorization_generation: 2,
            ..
        }
    ));

    let (connection, _) = fixture
        .runtime
        .load_connection(&parent(), CONNECTION_ID)
        .await
        .expect("connection");
    let connection = connection.present().expect("present");
    let authorization = connection.authorization.as_option().expect("authorization");
    assert_eq!(authorization.authorization_generation, 2);
    assert_eq!(
        authorization.attempt_id.as_option(),
        Some(&types::AuthorizationAttemptId {
            value: "attempt-2".to_owned()
        })
    );
    assert_eq!(authorization.bindings[0].binding_generation, 1);
    assert_eq!(authorization.missing_optional_scopes, vec![scope("write")]);
    let protections = stage.protected.lock().expect("protected");
    assert_eq!(protections.last().expect("protection").authorization_generation, 2);
    assert_eq!(
        stage.promoted.lock().expect("promoted")[0]
            .binding
            .as_option()
            .expect("binding")
            .authorization_generation,
        2
    );
}

#[tokio::test]
async fn duplicate_account_fails_without_activation() {
    let fixture = fixture().await;
    reserve(&fixture, CONNECTION_ID).await;
    let hold = claims_v1::HoldProviderAccount {
        claim_id: claim_id().into(),
        fingerprint: fingerprint().into(),
        connection_id: types::ConnectionId {
            value: "other-connection".to_owned(),
        }
        .into(),
        attempt_id: types::AuthorizationAttemptId {
            value: "other-attempt".to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    };
    fixture
        .claims
        .hold(cid(10), &HoldProviderAccount::try_from(hold).expect("valid command"))
        .await
        .expect("competing hold");
    drive_to_exchanging(&fixture, ATTEMPT_ID, None).await;
    let staged = staged_ref();
    let stage = FakeStage::new(staged_facts(staged.clone(), live_ref(), 1, granted(&["read", "write"])));
    let service = service(
        &fixture,
        FakeIdentity::new(identity_receipt(ATTEMPT_ID, &staged, &fingerprint())),
        stage.clone(),
    );
    let outcome = service
        .continue_exchange(PostExchangeRequest::new(
            types::AuthorizationAttemptId {
                value: ATTEMPT_ID.to_owned(),
            },
            staged,
        ))
        .await
        .expect("duplicate");
    assert!(matches!(
        outcome,
        PostExchangeOutcome::Failed {
            reason: attempts_v1::AuthorizationFailureReason::AccountAlreadyConnected,
            ..
        }
    ));
    let (attempt, _) = fixture.attempts.load(ATTEMPT_ID).await.expect("attempt");
    assert_eq!(
        attempt.present().expect("present").phase.as_known(),
        Some(attempts_v1::AuthorizationAttemptPhase::Failed)
    );
    let (connection, _) = fixture
        .runtime
        .load_connection(&parent(), CONNECTION_ID)
        .await
        .expect("connection");
    assert_eq!(
        connection.present().expect("present").lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Aborted)
    );
    assert!(stage.protected.lock().expect("protected").is_empty());
    assert!(stage.promoted.lock().expect("promoted").is_empty());
    {
        let discarded = stage.discarded.lock().expect("discarded");
        assert_eq!(discarded.len(), 1);
        assert_eq!(discarded[0].1, types::StageDiscardTerminalOutcome::Failed);
    }
    let (claim_state, _) = fixture.claims.load(&claim_id().value).await.expect("claim");
    assert_eq!(
        claim_state.present().expect("present").holder.as_option(),
        Some(&types::ConnectionId {
            value: "other-connection".to_owned()
        })
    );
}

#[tokio::test]
async fn missing_custody_contracts_fail_closed_without_writes() {
    let fixture = fixture().await;
    reserve(&fixture, CONNECTION_ID).await;
    drive_to_exchanging(&fixture, ATTEMPT_ID, None).await;
    let staged = staged_ref();
    let store = JetStreamPostExchangeStore::new(
        fixture.attempts.clone(),
        fixture.runtime.clone(),
        fixture.claims.clone(),
    );
    let missing_release = PostExchangeService::new(
        parent(),
        store.clone(),
        MissingAccountIdentity,
        MissingStageCustody,
        MissingReleaseReader,
    )
    .with_clock(|| 1_000);
    assert!(matches!(
        missing_release
            .continue_exchange(PostExchangeRequest::new(
                types::AuthorizationAttemptId {
                    value: ATTEMPT_ID.to_owned()
                },
                staged.clone()
            ))
            .await,
        Err(PostExchangeError::Blocked(_))
    ));

    let missing_identity = PostExchangeService::new(
        parent(),
        store.clone(),
        MissingAccountIdentity,
        FakeStage::new(staged_facts(staged.clone(), live_ref(), 1, granted(&["read", "write"]))),
        FakeReleases {
            release: reviewed_release(),
        },
    )
    .with_clock(|| 1_000);
    assert!(matches!(
        missing_identity
            .continue_exchange(PostExchangeRequest::new(
                types::AuthorizationAttemptId {
                    value: ATTEMPT_ID.to_owned()
                },
                staged.clone()
            ))
            .await,
        Err(PostExchangeError::Blocked(_))
    ));

    let missing_stage = PostExchangeService::new(
        parent(),
        store,
        FakeIdentity::new(identity_receipt(ATTEMPT_ID, &staged, &fingerprint())),
        MissingStageCustody,
        FakeReleases {
            release: reviewed_release(),
        },
    )
    .with_clock(|| 1_000);
    assert!(matches!(
        missing_stage
            .continue_exchange(PostExchangeRequest::new(
                types::AuthorizationAttemptId {
                    value: ATTEMPT_ID.to_owned()
                },
                staged
            ))
            .await,
        Err(PostExchangeError::Blocked(_))
    ));

    let (attempt, revision) = fixture.attempts.load(ATTEMPT_ID).await.expect("attempt");
    assert_eq!(
        attempt.present().expect("present").phase.as_known(),
        Some(attempts_v1::AuthorizationAttemptPhase::Exchanging)
    );
    assert!(attempt.present().expect("present").captured.is_unset());
    assert!(revision.is_some());
    let (connection, _) = fixture
        .runtime
        .load_connection(&parent(), CONNECTION_ID)
        .await
        .expect("connection");
    assert_eq!(
        connection.present().expect("present").lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Pending)
    );
    assert!(
        fixture
            .claims
            .load(&claim_id().value)
            .await
            .expect("claim")
            .0
            .is_missing()
    );
}

#[tokio::test]
async fn identity_probe_failure_fails_and_discards_the_unprotected_stage() {
    let fixture = fixture().await;
    reserve(&fixture, CONNECTION_ID).await;
    drive_to_exchanging(&fixture, ATTEMPT_ID, None).await;
    let staged = staged_ref();
    let stage = FakeStage::new(staged_facts(staged.clone(), live_ref(), 1, granted(&["read", "write"])));
    let identity = FakeIdentity {
        error: Arc::new(Mutex::new(Some(IdentityError::ProbeFailed(
            "provider account unavailable".to_owned(),
        )))),
        ..FakeIdentity::new(identity_receipt(ATTEMPT_ID, &staged, &fingerprint()))
    };
    let service = service(&fixture, identity, stage.clone());
    let outcome = service
        .continue_exchange(PostExchangeRequest::new(
            types::AuthorizationAttemptId {
                value: ATTEMPT_ID.to_owned(),
            },
            staged,
        ))
        .await
        .expect("probe failure");
    assert!(matches!(
        outcome,
        PostExchangeOutcome::Failed {
            reason: attempts_v1::AuthorizationFailureReason::IdentityProbeFailed,
            ..
        }
    ));
    let (attempt, _) = fixture.attempts.load(ATTEMPT_ID).await.expect("attempt");
    assert_eq!(
        attempt.present().expect("present").phase.as_known(),
        Some(attempts_v1::AuthorizationAttemptPhase::Failed)
    );
    assert!(attempt.present().expect("present").captured.is_unset());
    let (connection, _) = fixture
        .runtime
        .load_connection(&parent(), CONNECTION_ID)
        .await
        .expect("connection");
    assert_eq!(
        connection.present().expect("present").lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Aborted)
    );
    let discarded = stage.discarded.lock().expect("discarded");
    assert_eq!(discarded.len(), 1);
    assert_eq!(discarded[0].1, types::StageDiscardTerminalOutcome::Failed);
}

#[tokio::test]
async fn recovery_finishes_activation_and_completion_after_a_lost_promotion_ack() {
    let fixture = fixture().await;
    reserve(&fixture, CONNECTION_ID).await;
    drive_to_exchanging(&fixture, ATTEMPT_ID, None).await;
    let staged = staged_ref();
    let stage = FakeStage::new(staged_facts(staged.clone(), live_ref(), 1, granted(&["read", "write"])));
    *stage.fail_promote.lock().expect("fail") = true;
    let service = service(
        &fixture,
        FakeIdentity::new(identity_receipt(ATTEMPT_ID, &staged, &fingerprint())),
        stage.clone(),
    );
    assert!(matches!(
        service
            .continue_exchange(PostExchangeRequest::new(
                types::AuthorizationAttemptId {
                    value: ATTEMPT_ID.to_owned()
                },
                staged.clone()
            ))
            .await,
        Err(PostExchangeError::Unavailable(_))
    ));
    let (attempt, _) = fixture.attempts.load(ATTEMPT_ID).await.expect("attempt");
    assert!(attempt.present().expect("present").captured.is_set());
    assert_eq!(
        attempt.present().expect("present").phase.as_known(),
        Some(attempts_v1::AuthorizationAttemptPhase::Exchanging)
    );
    let (connection, _) = fixture
        .runtime
        .load_connection(&parent(), CONNECTION_ID)
        .await
        .expect("connection");
    assert_eq!(
        connection.present().expect("present").lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Active)
    );

    let recovered = service.recover(ATTEMPT_ID).await.expect("recover");
    assert!(matches!(
        recovered,
        PostExchangeOutcome::Completed {
            authorization_generation: 1,
            ..
        }
    ));
    let (attempt, _) = fixture.attempts.load(ATTEMPT_ID).await.expect("attempt");
    assert_eq!(
        attempt.present().expect("present").phase.as_known(),
        Some(attempts_v1::AuthorizationAttemptPhase::Completed)
    );
    assert_eq!(stage.promoted.lock().expect("promoted").len(), 1);
}

#[tokio::test]
async fn outcome_unknown_reconciles_a_staged_bundle_or_fails_without_one() {
    let fixture_staged = fixture().await;
    reserve(&fixture_staged, CONNECTION_ID).await;
    let revision = drive_to_exchanging(&fixture_staged, ATTEMPT_ID, None).await;
    let record = attempts_v1::RecordExchangeUnknown {
        attempt_id: types::AuthorizationAttemptId {
            value: ATTEMPT_ID.to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    };
    fixture_staged
        .attempts
        .transition(
            attempt_cid(ATTEMPT_ID, "unknown"),
            &AttemptTransition::try_from(record).expect("valid command"),
            revision,
        )
        .await
        .expect("unknown");
    let staged = staged_ref();
    let staged_service = service(
        &fixture_staged,
        FakeIdentity::new(identity_receipt(ATTEMPT_ID, &staged, &fingerprint())),
        FakeStage::new(staged_facts(staged.clone(), live_ref(), 1, granted(&["read", "write"]))),
    );
    assert!(matches!(
        staged_service.recover(ATTEMPT_ID).await.expect("recover staged"),
        PostExchangeOutcome::Completed { .. }
    ));

    let fixture_missing = fixture().await;
    reserve(&fixture_missing, CONNECTION_ID).await;
    let revision = drive_to_exchanging(&fixture_missing, ATTEMPT_ID, None).await;
    let record = attempts_v1::RecordExchangeUnknown {
        attempt_id: types::AuthorizationAttemptId {
            value: ATTEMPT_ID.to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    };
    fixture_missing
        .attempts
        .transition(
            attempt_cid(ATTEMPT_ID, "unknown"),
            &AttemptTransition::try_from(record).expect("valid command"),
            revision,
        )
        .await
        .expect("unknown");
    let service_missing = service(
        &fixture_missing,
        FakeIdentity::new(identity_receipt(ATTEMPT_ID, &staged_ref(), &fingerprint())),
        FakeStage::default(),
    );
    assert!(matches!(
        service_missing.recover(ATTEMPT_ID).await.expect("recover missing"),
        PostExchangeOutcome::Failed {
            reason: attempts_v1::AuthorizationFailureReason::ExchangeOutcomeLost,
            ..
        }
    ));
    let (attempt, _) = fixture_missing.attempts.load(ATTEMPT_ID).await.expect("attempt");
    assert_eq!(
        attempt.present().expect("present").phase.as_known(),
        Some(attempts_v1::AuthorizationAttemptPhase::Failed)
    );
    assert!(
        attempt
            .present()
            .expect("present")
            .failure
            .as_option()
            .expect("failure")
            .cleanup_obligations
            .contains(&types::CleanupObligationKind::UnknownExchangeGrant.into())
    );
}

#[tokio::test]
async fn stale_reconnect_generation_fails_without_touching_the_connection() {
    let fixture_mismatch = fixture().await;
    reserve(&fixture_mismatch, CONNECTION_ID).await;
    drive_to_exchanging(&fixture_mismatch, ATTEMPT_ID, None).await;
    let staged = staged_ref();
    let first = service(
        &fixture_mismatch,
        FakeIdentity::new(identity_receipt(ATTEMPT_ID, &staged, &fingerprint())),
        FakeStage::new(staged_facts(staged.clone(), live_ref(), 1, granted(&["read", "write"]))),
    );
    assert!(matches!(
        first
            .continue_exchange(PostExchangeRequest::new(
                types::AuthorizationAttemptId {
                    value: ATTEMPT_ID.to_owned()
                },
                staged
            ))
            .await
            .expect("first"),
        PostExchangeOutcome::Completed { .. }
    ));

    let reconnect = attempts_v1::Reconnect {
        expected_authorization_generation: 2,
        expected_fingerprint: fingerprint().into(),
    };
    drive_to_exchanging(&fixture_mismatch, "attempt-2", Some(reconnect)).await;
    let staged = SecretVersionRef {
        secret: SecretRef { id: "e".repeat(43) }.into(),
        version: 1,
    };
    let mismatch_service = service(
        &fixture_mismatch,
        FakeIdentity::new(identity_receipt("attempt-2", &staged, &fingerprint())),
        FakeStage::new(staged_facts(staged.clone(), live_ref(), 2, granted(&["read", "write"]))),
    );
    let outcome = mismatch_service
        .continue_exchange(PostExchangeRequest::new(
            types::AuthorizationAttemptId {
                value: "attempt-2".to_owned(),
            },
            staged,
        ))
        .await
        .expect("stale");
    assert!(matches!(
        outcome,
        PostExchangeOutcome::Failed {
            reason: attempts_v1::AuthorizationFailureReason::AuthorizationGenerationStale,
            ..
        }
    ));
    let (connection, _) = fixture_mismatch
        .runtime
        .load_connection(&parent(), CONNECTION_ID)
        .await
        .expect("connection");
    assert_eq!(
        connection
            .present()
            .expect("present")
            .authorization
            .as_option()
            .expect("authorization")
            .authorization_generation,
        1
    );
}

#[tokio::test]
async fn concurrent_continuations_write_each_durable_step_once() {
    let fixture = fixture().await;
    reserve(&fixture, CONNECTION_ID).await;
    drive_to_exchanging(&fixture, ATTEMPT_ID, None).await;
    let staged = staged_ref();
    let stage = FakeStage::new(staged_facts(staged.clone(), live_ref(), 1, granted(&["read", "write"])));
    let first = service(
        &fixture,
        FakeIdentity::new(identity_receipt(ATTEMPT_ID, &staged, &fingerprint())),
        stage.clone(),
    );
    let second = service(
        &fixture,
        FakeIdentity::new(identity_receipt(ATTEMPT_ID, &staged, &fingerprint())),
        stage,
    );
    let request = PostExchangeRequest::new(
        types::AuthorizationAttemptId {
            value: ATTEMPT_ID.to_owned(),
        },
        staged,
    );
    let (first, second) = tokio::join!(
        first.continue_exchange(request.clone()),
        second.continue_exchange(request)
    );
    assert!(matches!(first, Ok(PostExchangeOutcome::Completed { .. })));
    assert!(matches!(second, Ok(PostExchangeOutcome::Completed { .. })));

    let (attempt, attempt_revision) = fixture.attempts.load(ATTEMPT_ID).await.expect("attempt");
    assert_eq!(
        attempt.present().expect("present").phase.as_known(),
        Some(attempts_v1::AuthorizationAttemptPhase::Completed)
    );
    assert!(attempt_revision.is_some());
    let (_, claim_revision) = fixture.claims.load(&claim_id().value).await.expect("claim");
    assert!(claim_revision.is_some());
    let (_, connection_revision) = fixture
        .runtime
        .load_connection(&parent(), CONNECTION_ID)
        .await
        .expect("connection");
    assert!(connection_revision.is_some());
}

#[tokio::test]
async fn required_scope_and_reconnect_account_mismatch_are_decided_by_capture() {
    let fixture_scope = fixture().await;
    reserve(&fixture_scope, CONNECTION_ID).await;
    drive_to_exchanging(&fixture_scope, ATTEMPT_ID, None).await;
    let staged = staged_ref();
    let scope_service = service(
        &fixture_scope,
        FakeIdentity::new(identity_receipt(ATTEMPT_ID, &staged, &fingerprint())),
        FakeStage::new(staged_facts(staged.clone(), live_ref(), 1, granted(&["write"]))),
    );
    assert!(matches!(
        scope_service
            .continue_exchange(PostExchangeRequest::new(
                types::AuthorizationAttemptId {
                    value: ATTEMPT_ID.to_owned()
                },
                staged
            ))
            .await
            .expect("scope"),
        PostExchangeOutcome::Failed {
            reason: attempts_v1::AuthorizationFailureReason::RequiredScopeNotGranted,
            ..
        }
    ));

    let fixture_reconnect = fixture().await;
    reserve(&fixture_reconnect, CONNECTION_ID).await;
    drive_to_exchanging(&fixture_reconnect, ATTEMPT_ID, None).await;
    let staged = staged_ref();
    let first = service(
        &fixture_reconnect,
        FakeIdentity::new(identity_receipt(ATTEMPT_ID, &staged, &fingerprint())),
        FakeStage::new(staged_facts(staged.clone(), live_ref(), 1, granted(&["read", "write"]))),
    );
    assert!(matches!(
        first
            .continue_exchange(PostExchangeRequest::new(
                types::AuthorizationAttemptId {
                    value: ATTEMPT_ID.to_owned()
                },
                staged
            ))
            .await
            .expect("first"),
        PostExchangeOutcome::Completed { .. }
    ));

    let reconnect = attempts_v1::Reconnect {
        expected_authorization_generation: 1,
        expected_fingerprint: fingerprint().into(),
    };
    drive_to_exchanging(&fixture_reconnect, "attempt-2", Some(reconnect)).await;
    let staged = SecretVersionRef {
        secret: SecretRef { id: "f".repeat(43) }.into(),
        version: 1,
    };
    let mismatch_service = service(
        &fixture_reconnect,
        FakeIdentity::new(identity_receipt("attempt-2", &staged, &other_fingerprint())),
        FakeStage::new(staged_facts(staged.clone(), live_ref(), 2, granted(&["read", "write"]))),
    );
    assert!(matches!(
        mismatch_service
            .continue_exchange(PostExchangeRequest::new(
                types::AuthorizationAttemptId {
                    value: "attempt-2".to_owned()
                },
                staged
            ))
            .await
            .expect("mismatch"),
        PostExchangeOutcome::Failed {
            reason: attempts_v1::AuthorizationFailureReason::AccountMismatch,
            ..
        }
    ));
    let (connection, _) = fixture_reconnect
        .runtime
        .load_connection(&parent(), CONNECTION_ID)
        .await
        .expect("connection");
    assert_eq!(
        connection
            .present()
            .expect("present")
            .authorization
            .as_option()
            .expect("authorization")
            .authorization_generation,
        1
    );
}

#[derive(Clone)]
struct ProbeAndCustodyReceipts {
    receipt: exchange_v1::AccountIdentityReceipt,
    receipts: NatsAccountIdentityReceipts,
}

impl AccountIdentity for ProbeAndCustodyReceipts {
    async fn probe(&self, _request: IdentityProbeRequest) -> Result<ProbedIdentity, IdentityError> {
        Ok(ProbedIdentity {
            receipt: self.receipt.clone(),
            granted_scopes: None,
        })
    }

    async fn receipt(
        &self,
        attempt_ref: &types::AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
        correlation_id: &types::AuditCorrelationId,
    ) -> Result<Option<exchange_v1::AccountIdentityReceipt>, IdentityError> {
        self.receipts
            .receipt(attempt_ref, staged_bundle_ref, correlation_id)
            .await
    }
}

fn attempt_ref(attempt_id: &str) -> types::AuthorizationAttemptRef {
    types::AuthorizationAttemptRef {
        attempt_id: types::AuthorizationAttemptId {
            value: attempt_id.to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    }
}

fn stage_attempt_ref(attempt_id: &str, staged: &SecretVersionRef) -> exchange_v1::AttemptRef {
    exchange_v1::AttemptRef {
        attempt: attempt_ref(attempt_id).into(),
        staged_bundle_ref: staged.clone().into(),
    }
}

async fn serve_once<Req, Resp>(
    client: async_nats::Client,
    subject: &'static str,
    response: Resp,
) -> tokio::task::JoinHandle<Req>
where
    Req: buffa::Message + Send + 'static,
    Resp: buffa::Message + Send + 'static,
{
    let mut subscription = client.subscribe(subject).await.expect("subscribe");
    tokio::spawn(async move {
        let message = subscription.next().await.expect("request");
        let request = Req::decode_from_slice(&message.payload).expect("decode request");
        let reply = message.reply.expect("reply subject");
        client
            .publish(reply, response.encode_to_vec().into())
            .await
            .expect("publish response");
        request
    })
}

fn stage_response(stage: exchange_v1::StagedTokenBundle) -> exchange_v1::GetStagedTokenBundleResponse {
    exchange_v1::GetStagedTokenBundleResponse {
        result: Some(exchange_v1::get_staged_token_bundle_response::Result::from(stage)),
    }
}

fn protection_response(protection: types::StagePromotionProtection) -> exchange_v1::ProtectStagePromotionResponse {
    exchange_v1::ProtectStagePromotionResponse {
        result: Some(exchange_v1::protect_stage_promotion_response::Result::from(protection)),
    }
}

fn promotion_response(
    protection: types::StagePromotionProtection,
    live_bundle_generation: u64,
    live_stream_revision: u64,
) -> exchange_v1::PromoteTokenBundleResponse {
    exchange_v1::PromoteTokenBundleResponse {
        result: Some(exchange_v1::promote_token_bundle_response::Result::from(
            exchange_v1::TokenBundlePromotion {
                protection: protection.into(),
                live_bundle_ref: SecretVersionRef {
                    secret: live_ref().into(),
                    version: 1,
                }
                .into(),
                live_bundle_generation,
                live_stream_revision,
            },
        )),
    }
}

#[tokio::test]
async fn production_custody_clients_recover_after_a_promotion_failure() {
    let fixture = fixture().await;
    reserve(&fixture, CONNECTION_ID).await;
    drive_to_exchanging(&fixture, ATTEMPT_ID, None).await;
    let staged = staged_ref();
    let facts = staged_facts(staged.clone(), live_ref(), 1, granted(&["read", "write"]));
    let stage = exchange_v1::StagedTokenBundle {
        stage: stage_attempt_ref(ATTEMPT_ID, &staged).into(),
        bundle: facts.bundle.clone().into(),
        live_secret_ref: facts.live_secret_ref.clone().into(),
        live_bundle_generation: facts.live_bundle_generation,
    };
    let protection = types::StagePromotionProtection {
        binding: types::StagePromotionBinding {
            attempt_ref: attempt_ref(ATTEMPT_ID).into(),
            staged_bundle_ref: staged.clone().into(),
            connection_id: types::ConnectionId {
                value: CONNECTION_ID.to_owned(),
            }
            .into(),
            authorization_generation: 1,
        }
        .into(),
        stage_stream_revision: 3,
    };
    let receipt = identity_receipt(ATTEMPT_ID, &staged, &fingerprint());
    let nats = fixture._server.client().await;
    let exchange =
        NatsSecretExchangeClient::new(nats.clone(), CUSTODY_TENANT, CUSTODY_RUNTIME_SERVICE).expect("custody");
    let identity = ProbeAndCustodyReceipts {
        receipt: receipt.clone(),
        receipts: NatsAccountIdentityReceipts::new(exchange.clone()),
    };
    let store = JetStreamPostExchangeStore::new(
        fixture.attempts.clone(),
        fixture.runtime.clone(),
        fixture.claims.clone(),
    );
    let service = PostExchangeService::new(
        parent(),
        store,
        identity,
        NatsStageCustody::new(exchange),
        FakeReleases {
            release: reviewed_release(),
        },
    )
    .with_clock(|| 1_000);

    let stage_first = serve_once::<exchange_v1::GetStagedTokenBundleRequest, _>(
        nats.clone(),
        STAGE_SUBJECT,
        stage_response(stage.clone()),
    )
    .await;
    let protect_first = serve_once::<exchange_v1::ProtectStagePromotionRequest, _>(
        nats.clone(),
        PROTECT_SUBJECT,
        protection_response(protection.clone()),
    )
    .await;
    let promote_failed = serve_once::<exchange_v1::PromoteTokenBundleRequest, _>(
        nats.clone(),
        PROMOTE_SUBJECT,
        exchange_v1::PromoteTokenBundleResponse {
            result: Some(exchange_v1::promote_token_bundle_response::Result::from(
                exchange_v1::ResolveFailure {
                    category: exchange_v1::ResolveFailureCategory::Unavailable.into(),
                    retry_after: Default::default(),
                },
            )),
        },
    )
    .await;

    let outcome = service
        .continue_exchange(PostExchangeRequest::new(
            types::AuthorizationAttemptId {
                value: ATTEMPT_ID.to_owned(),
            },
            staged.clone(),
        ))
        .await;
    assert!(matches!(outcome, Err(PostExchangeError::Unavailable(_))));

    let (attempt, _) = fixture.attempts.load(ATTEMPT_ID).await.expect("attempt");
    assert_eq!(
        attempt.present().expect("present").phase.as_known(),
        Some(attempts_v1::AuthorizationAttemptPhase::Exchanging)
    );
    let (connection, _) = fixture
        .runtime
        .load_connection(&parent(), CONNECTION_ID)
        .await
        .expect("connection");
    assert_eq!(
        connection.present().expect("present").lifecycle.as_known(),
        Some(connections_v1::ConnectionLifecycle::Active)
    );

    let stage_recovery =
        serve_once::<exchange_v1::GetStagedTokenBundleRequest, _>(nats.clone(), STAGE_SUBJECT, stage_response(stage))
            .await;
    let receipt_recovery = serve_once::<exchange_v1::GetAccountIdentityReceiptRequest, _>(
        nats.clone(),
        IDENTITY_SUBJECT,
        exchange_v1::GetAccountIdentityReceiptResponse {
            result: Some(exchange_v1::get_account_identity_receipt_response::Result::from(
                receipt,
            )),
        },
    )
    .await;
    let protect_recovery = serve_once::<exchange_v1::ProtectStagePromotionRequest, _>(
        nats.clone(),
        PROTECT_SUBJECT,
        protection_response(protection.clone()),
    )
    .await;
    let promote_recovered = serve_once::<exchange_v1::PromoteTokenBundleRequest, _>(
        nats.clone(),
        PROMOTE_SUBJECT,
        promotion_response(protection.clone(), 1, 9),
    )
    .await;

    let recovered = service.recover(ATTEMPT_ID).await.expect("recover");
    assert!(matches!(
        recovered,
        PostExchangeOutcome::Completed {
            authorization_generation: 1,
            ..
        }
    ));

    let stage_first_request = stage_first.await.expect("stage request");
    assert_eq!(stage_first_request.staged_bundle_ref.as_option(), Some(&staged));
    let stage_recovery_request = stage_recovery.await.expect("stage recovery request");
    assert!(stage_recovery_request.staged_bundle_ref.is_unset());
    let receipt_request = receipt_recovery.await.expect("receipt request");
    assert_eq!(
        receipt_request.attempt_ref.as_option(),
        Some(&stage_attempt_ref(ATTEMPT_ID, &staged))
    );
    assert_eq!(
        receipt_request.correlation_id.as_option(),
        Some(&post_exchange_correlation(&types::AuthorizationAttemptId {
            value: ATTEMPT_ID.to_owned(),
        }))
    );
    for protect in [protect_first, protect_recovery] {
        let request = protect.await.expect("protect request");
        assert_eq!(
            request
                .binding
                .as_option()
                .map(|binding| binding.authorization_generation),
            Some(1)
        );
    }
    let failed_promote = promote_failed.await.expect("failed promote request");
    assert_eq!(failed_promote.protection.as_option(), Some(&protection));
    let recovered_promote = promote_recovered.await.expect("recovered promote request");
    assert_eq!(recovered_promote.protection.as_option(), Some(&protection));

    let (attempt, _) = fixture.attempts.load(ATTEMPT_ID).await.expect("attempt");
    assert_eq!(
        attempt.present().expect("present").phase.as_known(),
        Some(attempts_v1::AuthorizationAttemptPhase::Completed)
    );
}

fn own_grant_release() -> ConnectorRelease {
    let mut release = reviewed_release();
    let definition = release.definition.as_option_mut().expect("definition");
    definition
        .authentication_methods
        .push(catalog_v1::AuthenticationMethod::UserExchange.into());
    definition.credential_roles = vec![
        catalog_v1::CredentialRoleDefinition {
            role: role("source").into(),
            kind: catalog_v1::CredentialRoleKind::OauthTokenSet.into(),
            authentication_method: catalog_v1::AuthenticationMethod::OauthAuthorizationCode.into(),
        },
        catalog_v1::CredentialRoleDefinition {
            role: role("access").into(),
            kind: catalog_v1::CredentialRoleKind::OauthTokenSet.into(),
            authentication_method: catalog_v1::AuthenticationMethod::UserExchange.into(),
        },
    ];
    definition.user_exchange = catalog_v1::UserExchangeProfile {
        protocol: Some(catalog_v1::user_exchange_profile::Protocol::TokenExchange(Box::new(
            catalog_v1::Rfc8693Grant {
                actor: Default::default(),
            },
        ))),
        subject_source: Some(catalog_v1::user_exchange_profile::SubjectSource::OwnGrantRole(
            Box::new(role("source")),
        )),
        ..Default::default()
    }
    .into();
    release
}

fn own_grant_begin(attempt_id: &str, reconnect: Option<attempts_v1::Reconnect>) -> attempts_v1::BeginAuthorization {
    let mut begin = begin_command(attempt_id, reconnect.clone());
    let mut target = target(reconnect);
    target.owner = types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
            principal_id: types::PrincipalId {
                value: "person".to_owned(),
            }
            .into(),
        }))),
    }
    .into();
    target.own_grant = attempts_v1::OwnGrantAuthorization {
        source_role: role("source").into(),
        actor_app_ref: None.into(),
    }
    .into();
    begin.target = target.into();
    begin
}

#[tokio::test]
async fn own_grant_activation_binds_the_reviewed_source_and_access_roles() {
    let fixture = fixture().await;
    reserve_with_owner(
        &fixture,
        CONNECTION_ID,
        types::ConnectionOwner {
            owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
                principal_id: types::PrincipalId {
                    value: "person".to_owned(),
                }
                .into(),
            }))),
        },
    )
    .await;
    drive_to_exchanging_with_begin(&fixture, ATTEMPT_ID, own_grant_begin(ATTEMPT_ID, None)).await;
    let staged = staged_ref();
    let store = JetStreamPostExchangeStore::new(
        fixture.attempts.clone(),
        fixture.runtime.clone(),
        fixture.claims.clone(),
    );
    let service = PostExchangeService::new(
        parent(),
        store,
        FakeIdentity::new(identity_receipt(ATTEMPT_ID, &staged, &fingerprint())),
        FakeStage::new(staged_facts(staged.clone(), live_ref(), 1, granted(&["read", "write"]))),
        FakeReleases {
            release: own_grant_release(),
        },
    )
    .with_clock(|| 1_000);

    let outcome = service
        .continue_exchange(PostExchangeRequest::new(
            types::AuthorizationAttemptId {
                value: ATTEMPT_ID.to_owned(),
            },
            staged,
        ))
        .await
        .expect("own-grant activation");
    assert!(
        matches!(
            outcome,
            PostExchangeOutcome::Completed {
                authorization_generation: 1,
                ..
            }
        ),
        "{outcome:?}"
    );

    let (connection, _) = fixture
        .runtime
        .load_connection(&parent(), CONNECTION_ID)
        .await
        .expect("connection");
    let connection = connection.present().expect("present");
    let configuration = connection
        .configuration
        .as_option()
        .and_then(|committed| committed.configuration.as_option())
        .expect("configuration");
    assert!(matches!(
        configuration
            .authentication
            .as_option()
            .and_then(|authentication| authentication.method.as_ref()),
        Some(connections_v1::authentication::Method::UserExchange(exchange))
            if matches!(
                exchange.subject_source,
                Some(connections_v1::user_exchange_grant::SubjectSource::OwnGrant(_))
            )
    ));
    let authorization = connection.authorization.as_option().expect("authorization");
    assert_eq!(authorization.bindings.len(), 2);
    assert_eq!(authorization.bindings[0].role.as_option(), Some(&role("source")));
    assert_eq!(authorization.bindings[1].role.as_option(), Some(&role("access")));
    assert!(
        authorization
            .bindings
            .iter()
            .all(|binding| binding.secret_ref.as_option() == Some(&live_ref()))
    );

    let reconnect = attempts_v1::Reconnect {
        expected_authorization_generation: 1,
        expected_fingerprint: fingerprint().into(),
    };
    let second_staged = SecretVersionRef {
        secret: SecretRef { id: "d".repeat(43) }.into(),
        version: 1,
    };
    drive_to_exchanging_with_begin(&fixture, "attempt-2", own_grant_begin("attempt-2", Some(reconnect))).await;
    let reconnect_service = PostExchangeService::new(
        parent(),
        JetStreamPostExchangeStore::new(
            fixture.attempts.clone(),
            fixture.runtime.clone(),
            fixture.claims.clone(),
        ),
        FakeIdentity::new(identity_receipt("attempt-2", &second_staged, &fingerprint())),
        FakeStage::new(staged_facts(
            second_staged.clone(),
            live_ref(),
            2,
            granted(&["read", "write"]),
        )),
        FakeReleases {
            release: own_grant_release(),
        },
    )
    .with_clock(|| 1_000);
    let reconnected = reconnect_service
        .continue_exchange(PostExchangeRequest::new(
            types::AuthorizationAttemptId {
                value: "attempt-2".to_owned(),
            },
            second_staged,
        ))
        .await
        .expect("own-grant reconnect");
    assert!(matches!(
        reconnected,
        PostExchangeOutcome::Completed {
            authorization_generation: 2,
            ..
        }
    ));
}

#[tokio::test]
async fn runtime_release_reader_reads_the_published_release() {
    let fixture = fixture().await;
    let release = reviewed_release();
    let definition = release.definition.as_option().expect("definition");
    let definition_bytes = definition.encode_to_vec();
    let command = catalog_v1::PublishConnectorRelease {
        release_id: release.release_id.clone(),
        definition: definition.clone().into(),
        definition_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: Sha256::digest(&definition_bytes).to_vec(),
        }
        .into(),
        definition_bytes,
        resource_parent: release.resource_parent.clone(),
    };
    fixture
        .runtime
        .publish_release(&PublishRelease::try_from(command).expect("valid command"))
        .await
        .expect("publish release");
    let reader = RuntimeReleaseReader::new(fixture.runtime.clone());

    let read = reader
        .release(&release_ref())
        .await
        .expect("release read")
        .expect("present");

    assert_eq!(read.release_id, release.release_id);
    assert_eq!(read.definition, release.definition);
}
