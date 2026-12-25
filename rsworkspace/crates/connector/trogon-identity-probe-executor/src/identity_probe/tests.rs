use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use futures::StreamExt as _;
use nkeys::XKey;
use sha2::Digest as _;
use trogonai_proto::connections::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_proto::connections::catalog::v1alpha1 as catalog_v1;
use trogonai_proto::connections::types::v1alpha1 as types;
use trogonai_proto::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_proto::projects::projects::v1alpha1::ProjectId;
use trogonai_proto::secrets::exchange::v1alpha1 as exchange_v1;
use trogonai_proto::secrets::v1alpha1::{SecretRef, SecretVersionRef};

use super::executor::IdentityProbeExecutor;
use super::onboarding::onboarding_consumer_name;
use super::ports::{
    AuditAcceptanceState, AuthorizedIdentityProbe, IdentityCustody, IdentityProbeAudit, IdentityProbeAuditAcceptance,
    IdentityProbeAuditRequest, IdentityProbeAuthority, IdentityProviderTransport, IdentityReceiptReader,
    ProviderIdentityResponse, StagedAccessResolver,
};
use super::profile::{
    self, LINEAR_ACCOUNT_ID_POINTER, LINEAR_GRAPHQL_HOST, LINEAR_GRAPHQL_PATH, LINEAR_GRAPHQL_PORT,
    LINEAR_IDENTITY_QUERY, LINEAR_ISSUER, LINEAR_ORGANIZATION_ID_POINTER, LinearIdentityQuery,
    REVIEWED_LINEAR_IDENTITY_QUERY,
};
use super::response::parse_identity;
use super::worker::{IdentityProbeWorker, IdentityProbeWorkerKey, PinnedCustodyXkey};
use super::{NatsIdentityProbeExchange, NatsIdentityProbeExecutor};
use trogon_connection_audit::attempt::{
    IdentityProbeAccepted, IdentityProbeAuditWriter, identity_probe_audit_stream_config,
};
use trogon_connector_control::authorization_attempts::{
    AccountIdentity, IdentityError, IdentityProbeRequest, NatsSecretExchangeClient, ProbedIdentity,
    post_exchange_correlation,
};
use trogon_nats::test_support::{CoreTestServer, JetStreamTestServer, confirm_subscribed};
use trogon_nats::{DottedNatsToken, NatsConfig, NatsTls, connect_with_inbox_prefix};

const NOW_SECONDS: i64 = 1_800_000_000;
const TOKEN: &[u8] = b"lin_api_test_secret_123";
const ACCOUNT_ID: &str = "linear-user-123";
const ORGANIZATION_ID: &str = "linear-org-456";

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(NOW_SECONDS as u64)
}

fn timestamp(seconds: i64) -> Timestamp {
    Timestamp {
        seconds,
        ..Default::default()
    }
}

fn parent() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: "project-1".to_owned(),
        }
        .into(),
    }
}

fn attempt_ref() -> types::AuthorizationAttemptRef {
    types::AuthorizationAttemptRef {
        attempt_id: types::AuthorizationAttemptId {
            value: "attempt-1".to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    }
}

fn staged_ref() -> SecretVersionRef {
    SecretVersionRef {
        secret: SecretRef { id: "a".repeat(43) }.into(),
        version: 1,
    }
}

fn correlation() -> types::AuditCorrelationId {
    let attempt_id = attempt_ref().attempt_id.as_option().cloned().expect("attempt id");
    post_exchange_correlation(&attempt_id)
}

fn issuer() -> types::Issuer {
    types::Issuer {
        value: LINEAR_ISSUER.to_owned(),
    }
}

fn linear_profile() -> &'static profile::ReviewedProfile {
    profile::profiles()
        .unwrap()
        .iter()
        .find(|p| p.request == profile::ReviewedRequest::Graphql(REVIEWED_LINEAR_IDENTITY_QUERY))
        .unwrap()
}

fn linear_probe() -> catalog_v1::IdentityProbe {
    catalog_v1::IdentityProbe {
        subject_kind: types::ProviderSubjectKind::App.into(),
        fields: vec![
            catalog_v1::IdentityProbeField {
                response_field: LINEAR_ACCOUNT_ID_POINTER.to_owned(),
                attribute: catalog_v1::ProviderAccountAttribute::AccountId.into(),
            },
            catalog_v1::IdentityProbeField {
                response_field: LINEAR_ORGANIZATION_ID_POINTER.to_owned(),
                attribute: catalog_v1::ProviderAccountAttribute::OrganizationId.into(),
            },
        ],
        request: Some(catalog_v1::identity_probe::Request::GraphqlQuery(Box::new(
            catalog_v1::IdentityGraphqlQuery {
                host: EgressHost {
                    host: LINEAR_GRAPHQL_HOST.to_owned(),
                    port: u32::from(LINEAR_GRAPHQL_PORT),
                }
                .into(),
                path: LINEAR_GRAPHQL_PATH.to_owned(),
                document: LINEAR_IDENTITY_QUERY.to_owned(),
            },
        ))),
    }
}

fn oauth_profile() -> catalog_v1::OAuthProfile {
    catalog_v1::OAuthProfile {
        endpoints: Some(catalog_v1::o_auth_profile::Endpoints::Declared(Box::new(
            catalog_v1::OAuthEndpoints {
                issuer: issuer().into(),
                authorization_url: Some("https://linear.app/oauth/authorize".to_owned()),
                exchange_url: "https://api.linear.app/oauth/token".to_owned(),
                revocation_url: Some("https://api.linear.app/oauth/revoke".to_owned()),
            },
        ))),
        pkce: catalog_v1::PkceRequirement::S256.into(),
        client_authentication_methods: vec![types::ClientAuthenticationMethod::ClientSecretBasic.into()],
        scope_separator: catalog_v1::ScopeSeparator::Comma.into(),
        scope_normalization: catalog_v1::ScopeNormalization::Exact.into(),
        required_scopes: vec![types::ProviderScope {
            value: "read".to_owned(),
        }],
        optional_scopes: Vec::new(),
        scope_omission: catalog_v1::ScopeOmission::GrantEqualsRequest.into(),
        refresh: None.into(),
        exchange_concurrency_limit: None,
        omitted_access_expiry: None.into(),
        response_mapping: None.into(),
        request_parameters: catalog_v1::OAuthRequestParameters {
            authorization: vec![catalog_v1::OAuthFixedParameter {
                key: "actor".to_owned(),
                value: "app".to_owned(),
            }],
            code_exchange: Vec::new(),
            refresh: Vec::new(),
        }
        .into(),
    }
}

fn definition(probe: catalog_v1::IdentityProbe) -> catalog_v1::ConnectorDefinition {
    catalog_v1::ConnectorDefinition {
        oauth: oauth_profile().into(),
        identity_probe: probe.into(),
        ..Default::default()
    }
}

fn release_with_definition(definition: catalog_v1::ConnectorDefinition) -> ConnectorRelease {
    let bytes = definition.encode_to_vec();
    let digest = types::Digest {
        algorithm: "sha256".to_owned(),
        value: sha2::Sha256::digest(&bytes).to_vec(),
    };
    ConnectorRelease {
        release_id: types::ConnectorReleaseId {
            value: "linear-v1".to_owned(),
        }
        .into(),
        definition: definition.into(),
        definition_digest: digest.into(),
        definition_bytes: bytes,
        standing: catalog_v1::ConnectorReleaseStanding::Published.into(),
        deprecation: None.into(),
        block_reason: None,
        resource_parent: types::ConnectorReleaseParent {
            connector_id: types::ConnectorId {
                value: "linear".to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn linear_release() -> ConnectorRelease {
    release_with_definition(definition(linear_probe()))
}

fn release_ref(release: &ConnectorRelease) -> types::ConnectorReleaseRef {
    types::ConnectorReleaseRef {
        release_id: release.release_id.clone(),
        definition_digest: release.definition_digest.clone(),
        resource_parent: release.resource_parent.clone(),
    }
}

fn request_for(release: &ConnectorRelease) -> IdentityProbeRequest {
    IdentityProbeRequest {
        attempt_ref: attempt_ref(),
        staged_bundle_ref: staged_ref(),
        connector_release: release_ref(release),
        identity_probe: release
            .definition
            .as_option()
            .and_then(|definition| definition.identity_probe.as_option())
            .cloned()
            .expect("release probe"),
        correlation_id: correlation(),
        observed_at: timestamp(NOW_SECONDS - 1),
    }
}

fn authorized_for(release: &ConnectorRelease, worker_xkey: String) -> AuthorizedIdentityProbe {
    AuthorizedIdentityProbe {
        audit: super::IdentityProbeAuditContext {
            tenant: trogonai_proto::hierarchy::v1alpha1::NodeId {
                value: "tenant-1".into(),
            },
            initiating_principal: types::PrincipalId {
                value: "person-1".into(),
            },
            connection_id: types::ConnectionId {
                value: "connection-1".into(),
            },
        },
        worker_id: "probe-worker".to_owned(),
        worker_xkey,
        attempt_ref: attempt_ref(),
        staged_bundle_ref: staged_ref(),
        connector_release: release.clone(),
        issuer: issuer(),
        correlation_id: correlation(),
        stage_written_at: now() - Duration::from_secs(10),
        attempt_expires_at: now() + Duration::from_secs(300),
    }
}

fn receipt_for(
    probe: &exchange_v1::AccountIdentityProbe,
    valid_until: Timestamp,
) -> exchange_v1::AccountIdentityReceipt {
    let identity = probe.identity.as_option().expect("identity");
    exchange_v1::AccountIdentityReceipt {
        attempt_ref: probe.attempt_ref.clone(),
        provider_account: types::ProviderAccount {
            subject_kind: types::ProviderSubjectKind::App.into(),
            fingerprint: types::ProviderAccountFingerprint {
                value: vec![7; 32],
                generation: 1,
            }
            .into(),
            account_id: Some(identity.account_id.as_option().expect("account").value.clone()),
            organization_id: Some(
                identity
                    .organization_id
                    .as_option()
                    .expect("organization")
                    .value
                    .clone(),
            ),
            workspace_id: None,
            installation_id: None,
        }
        .into(),
        claim_id: types::ProviderAccountClaimId {
            value: "g1_claim".to_owned(),
        }
        .into(),
        registry_epoch: 1,
        registry_revision: 1,
        valid_until: valid_until.into(),
    }
}

#[derive(Clone, Default)]
struct AuthorityState {
    authorized: Option<AuthorizedIdentityProbe>,
    error: Option<IdentityError>,
    calls: usize,
    delay: Duration,
}

#[derive(Clone, Default)]
struct FakeAuthority {
    state: Arc<Mutex<AuthorityState>>,
}

impl IdentityProbeAuthority for FakeAuthority {
    async fn authorize(&self, _request: &IdentityProbeRequest) -> Result<AuthorizedIdentityProbe, IdentityError> {
        let (delay, error, authorized) = {
            let mut state = self.state.lock().expect("authority lock");
            state.calls += 1;
            (state.delay, state.error.clone(), state.authorized.clone())
        };
        if let Some(error) = error {
            return Err(error);
        }
        tokio::time::sleep(delay).await;
        authorized.ok_or_else(|| IdentityError::Missing("registered identity-probe worker".to_owned()))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AuditMode {
    Acknowledge,
    Reject,
    WrongBinding,
}

#[derive(Clone)]
struct FakeAudit {
    mode: Arc<Mutex<AuditMode>>,
    requests: Arc<Mutex<Vec<IdentityProbeAuditRequest>>>,
}

impl FakeAudit {
    fn new() -> Self {
        Self {
            mode: Arc::new(Mutex::new(AuditMode::Acknowledge)),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl IdentityProbeAudit for FakeAudit {
    async fn accept(&self, request: &IdentityProbeAuditRequest) -> Result<IdentityProbeAuditAcceptance, IdentityError> {
        self.requests.lock().expect("audit requests").push(request.clone());
        match *self.mode.lock().expect("audit mode") {
            AuditMode::Acknowledge => Ok(IdentityProbeAuditAcceptance::acknowledged(
                request.worker_id.clone(),
                request.attempt_ref.clone(),
                request.staged_bundle_ref.clone(),
                request.correlation_id.clone(),
            )),
            AuditMode::Reject => Err(IdentityError::Unavailable("audit append not acknowledged".to_owned())),
            AuditMode::WrongBinding => Ok(IdentityProbeAuditAcceptance {
                worker_id: request.worker_id.clone(),
                attempt_ref: request.attempt_ref.clone(),
                staged_bundle_ref: request.staged_bundle_ref.clone(),
                correlation_id: types::AuditCorrelationId {
                    value: "another-correlation".to_owned(),
                },
                state: AuditAcceptanceState::Acknowledged,
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResolveMode {
    Good,
    WrongRecipient,
    Expired,
}

#[derive(Clone)]
struct FakeResolver {
    service: XKey,
    mode: Arc<Mutex<ResolveMode>>,
    requests: Arc<Mutex<Vec<exchange_v1::ResolveForTrustedUseRequest>>>,
}

impl FakeResolver {
    fn new(service: XKey) -> Self {
        Self {
            service,
            mode: Arc::new(Mutex::new(ResolveMode::Good)),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl StagedAccessResolver for FakeResolver {
    async fn resolve(
        &self,
        request: exchange_v1::ResolveForTrustedUseRequest,
    ) -> Result<exchange_v1::SealedAccess, IdentityError> {
        self.requests.lock().expect("resolver requests").push(request.clone());
        let requester = request
            .requester_xkey
            .as_option()
            .ok_or_else(|| IdentityError::Invalid("requester xkey missing".to_owned()))?;
        let requester = XKey::from_public_key(&requester.public_key)
            .map_err(|_| IdentityError::Invalid("requester xkey invalid".to_owned()))?;
        let mode = *self.mode.lock().expect("resolver mode");
        let recipient = if mode == ResolveMode::WrongRecipient {
            XKey::new()
        } else {
            requester
        };
        let valid_until = if mode == ResolveMode::Expired {
            now() - Duration::from_secs(1)
        } else {
            now() + Duration::from_secs(300)
        };
        Ok(exchange_v1::SealedAccess {
            xkey_sealed_value: self
                .service
                .seal(TOKEN, &recipient)
                .map_err(|_| IdentityError::Invalid("could not seal test access".to_owned()))?,
            bundle_generation: 1,
            delivery_profile: None,
            valid_until: Timestamp::from(valid_until).into(),
        })
    }
}

#[derive(Clone)]
struct FakeProvider {
    response: Arc<Mutex<Option<ProviderIdentityResponse>>>,
    error: Arc<Mutex<Option<IdentityError>>>,
    calls: Arc<Mutex<usize>>,
    queries: Arc<Mutex<Vec<LinearIdentityQuery>>>,
    bearer_matches: Arc<Mutex<Vec<bool>>>,
}

impl FakeProvider {
    fn new(body: Vec<u8>) -> Self {
        Self {
            response: Arc::new(Mutex::new(Some(ProviderIdentityResponse {
                status: 200,
                content_type: Some("application/json".to_owned()),
                content_encoding: None,
                body,
            }))),
            error: Arc::new(Mutex::new(None)),
            calls: Arc::new(Mutex::new(0)),
            queries: Arc::new(Mutex::new(Vec::new())),
            bearer_matches: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl IdentityProviderTransport for FakeProvider {
    async fn post_graphql(
        &self,
        query: &'static LinearIdentityQuery,
        bearer: &[u8],
    ) -> Result<ProviderIdentityResponse, IdentityError> {
        *self.calls.lock().expect("provider calls") += 1;
        self.queries.lock().expect("provider queries").push(*query);
        self.bearer_matches.lock().expect("bearer check").push(bearer == TOKEN);
        if let Some(error) = self.error.lock().expect("provider error").clone() {
            return Err(error);
        }
        self.response
            .lock()
            .expect("provider response")
            .clone()
            .ok_or_else(|| IdentityError::ProbeFailed("no provider response".to_owned()))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReceiptRead {
    Same,
    None,
    Different,
}

#[derive(Clone)]
struct FakeCustody {
    custody_key: XKey,
    worker: XKey,
    fingerprint_requests: Arc<Mutex<Vec<exchange_v1::FingerprintAccountIdentityRequest>>>,
    probes: Arc<Mutex<Vec<exchange_v1::AccountIdentityProbe>>>,
    receipt_reads: Arc<
        Mutex<
            Vec<(
                types::AuthorizationAttemptRef,
                SecretVersionRef,
                types::AuditCorrelationId,
            )>,
        >,
    >,
    receipt: Arc<Mutex<Option<exchange_v1::AccountIdentityReceipt>>>,
    read_mode: Arc<Mutex<ReceiptRead>>,
    fingerprint_error: Arc<Mutex<Option<IdentityError>>>,
}

impl FakeCustody {
    fn new(custody_key: XKey, worker: XKey) -> Self {
        Self {
            custody_key,
            worker,
            fingerprint_requests: Arc::new(Mutex::new(Vec::new())),
            probes: Arc::new(Mutex::new(Vec::new())),
            receipt_reads: Arc::new(Mutex::new(Vec::new())),
            receipt: Arc::new(Mutex::new(None)),
            read_mode: Arc::new(Mutex::new(ReceiptRead::Same)),
            fingerprint_error: Arc::new(Mutex::new(None)),
        }
    }
}

impl IdentityCustody for FakeCustody {
    async fn fingerprint(
        &self,
        request: exchange_v1::FingerprintAccountIdentityRequest,
    ) -> Result<exchange_v1::AccountIdentityReceipt, IdentityError> {
        self.fingerprint_requests
            .lock()
            .expect("fingerprint requests")
            .push(request.clone());
        if let Some(error) = self.fingerprint_error.lock().expect("fingerprint error").clone() {
            return Err(error);
        }
        let plaintext = self
            .custody_key
            .open(&request.xkey_sealed_probe, &self.worker)
            .map_err(|_| IdentityError::Invalid("could not open test probe".to_owned()))?;
        let probe = exchange_v1::AccountIdentityProbe::decode_from_slice(&plaintext)
            .map_err(|_| IdentityError::Invalid("could not decode test probe".to_owned()))?;
        let receipt = receipt_for(&probe, timestamp(NOW_SECONDS + 300));
        self.probes.lock().expect("probes").push(probe);
        *self.receipt.lock().expect("receipt") = Some(receipt.clone());
        Ok(receipt)
    }
}

impl IdentityReceiptReader for FakeCustody {
    async fn receipt(
        &self,
        attempt_ref: &types::AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
        correlation_id: &types::AuditCorrelationId,
    ) -> Result<Option<exchange_v1::AccountIdentityReceipt>, IdentityError> {
        self.receipt_reads.lock().expect("receipt reads").push((
            attempt_ref.clone(),
            staged_bundle_ref.clone(),
            correlation_id.clone(),
        ));
        let receipt = self.receipt.lock().expect("receipt").clone();
        Ok(match *self.read_mode.lock().expect("read mode") {
            ReceiptRead::Same => receipt,
            ReceiptRead::None => None,
            ReceiptRead::Different => receipt.map(|mut receipt| {
                receipt.registry_revision += 1;
                receipt
            }),
        })
    }
}

struct Harness<A = FakeAudit> {
    executor: IdentityProbeExecutor<FakeAuthority, A, FakeResolver, FakeProvider, FakeCustody, FakeCustody>,
    request: IdentityProbeRequest,
    authority: FakeAuthority,
    audit: A,
    resolver: FakeResolver,
    provider: FakeProvider,
    custody: FakeCustody,
}

fn harness() -> Harness {
    harness_with_audit(FakeAudit::new())
}

fn harness_with_audit<A: IdentityProbeAudit + Clone>(audit: A) -> Harness<A> {
    let worker = XKey::new();
    let worker_key = IdentityProbeWorkerKey::from_seed(&worker.seed().expect("worker seed")).expect("worker key");
    let worker_public = worker_key.public_key();
    let resolve_service = XKey::new();
    let identity_custody = XKey::new();
    let release = linear_release();
    let request = request_for(&release);
    let authority = FakeAuthority {
        state: Arc::new(Mutex::new(AuthorityState {
            authorized: Some(authorized_for(&release, worker_public)),
            error: None,
            calls: 0,
            delay: Duration::ZERO,
        })),
    };
    let resolver = FakeResolver::new(resolve_service.clone());
    let provider = FakeProvider::new(valid_graphql_body().into_bytes());
    let custody = FakeCustody::new(identity_custody.clone(), worker.clone());
    let worker = IdentityProbeWorker::new(
        "probe-worker".to_owned(),
        worker_key,
        PinnedCustodyXkey::from_public_key(&resolve_service.public_key()).expect("resolve service pin"),
        PinnedCustodyXkey::from_public_key(&identity_custody.public_key()).expect("identity custody pin"),
    );
    let executor = IdentityProbeExecutor::new(
        worker,
        authority.clone(),
        audit.clone(),
        resolver.clone(),
        provider.clone(),
        custody.clone(),
        custody.clone(),
    )
    .with_clock(|| NOW_SECONDS);
    Harness {
        executor,
        request,
        authority,
        audit,
        resolver,
        provider,
        custody,
    }
}

fn valid_graphql_body() -> String {
    format!(
        r#"{{"data":{{"viewer":{{"id":"{ACCOUNT_ID}","organization":{{"id":"{ORGANIZATION_ID}"}},"displayName":"ignored"}}}},"extensions":{{"ignored":true}}}}"#
    )
}

#[test]
fn onboarding_consumer_names_are_project_specific_and_versioned() {
    let first = onboarding_consumer_name("project-a");
    let second = onboarding_consumer_name("project-b");
    assert_ne!(first, second);
    assert!(first.starts_with("connector-onboarding-continuation-v2-"));
}

fn assert_no_dispatch(harness: &Harness) {
    assert_eq!(
        *harness.resolver.requests.lock().expect("resolver requests"),
        Vec::new()
    );
    assert_eq!(*harness.provider.calls.lock().expect("provider calls"), 0);
    assert_eq!(
        *harness
            .custody
            .fingerprint_requests
            .lock()
            .expect("fingerprint requests"),
        Vec::new()
    );
}

#[tokio::test]
async fn durable_attempt_audit_allows_only_one_probe_even_without_an_active_connection() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = js
        .create_stream(identity_probe_audit_stream_config(NonZeroUsize::MIN))
        .await
        .unwrap();
    let audit = super::AttemptIdentityProbeAudit::new(IdentityProbeAuditWriter::open(js).await.unwrap());
    let harness = harness_with_audit(audit);
    let (first, second) = tokio::join!(
        harness.executor.probe(harness.request.clone()),
        harness.executor.probe(harness.request.clone()),
    );
    assert!(first.is_ok() ^ second.is_ok());
    assert_eq!(*harness.provider.calls.lock().unwrap(), 1);
    assert_eq!(harness.resolver.requests.lock().unwrap().len(), 1);

    let attempt = &harness.request.attempt_ref;
    let key = IdentityProbeAccepted::subject_for(
        "tenant-1",
        &attempt.resource_parent.project_id.value,
        &attempt.attempt_id.value,
    )
    .unwrap();
    let stored = stream.get_last_raw_message_by_subject(&key).await.unwrap();
    let fact: IdentityProbeAccepted = serde_json::from_slice(&stored.payload).unwrap();
    assert_eq!(fact.attempt_id, attempt.attempt_id.value);
    assert_eq!(fact.initiating_principal, "person-1");
    assert_eq!(fact.connection_id, "connection-1");
    assert_eq!(fact.correlation_id, harness.request.correlation_id.value);
    assert_eq!(fact.accepted_at, now());
    assert_eq!(
        fact.release_definition_sha256.as_slice(),
        harness.request.connector_release.definition_digest.value.as_slice()
    );
}

#[tokio::test]
async fn authorization_latency_is_included_in_attempt_window_and_audit_time() {
    let mut harness = harness();
    {
        let mut state = harness.authority.state.lock().unwrap();
        state.authorized.as_mut().unwrap().attempt_expires_at = now() + Duration::from_secs(1);
        state.delay = Duration::from_millis(2_100);
    }
    let clock_start = std::time::Instant::now();
    harness.executor = harness
        .executor
        .with_clock(move || NOW_SECONDS + i64::try_from(clock_start.elapsed().as_secs()).unwrap_or(i64::MAX));
    let error = harness.executor.probe(harness.request.clone()).await.unwrap_err();
    assert!(matches!(error, IdentityError::Invalid(message) if message.contains("attempt is not open")));
    assert!(harness.audit.requests.lock().unwrap().is_empty());
    assert_no_dispatch(&harness);
}

#[tokio::test]
async fn executes_one_attempt_scoped_probe_and_hands_off_only_sealed_identity() {
    let harness = harness();
    let ProbedIdentity {
        receipt,
        granted_scopes,
    } = harness
        .executor
        .probe(harness.request.clone())
        .await
        .expect("probe succeeds");

    assert_eq!(receipt.registry_epoch, 1);
    assert!(granted_scopes.is_none());
    assert_eq!(harness.authority.state.lock().expect("authority").calls, 1);
    assert_eq!(harness.audit.requests.lock().expect("audit").len(), 1);
    assert_eq!(harness.resolver.requests.lock().expect("resolver").len(), 1);
    assert_eq!(*harness.provider.calls.lock().expect("provider"), 1);
    assert_eq!(
        harness.custody.fingerprint_requests.lock().expect("fingerprints").len(),
        1
    );
    assert!(harness.custody.receipt_reads.lock().expect("receipt reads").is_empty());
    let authoritative = AccountIdentity::receipt(&harness.executor, &attempt_ref(), &staged_ref(), &correlation())
        .await
        .expect("receipt read")
        .expect("receipt");
    assert_eq!(authoritative, receipt);
    assert_eq!(harness.custody.receipt_reads.lock().expect("receipt reads").len(), 1);

    let resolve = &harness.resolver.requests.lock().expect("resolver")[0];
    assert!(!resolve.force_refresh);
    assert_eq!(resolve.min_bundle_generation, 0);
    assert!(resolve.delivery_profile.is_none());
    assert!(!resolve.execution_ref.is_set());
    assert!(resolve.resolve_request_id.is_none());
    assert_eq!(resolve.correlation_id.as_option(), Some(&correlation()));
    assert!(matches!(
        resolve.authorization,
        Some(exchange_v1::resolve_for_trusted_use_request::Authorization::AttemptRef(
            _
        ))
    ));

    assert_eq!(
        harness.provider.queries.lock().expect("queries")[0],
        REVIEWED_LINEAR_IDENTITY_QUERY
    );
    assert!(harness.provider.bearer_matches.lock().expect("bearer check")[0]);

    let fingerprint = &harness.custody.fingerprint_requests.lock().expect("fingerprints")[0];
    assert_eq!(fingerprint.correlation_id.as_option(), Some(&correlation()));
    assert_eq!(
        fingerprint
            .attempt_ref
            .as_option()
            .and_then(|attempt| attempt.attempt.as_option()),
        Some(&attempt_ref())
    );
    let probe = &harness.custody.probes.lock().expect("probes")[0];
    assert_eq!(
        probe
            .attempt_ref
            .as_option()
            .and_then(|attempt| attempt.attempt.as_option()),
        Some(&attempt_ref())
    );
    assert_eq!(
        probe
            .attempt_ref
            .as_option()
            .and_then(|attempt| attempt.staged_bundle_ref.as_option()),
        Some(&staged_ref())
    );
    assert_eq!(
        probe.connector_definition_digest.as_option(),
        harness.request.connector_release.definition_digest.as_option()
    );
    assert_eq!(probe.subject_kind.as_known(), Some(types::ProviderSubjectKind::App));
    assert_eq!(probe.observed_at.as_option(), Some(&harness.request.observed_at));
    assert_eq!(probe.correlation_id.as_option(), Some(&correlation()));
    assert_eq!(
        probe
            .identity
            .as_option()
            .and_then(|identity| identity.account_id.as_option())
            .map(|component| component.value.as_str()),
        Some(ACCOUNT_ID)
    );
    assert_eq!(
        probe
            .identity
            .as_option()
            .and_then(|identity| identity.organization_id.as_option())
            .map(|component| component.value.as_str()),
        Some(ORGANIZATION_ID)
    );
}

#[tokio::test]
async fn unregistered_worker_is_denied_before_audit_or_any_dispatch() {
    let harness = harness();
    harness
        .authority
        .state
        .lock()
        .expect("authority")
        .authorized
        .as_mut()
        .expect("authorized")
        .worker_id = "another-worker".to_owned();

    let error = harness
        .executor
        .probe(harness.request.clone())
        .await
        .expect_err("denied");

    assert!(matches!(error, IdentityError::Invalid(_)));
    assert_eq!(harness.authority.state.lock().expect("authority").calls, 1);
    assert!(harness.audit.requests.lock().expect("audit").is_empty());
    assert_no_dispatch(&harness);
}

#[tokio::test]
async fn missing_authority_fails_closed_without_audit_or_dispatch() {
    let harness = harness();
    harness.authority.state.lock().expect("authority").error =
        Some(IdentityError::Missing("registered identity-probe worker".to_owned()));

    let error = harness
        .executor
        .probe(harness.request.clone())
        .await
        .expect_err("missing");

    assert!(matches!(error, IdentityError::Missing(_)));
    assert!(harness.audit.requests.lock().expect("audit").is_empty());
    assert_no_dispatch(&harness);
}

#[tokio::test]
async fn exact_attempt_stage_and_correlation_are_required_before_audit() {
    for mutate in [
        (|request: &mut IdentityProbeRequest| request.staged_bundle_ref.version += 1) as fn(&mut IdentityProbeRequest),
        |request| request.correlation_id.value = "other".to_owned(),
        |request| {
            request
                .connector_release
                .release_id
                .as_option_mut()
                .expect("release")
                .value = "other".to_owned()
        },
        |request| {
            request.identity_probe = catalog_v1::IdentityProbe {
                subject_kind: types::ProviderSubjectKind::App.into(),
                fields: Vec::new(),
                request: None,
            };
        },
    ] {
        let harness = harness();
        let mut request = harness.request.clone();
        mutate(&mut request);

        let error = harness.executor.probe(request).await.expect_err("binding mismatch");

        assert!(matches!(error, IdentityError::Invalid(_)));
        assert!(harness.audit.requests.lock().expect("audit").is_empty());
        assert_no_dispatch(&harness);
    }
}

#[tokio::test]
async fn audit_must_be_acknowledged_before_staged_resolve() {
    let harness = harness();
    *harness.audit.mode.lock().expect("audit mode") = AuditMode::Reject;

    let error = harness
        .executor
        .probe(harness.request.clone())
        .await
        .expect_err("audit fails");

    assert!(matches!(error, IdentityError::Unavailable(_)));
    assert_eq!(harness.audit.requests.lock().expect("audit").len(), 1);
    assert_no_dispatch(&harness);
}

#[tokio::test]
async fn mismatched_audit_acknowledgement_prevents_staged_resolve() {
    let harness = harness();
    *harness.audit.mode.lock().expect("audit mode") = AuditMode::WrongBinding;

    let error = harness
        .executor
        .probe(harness.request.clone())
        .await
        .expect_err("audit mismatch");

    assert!(matches!(error, IdentityError::Invalid(_)));
    assert_no_dispatch(&harness);
}

#[tokio::test]
async fn failed_sealed_open_never_calls_the_provider() {
    let harness = harness();
    *harness.resolver.mode.lock().expect("resolver mode") = ResolveMode::WrongRecipient;

    let error = harness
        .executor
        .probe(harness.request.clone())
        .await
        .expect_err("open fails");

    assert!(matches!(error, IdentityError::Invalid(_)));
    assert_eq!(harness.resolver.requests.lock().expect("resolver").len(), 1);
    assert_eq!(*harness.provider.calls.lock().expect("provider"), 0);
    assert!(
        harness
            .custody
            .fingerprint_requests
            .lock()
            .expect("fingerprints")
            .is_empty()
    );
}

#[tokio::test]
async fn expired_staged_access_never_calls_the_provider() {
    let harness = harness();
    *harness.resolver.mode.lock().expect("resolver mode") = ResolveMode::Expired;

    let error = harness
        .executor
        .probe(harness.request.clone())
        .await
        .expect_err("expired");

    assert!(matches!(error, IdentityError::Invalid(_)));
    assert_eq!(*harness.provider.calls.lock().expect("provider"), 0);
}

#[tokio::test]
async fn an_uncertain_provider_outcome_is_not_retried() {
    let harness = harness();
    *harness.provider.error.lock().expect("provider error") =
        Some(IdentityError::ProbeFailed("response lost after send".to_owned()));

    let error = harness
        .executor
        .probe(harness.request.clone())
        .await
        .expect_err("provider fails");

    assert!(matches!(error, IdentityError::ProbeFailed(_)));
    assert_eq!(*harness.provider.calls.lock().expect("provider"), 1);
    assert!(
        harness
            .custody
            .fingerprint_requests
            .lock()
            .expect("fingerprints")
            .is_empty()
    );
}

#[tokio::test]
async fn an_unavailable_provider_result_is_not_retried() {
    let harness = harness();
    *harness.provider.error.lock().expect("provider error") =
        Some(IdentityError::Unavailable("provider transport".to_owned()));

    let error = harness
        .executor
        .probe(harness.request.clone())
        .await
        .expect_err("provider fails");

    assert!(matches!(error, IdentityError::ProbeFailed(_)));
    assert_eq!(*harness.provider.calls.lock().expect("provider"), 1);
    assert!(
        harness
            .custody
            .fingerprint_requests
            .lock()
            .expect("fingerprints")
            .is_empty()
    );
}

#[tokio::test]
async fn an_uncertain_fingerprint_does_not_repeat_the_provider_call() {
    let harness = harness();
    *harness.custody.fingerprint_error.lock().expect("fingerprint error") =
        Some(IdentityError::Unavailable("fingerprint reply lost".to_owned()));

    let error = harness
        .executor
        .probe(harness.request.clone())
        .await
        .expect_err("fingerprint uncertain");

    assert!(matches!(error, IdentityError::ProbeFailed(_)));
    assert_eq!(*harness.provider.calls.lock().expect("provider"), 1);
    assert_eq!(
        harness.custody.fingerprint_requests.lock().expect("fingerprints").len(),
        1
    );
}

#[tokio::test]
async fn receipt_read_uses_connector_controls_authoritative_path() {
    let harness = harness();
    *harness.custody.read_mode.lock().expect("read mode") = ReceiptRead::Different;

    let receipt = harness
        .executor
        .probe(harness.request.clone())
        .await
        .expect("probe")
        .receipt;
    let authoritative = AccountIdentity::receipt(&harness.executor, &attempt_ref(), &staged_ref(), &correlation())
        .await
        .expect("receipt read")
        .expect("receipt");

    assert_ne!(authoritative, receipt);
    assert_eq!(
        harness.custody.fingerprint_requests.lock().expect("fingerprints").len(),
        1
    );
    assert_eq!(harness.custody.receipt_reads.lock().expect("receipt reads").len(), 1);
}

#[tokio::test]
async fn an_absent_authoritative_receipt_is_reported_as_absence() {
    let harness = harness();
    *harness.custody.read_mode.lock().expect("read mode") = ReceiptRead::None;

    let receipt = AccountIdentity::receipt(&harness.executor, &attempt_ref(), &staged_ref(), &correlation())
        .await
        .expect("receipt read");

    assert!(receipt.is_none());
    assert_eq!(harness.custody.receipt_reads.lock().expect("receipt reads").len(), 1);
}

#[test]
fn parser_rejects_duplicate_members_depth_and_partial_graphql() {
    let duplicate = br#"{"data":{"viewer":{"id":"a","id":"b","organization":{"id":"o"}}}}"#;
    assert!(matches!(
        parse_identity(&response(duplicate), TOKEN, linear_profile()),
        Err(IdentityError::ProbeFailed(_))
    ));

    let deep = format!(
        "{{\"data\":{}{}0{}{}}}",
        "[".repeat(40),
        "[".repeat(0),
        "]".repeat(40),
        ""
    );
    assert!(matches!(
        parse_identity(&response(deep.as_bytes()), TOKEN, linear_profile()),
        Err(IdentityError::ProbeFailed(_))
    ));

    for body in [
        br#"{"data":{"viewer":{"id":"a","organization":{"id":"o"}}},"errors":[{"message":"no"}]}"#.as_slice(),
        br#"{"data":{"viewer":{"id":"a","organization":null}}}"#.as_slice(),
        br#"{"data":{"viewer":{"id":7,"organization":{"id":"o"}}}}"#.as_slice(),
        br#"{"data":null}"#.as_slice(),
        br#"[]"#.as_slice(),
    ] {
        assert!(matches!(
            parse_identity(&response(body), TOKEN, linear_profile()),
            Err(IdentityError::ProbeFailed(_))
        ));
    }
}

#[test]
fn parser_discards_undeclared_fields_but_rejects_credential_echo() {
    let body = format!(
        r#"{{"data":{{"viewer":{{"id":"{ACCOUNT_ID}","organization":{{"id":"{ORGANIZATION_ID}"}},"email":"not-read@example.invalid"}}}},"extra":{{"nested":[1,2,3]}}}}"#
    );
    let identity = parse_identity(&response(body.as_bytes()), TOKEN, linear_profile()).expect("identity");
    assert_eq!(
        identity.account_id.as_option().map(|value| value.value.as_str()),
        Some(ACCOUNT_ID)
    );
    assert_eq!(
        identity.organization_id.as_option().map(|value| value.value.as_str()),
        Some(ORGANIZATION_ID)
    );

    let echoed = format!(
        r#"{{"data":{{"viewer":{{"id":"{}","organization":{{"id":"o"}}}}}}}}"#,
        String::from_utf8_lossy(TOKEN)
    );
    assert!(matches!(
        parse_identity(&response(echoed.as_bytes()), TOKEN, linear_profile()),
        Err(IdentityError::ProbeFailed(_))
    ));
}

#[test]
fn reviewed_profile_rejects_another_endpoint_issuer_or_query() {
    let release = linear_release();
    let expected_ref = release_ref(&release);
    let mut probe = linear_probe();
    if let Some(catalog_v1::identity_probe::Request::GraphqlQuery(query)) = probe.request.as_mut() {
        query.path = "/other".to_owned();
    }
    assert!(
        profile::validate_release(profile::profiles().unwrap(), &release, &expected_ref, &probe, &issuer()).is_err()
    );

    let mut probe = linear_probe();
    probe.subject_kind = types::ProviderSubjectKind::User.into();
    assert!(
        profile::validate_release(profile::profiles().unwrap(), &release, &expected_ref, &probe, &issuer()).is_err()
    );

    let other_issuer = types::Issuer {
        value: "https://issuer.example.invalid".to_owned(),
    };
    assert!(
        profile::validate_release(
            profile::profiles().unwrap(),
            &release,
            &expected_ref,
            &linear_probe(),
            &other_issuer
        )
        .is_err()
    );
}

#[tokio::test]
async fn nats_composition_runs_the_probe_on_the_worker_route_with_pinned_custody_keys() {
    const TENANT: &str = "tenant";
    const WORKER_SERVICE: &str = "probe-worker";
    const CONNECTIONS_SERVICE: &str = "connections";

    let server = CoreTestServer::start().await;
    let config = NatsConfig::from_url(server.address()).with_tls(NatsTls::Disabled);
    let worker_exchange = NatsIdentityProbeExchange::connect(&config, TENANT, WORKER_SERVICE, Duration::from_secs(2))
        .await
        .expect("worker exchange");
    let connections_inbox =
        DottedNatsToken::new(format!("_INBOX.{TENANT}.service.{CONNECTIONS_SERVICE}")).expect("connections inbox");
    let connections_client = connect_with_inbox_prefix(&config, Duration::from_secs(2), &connections_inbox)
        .await
        .expect("connections client");
    let connections =
        NatsSecretExchangeClient::new(connections_client, TENANT, CONNECTIONS_SERVICE).expect("connections exchange");

    let worker_xkey = XKey::new();
    let worker_key = IdentityProbeWorkerKey::from_seed(&worker_xkey.seed().expect("worker seed")).expect("worker key");
    let worker_public = worker_key.public_key();
    let resolve_service = XKey::new();
    let custody_key = XKey::new();
    let release = linear_release();
    let authority = FakeAuthority {
        state: Arc::new(Mutex::new(AuthorityState {
            authorized: Some(authorized_for(&release, worker_public)),
            error: None,
            calls: 0,
            delay: Duration::ZERO,
        })),
    };
    let audit = FakeAudit::new();
    let provider = FakeProvider::new(valid_graphql_body().into_bytes());
    let worker = IdentityProbeWorker::new(
        WORKER_SERVICE.to_owned(),
        worker_key,
        PinnedCustodyXkey::from_public_key(&resolve_service.public_key()).expect("resolve pin"),
        PinnedCustodyXkey::from_public_key(&custody_key.public_key()).expect("custody pin"),
    );
    let executor = NatsIdentityProbeExecutor::new(
        worker,
        authority.clone(),
        audit.clone(),
        provider.clone(),
        worker_exchange,
        connections,
    )
    .with_clock(|| NOW_SECONDS);

    let resolver = FakeResolver::new(resolve_service);
    let custody = FakeCustody::new(custody_key, worker_xkey);
    let subscriber = async_nats::connect(server.address()).await.expect("subscriber");
    let mut resolve_subscription = subscriber
        .subscribe(format!(
            "{TENANT}.secrets.v1.service.{WORKER_SERVICE}.SecretExchangeService.ResolveForTrustedUse"
        ))
        .await
        .expect("resolve subscription");
    let mut fingerprint_subscription = subscriber
        .subscribe(format!(
            "{TENANT}.secrets.v1.service.{WORKER_SERVICE}.SecretExchangeService.FingerprintAccountIdentity"
        ))
        .await
        .expect("fingerprint subscription");
    confirm_subscribed(&subscriber).await.expect("confirm subscriptions");
    let resolve_task = tokio::spawn({
        let subscriber = subscriber.clone();
        async move {
            let message = resolve_subscription.next().await.expect("resolve request");
            let request =
                exchange_v1::ResolveForTrustedUseRequest::decode_from_slice(&message.payload).expect("decode resolve");
            let access = resolver.resolve(request.clone()).await.expect("seal access");
            let reply = message.reply.expect("resolve reply");
            subscriber
                .publish(
                    reply,
                    exchange_v1::ResolveForTrustedUseResponse {
                        result: Some(exchange_v1::resolve_for_trusted_use_response::Result::Access(Box::new(
                            access,
                        ))),
                    }
                    .encode_to_vec()
                    .into(),
                )
                .await
                .expect("publish resolve");
            subscriber.flush().await.expect("flush resolve");
            request
        }
    });
    let fingerprint_task = tokio::spawn(async move {
        let message = fingerprint_subscription.next().await.expect("fingerprint request");
        let request = exchange_v1::FingerprintAccountIdentityRequest::decode_from_slice(&message.payload)
            .expect("decode fingerprint");
        let receipt = custody.fingerprint(request.clone()).await.expect("fingerprint receipt");
        let reply = message.reply.expect("fingerprint reply");
        subscriber
            .publish(
                reply,
                exchange_v1::FingerprintAccountIdentityResponse {
                    result: Some(exchange_v1::fingerprint_account_identity_response::Result::Identified(
                        Box::new(receipt),
                    )),
                }
                .encode_to_vec()
                .into(),
            )
            .await
            .expect("publish fingerprint");
        subscriber.flush().await.expect("flush fingerprint");
        request
    });

    let probed = executor
        .probe(request_for(&release))
        .await
        .expect("probe through NATS composition");

    let resolve = resolve_task.await.expect("resolve task");
    let fingerprint = fingerprint_task.await.expect("fingerprint task");
    assert_eq!(
        resolve.requester_xkey.as_option().expect("requester").public_key,
        executor.worker_public_key()
    );
    assert_eq!(
        fingerprint
            .attempt_ref
            .as_option()
            .expect("attempt")
            .staged_bundle_ref
            .as_option()
            .expect("staged ref"),
        &staged_ref()
    );
    assert_eq!(probed.receipt.registry_epoch, 1);
    assert_eq!(probed.granted_scopes, None);
    assert_eq!(*provider.calls.lock().expect("provider"), 1);
    assert_eq!(authority.state.lock().expect("authority").calls, 1);
    assert_eq!(audit.requests.lock().expect("audit").len(), 1);
}

fn response(body: &[u8]) -> ProviderIdentityResponse {
    ProviderIdentityResponse {
        status: 200,
        content_type: Some("application/json; charset=utf-8".to_owned()),
        content_encoding: None,
        body: body.to_vec(),
    }
}

#[test]
fn reviewed_graphql_profile_selects_the_destination_and_identity_fields_together() {
    let profiles: Vec<profile::ReviewedProfile> = serde_json::from_str(r#"[{
        "issuer":"https://accounts.example.org",
        "authorization_url":"https://accounts.example.org/authorize",
        "exchange_url":"https://accounts.example.org/token",
        "scope_separator":"space",
        "required_scopes":["profile"],
        "authorization_parameters":[],
        "request":{"graphql":{"host":"api.example.org","port":8443,"path":"/v2/graphql","document":"query Identity { me { key team } }"}},
        "account_pointer":"/data/me/key",
        "organization_pointer":"/data/me/team"
    }]"#).unwrap();
    let issuer = types::Issuer {
        value: "https://accounts.example.org".into(),
    };
    let mut probe = linear_probe();
    probe.fields[0].response_field = "/data/me/key".into();
    probe.fields[1].response_field = "/data/me/team".into();
    probe.request = Some(catalog_v1::identity_probe::Request::GraphqlQuery(Box::new(
        catalog_v1::IdentityGraphqlQuery {
            host: EgressHost {
                host: "api.example.org".into(),
                port: 8443,
            }
            .into(),
            path: "/v2/graphql".into(),
            document: "query Identity { me { key team } }".into(),
        },
    )));
    let mut oauth = oauth_profile();
    oauth.endpoints = Some(catalog_v1::o_auth_profile::Endpoints::Declared(Box::new(
        catalog_v1::OAuthEndpoints {
            issuer: issuer.clone().into(),
            authorization_url: Some("https://accounts.example.org/authorize".into()),
            exchange_url: "https://accounts.example.org/token".into(),
            revocation_url: None,
        },
    )));
    oauth.request_parameters = None.into();
    oauth.scope_separator = catalog_v1::ScopeSeparator::Space.into();
    oauth.required_scopes[0].value = "profile".into();
    let release = release_with_definition(catalog_v1::ConnectorDefinition {
        oauth: oauth.into(),
        identity_probe: probe.clone().into(),
        ..Default::default()
    });
    let pin = release_ref(&release);
    assert!(profile::validate_release(profile::profiles().unwrap(), &release, &pin, &probe, &issuer).is_err());
    let selected = profile::validate_release(&profiles, &release, &pin, &probe, &issuer).unwrap();
    assert_eq!(
        selected.request.url().unwrap().as_str(),
        "https://api.example.org:8443/v2/graphql"
    );
    let body = response(br#"{"data":{"me":{"key":"user","team":"org"}}}"#);
    let identity = parse_identity(&body, TOKEN, selected).unwrap();
    assert_eq!(identity.account_id.as_option().unwrap().value, "user");
    assert_eq!(identity.organization_id.as_option().unwrap().value, "org");
    assert!(parse_identity(&body, TOKEN, linear_profile()).is_err());
}

#[tokio::test]
async fn recomputed_digest_cannot_authorize_a_changed_exchange_url() {
    let mut harness = harness();
    let mut oauth = oauth_profile();
    let Some(catalog_v1::o_auth_profile::Endpoints::Declared(endpoints)) = oauth.endpoints.as_mut() else {
        panic!("expected declared endpoints");
    };
    endpoints.exchange_url = "https://other.example.org/token".into();
    let release = release_with_definition(catalog_v1::ConnectorDefinition {
        oauth: oauth.into(),
        ..definition(linear_probe())
    });
    harness.request = request_for(&release);
    harness
        .authority
        .state
        .lock()
        .unwrap()
        .authorized
        .as_mut()
        .unwrap()
        .connector_release = release;
    assert!(matches!(
        harness.executor.probe(harness.request.clone()).await,
        Err(IdentityError::Invalid(_))
    ));
    assert_no_dispatch(&harness);
}

#[test]
fn reviewed_destination_must_round_trip_without_changing_host_or_path() {
    for (host, path) in [
        ("user@api.example.org", "/graphql"),
        ("api.example.org", "/a/../graphql"),
        ("api.example.org", "/graphql?other"),
    ] {
        let query = profile::IdentityQuery {
            host,
            path,
            ..REVIEWED_LINEAR_IDENTITY_QUERY
        };
        assert!(query.url().is_err());
    }
}

#[test]
fn reviewed_graphql_query_and_mapping_cannot_be_replaced_by_a_release() {
    let mut destination = linear_probe();
    let Some(catalog_v1::identity_probe::Request::GraphqlQuery(query)) = destination.request.as_mut() else {
        panic!("expected GraphQL");
    };
    query.host = EgressHost {
        host: "other.example.org".into(),
        port: 443,
    }
    .into();
    let mut mapping = linear_probe();
    mapping.fields[0].response_field = "/data/viewer/displayName".into();
    for probe in [destination, mapping] {
        let release = release_with_definition(definition(probe.clone()));
        assert!(
            profile::validate_release(
                profile::profiles().unwrap(),
                &release,
                &release_ref(&release),
                &probe,
                &issuer()
            )
            .is_err()
        );
    }
}

#[test]
fn reviewed_get_matches_only_the_declared_route_and_reads_strict_json() {
    let profiles: Vec<profile::ReviewedProfile> = serde_json::from_str(
        r#"[{
        "issuer":"https://accounts.example.org",
        "authorization_url":"https://accounts.example.org/authorize",
        "exchange_url":"https://accounts.example.org/token",
        "scope_separator":"space",
        "required_scopes":["profile"],
        "authorization_parameters":[],
        "request":{"http_get":{"host":"api.example.org","port":443,"path":"/me"}},
        "account_pointer":"/id",
        "organization_pointer":"/team/id"
    }]"#,
    )
    .unwrap();
    let issuer = types::Issuer {
        value: "https://accounts.example.org".into(),
    };
    let mut probe = linear_probe();
    probe.fields[0].response_field = "/id".into();
    probe.fields[1].response_field = "/team/id".into();
    probe.request = Some(catalog_v1::identity_probe::Request::HttpGet(Box::new(
        catalog_v1::IdentityHttpGet {
            host: EgressHost {
                host: "api.example.org".into(),
                port: 443,
            }
            .into(),
            path: "/me".into(),
        },
    )));
    let mut oauth = oauth_profile();
    oauth.endpoints = Some(catalog_v1::o_auth_profile::Endpoints::Declared(Box::new(
        catalog_v1::OAuthEndpoints {
            issuer: issuer.clone().into(),
            authorization_url: Some("https://accounts.example.org/authorize".into()),
            exchange_url: "https://accounts.example.org/token".into(),
            revocation_url: None,
        },
    )));
    oauth.request_parameters = None.into();
    oauth.scope_separator = catalog_v1::ScopeSeparator::Space.into();
    oauth.required_scopes[0].value = "profile".into();
    let release_for = |probe: &catalog_v1::IdentityProbe| {
        release_with_definition(catalog_v1::ConnectorDefinition {
            oauth: oauth.clone().into(),
            identity_probe: probe.clone().into(),
            ..Default::default()
        })
    };
    let release = release_for(&probe);
    let selected = profile::validate_release(&profiles, &release, &release_ref(&release), &probe, &issuer).unwrap();
    let transport = super::ReqwestIdentityTransport::new().unwrap();
    let built = transport.build_request(selected.request).unwrap().build().unwrap();
    assert_eq!(built.method(), reqwest::Method::GET);
    assert_eq!(built.url().as_str(), "https://api.example.org/me");
    assert!(built.body().is_none());
    let body = response(br#"{"id":"a","team":{"id":"t"}}"#);
    let identity = parse_identity(&body, TOKEN, selected).unwrap();
    assert_eq!(identity.account_id.as_option().unwrap().value, "a");
    assert_eq!(identity.organization_id.as_option().unwrap().value, "t");
    for invalid in [
        br#"{"ok":false,"id":"a","team":{"id":"t"}}"#.as_slice(),
        br#"{"id":"a","id":"b","team":{"id":"t"}}"#.as_slice(),
        br#"{"error":"failed","id":"a","team":{"id":"t"}}"#.as_slice(),
    ] {
        assert!(parse_identity(&response(invalid), TOKEN, selected).is_err());
    }
    let mut wrong_type = body;
    wrong_type.content_type = Some("application/graphql-response+json".into());
    assert!(parse_identity(&wrong_type, TOKEN, selected).is_err());
    if let Some(catalog_v1::identity_probe::Request::HttpGet(get)) = probe.request.as_mut() {
        get.path = "/different".into();
    }
    let changed = release_for(&probe);
    assert!(profile::validate_release(&profiles, &changed, &release_ref(&changed), &probe, &issuer).is_err());
}
