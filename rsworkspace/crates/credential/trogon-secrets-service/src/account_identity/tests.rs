use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_nats::jetstream::{self, kv};
use buffa::{Enumeration as _, Message as _, MessageField};
use grpc_nats_micro::ContentType;
use grpc_nats_micro::status_codec::decode_reply;
use nkeys::{KeyPair, XKey};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use trogon_credential_domain::RuntimeServiceId;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::time::FixedEpochClock;
use trogon_std::{EpochClock, SecretString};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionOwner, ConnectorId,
    ConnectorReleaseId, ConnectorReleaseParent, ConnectorReleaseRef, Digest, ProjectOwner, ProjectResourceParent,
    ProviderAccountFingerprint, ProviderAccountIdentityInput, ProviderAppId, ProviderAppParent, ProviderAppRef,
    ProviderIdentityComponent, ProviderSubjectKind, connection_owner, provider_app_parent,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_exchange_proto::v1alpha1::{
    AccountIdentityFailureReason, AccountIdentityProbe, AttemptRef, FingerprintAccountIdentityRequest,
    FingerprintAccountIdentityResponse, GetAccountIdentityReceiptRequest, GetAccountIdentityReceiptResponse,
    fingerprint_account_identity_response, get_account_identity_receipt_response,
};

use super::framing::frame_with_tenant_key;
use super::*;
use crate::{RequesterXkey, TenantAccount};

const PROJECT: &str = "project-test";
const NOW_SECS: u64 = 1_800_000_000;

#[derive(Clone, Default)]
struct MemoryStore {
    state: Arc<Mutex<MemoryState>>,
}

#[derive(Default)]
struct MemoryState {
    revision: u64,
    image: Option<RegistryImage>,
}

impl MemoryStore {
    fn image(&self) -> Option<RegistryImage> {
        self.state.lock().unwrap().image.clone()
    }
}

impl AccountIdentityStore for MemoryStore {
    async fn read(&self, _scope: &RegistryScope) -> Result<Option<StoredRegistry>, RegistryStoreError> {
        let state = self.state.lock().unwrap();
        Ok(state
            .image
            .clone()
            .map(|image| StoredRegistry::new(state.revision, image)))
    }

    async fn create(&self, _scope: &RegistryScope, image: RegistryImage) -> Result<StoredRegistry, RegistryStoreError> {
        let mut state = self.state.lock().unwrap();
        if state.image.is_some() {
            return Err(RegistryStoreError::Conflict);
        }
        state.revision += 1;
        state.image = Some(image);
        Ok(StoredRegistry::new(state.revision, state.image.clone().unwrap()))
    }

    async fn compare_and_swap(
        &self,
        _scope: &RegistryScope,
        expected_store_revision: u64,
        image: RegistryImage,
    ) -> Result<StoredRegistry, RegistryStoreError> {
        let mut state = self.state.lock().unwrap();
        if state.revision != expected_store_revision || state.image.is_none() {
            return Err(RegistryStoreError::Conflict);
        }
        state.revision += 1;
        state.image = Some(image);
        Ok(StoredRegistry::new(state.revision, state.image.clone().unwrap()))
    }
}

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant")
}

fn service_id(value: &str) -> RuntimeServiceId {
    RuntimeServiceId::new(value).expect("service id")
}

fn scope(tenant: &TenantAccount) -> RegistryScope {
    RegistryScope::new(tenant.clone(), PROJECT).expect("scope")
}

fn keyring() -> AdmittedKeyRing {
    AdmittedKeyRing::new(1, 7, BTreeSet::from([7]), 1).expect("keyring")
}

fn key_bytes() -> [u8; 32] {
    [7; 32]
}

fn key_authority(scope: &RegistryScope) -> StaticAccountIdentityKeys {
    StaticAccountIdentityKeys::new([(
        scope.clone(),
        StaticKeyRing::new(keyring(), [(7, AccountIdentityKey::from_bytes(key_bytes()))]).expect("static key ring"),
    )])
    .expect("static keys")
}

fn attempt_ref(attempt: &str) -> AuthorizationAttemptRef {
    AuthorizationAttemptRef {
        attempt_id: MessageField::some(AuthorizationAttemptId {
            value: attempt.to_owned(),
        }),
        resource_parent: MessageField::some(ProjectResourceParent {
            project_id: MessageField::some(ProjectId {
                value: PROJECT.to_owned(),
            }),
        }),
    }
}

fn staged_ref(version: u64) -> SecretVersionRef {
    SecretVersionRef {
        secret: MessageField::some(SecretRef {
            id: "staged-secret".to_owned(),
        }),
        version,
    }
}

fn wire_attempt(attempt: &AuthorizationAttemptRef, staged: &SecretVersionRef) -> AttemptRef {
    AttemptRef {
        attempt: MessageField::some(attempt.clone()),
        staged_bundle_ref: MessageField::some(staged.clone()),
    }
}

fn correlation(value: &str) -> AuditCorrelationId {
    AuditCorrelationId {
        value: value.to_owned(),
    }
}

fn identity_input(account: &str, subject: Option<&str>) -> ProviderAccountIdentityInput {
    ProviderAccountIdentityInput {
        account_id: MessageField::some(ProviderIdentityComponent {
            value: account.to_owned(),
        }),
        subject_id: subject
            .map(|value| ProviderIdentityComponent {
                value: value.to_owned(),
            })
            .into(),
        organization_id: MessageField::none(),
        workspace_id: MessageField::none(),
        installation_id: MessageField::none(),
    }
}

fn authorized_attempt(tenant: &TenantAccount, attempt: &str, correlation_id: &AuditCorrelationId) -> AuthorizedAttempt {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS);
    AuthorizedAttempt {
        tenant: tenant.clone(),
        attempt_ref: attempt_ref(attempt),
        staged_bundle_ref: staged_ref(1),
        correlation_id: correlation_id.clone(),
        attempt_expires_at: now + Duration::from_secs(300),
        stage_written_at: now - Duration::from_secs(10),
        connector_definition_digest: Digest {
            algorithm: "sha256".to_owned(),
            value: vec![9; 32],
        },
        subject_kind: ProviderSubjectKind::User,
        identity_requirements: IdentityComponentRequirements {
            subject_id: true,
            organization_id: false,
            workspace_id: false,
            installation_id: false,
        },
        boundary: FingerprintBoundary {
            tenant: tenant.clone(),
            custody_project_id: PROJECT.to_owned(),
            owner: IdentityOwner::Project(PROJECT.to_owned()),
            connector_id: "provider-test".to_owned(),
            exact_issuer: "https://issuer.example.invalid".to_owned(),
            app: IdentityAppBoundary::Project {
                project_id: PROJECT.to_owned(),
                provider_app_id: "app-test".to_owned(),
            },
            canonical_resource: Some("https://api.example.invalid".to_owned()),
            subject_kind: ProviderSubjectKind::User,
        },
        probe_supported: true,
    }
}

#[derive(Clone)]
struct TestAuthority {
    connections: RuntimeServiceId,
    worker: RuntimeServiceId,
    worker_xkey: RequesterXkey,
    attempts: BTreeMap<String, AuthorizedAttempt>,
}

impl TestAuthority {
    fn new(
        connections: &str,
        worker: &str,
        worker_xkey: RequesterXkey,
        attempts: impl IntoIterator<Item = AuthorizedAttempt>,
    ) -> Self {
        Self {
            connections: service_id(connections),
            worker: service_id(worker),
            worker_xkey,
            attempts: attempts
                .into_iter()
                .map(|attempt| {
                    (
                        attempt
                            .attempt_ref
                            .attempt_id
                            .as_option()
                            .expect("attempt id")
                            .value
                            .clone(),
                        attempt,
                    )
                })
                .collect(),
        }
    }

    fn attempt(&self, attempt: &AttemptRef) -> Result<AuthorizedAttempt, AuthorityError> {
        let id = attempt
            .attempt
            .as_option()
            .and_then(|attempt| attempt.attempt_id.as_option())
            .ok_or(AuthorityError::Denied)?;
        self.attempts.get(&id.value).cloned().ok_or(AuthorityError::Denied)
    }
}

impl AccountIdentityAuthority for TestAuthority {
    async fn admit_connections(
        &self,
        caller: &AccountIdentityCaller,
        attempt: &AttemptRef,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<AuthorizedAttempt, AuthorityError> {
        if caller.service() != &self.connections {
            return Err(AuthorityError::Denied);
        }
        self.attempt(attempt)
    }

    async fn admit_probe(
        &self,
        caller: &AccountIdentityCaller,
        attempt: &AttemptRef,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<AuthorizedProbeWorker, AuthorityError> {
        if caller.service() != &self.worker {
            return Err(AuthorityError::Denied);
        }
        Ok(AuthorizedProbeWorker {
            attempt: self.attempt(attempt)?,
            worker_xkey: self.worker_xkey.clone(),
        })
    }
}

fn caller(tenant: &TenantAccount, service: &str, method: AccountIdentityMethod) -> AccountIdentityCaller {
    let subject = format!(
        "{}.secrets.v1.service.{service}.SecretExchangeService.{}",
        tenant.as_str(),
        method.name()
    );
    AccountIdentityCaller::from_subject(&subject, method).expect("caller")
}

fn probe(
    worker: &XKey,
    custody_public: &XKey,
    attempt: &AuthorizedAttempt,
    observed_at: SystemTime,
    identity: ProviderAccountIdentityInput,
) -> Vec<u8> {
    let probe = AccountIdentityProbe {
        attempt_ref: MessageField::some(wire_attempt(&attempt.attempt_ref, &attempt.staged_bundle_ref)),
        connector_definition_digest: MessageField::some(attempt.connector_definition_digest.clone()),
        subject_kind: attempt.subject_kind.into(),
        identity: MessageField::some(identity),
        observed_at: MessageField::some(observed_at.into()),
        correlation_id: MessageField::some(attempt.correlation_id.clone()),
    };
    worker.seal(&probe.encode_to_vec(), custody_public).expect("seal probe")
}

fn fingerprint_request(attempt: &AuthorizedAttempt, sealed: Vec<u8>) -> FingerprintAccountIdentityRequest {
    FingerprintAccountIdentityRequest {
        attempt_ref: MessageField::some(wire_attempt(&attempt.attempt_ref, &attempt.staged_bundle_ref)),
        xkey_sealed_probe: sealed,
        correlation_id: MessageField::some(attempt.correlation_id.clone()),
    }
}

fn get_request(
    attempt: &AuthorizedAttempt,
    staged_version: u64,
    correlation_id: AuditCorrelationId,
) -> GetAccountIdentityReceiptRequest {
    GetAccountIdentityReceiptRequest {
        attempt_ref: MessageField::some(wire_attempt(&attempt.attempt_ref, &staged_ref(staged_version))),
        correlation_id: MessageField::some(correlation_id),
    }
}

fn service_for<S: AccountIdentityStore>(
    store: S,
    authority: TestAuthority,
    scope: &RegistryScope,
    seed: &SecretString,
    clock: FixedEpochClock,
) -> AccountIdentityService<S, TestAuthority, StaticAccountIdentityKeys, XkeyAccountIdentityProbeSealer, FixedEpochClock>
{
    AccountIdentityService::new(
        store,
        authority,
        key_authority(scope),
        XkeyAccountIdentityProbeSealer::from_seed(seed).expect("sealer"),
        clock,
    )
    .expect("service")
}

fn seed() -> SecretString {
    SecretString::new(XKey::new().seed().expect("seed")).expect("secret")
}

#[derive(Debug, Deserialize)]
struct Fixture {
    public_test_key_hex: String,
    hmac_library_control: HmacControl,
    vectors: Vec<FixtureVector>,
}

#[derive(Debug, Deserialize)]
struct HmacControl {
    public_test_key_hex: String,
    data_utf8: String,
    hmac_sha256_hex: String,
}

#[derive(Debug, Deserialize)]
struct FixtureVector {
    name: String,
    input: FixtureInput,
    frame_hex: String,
    hmac_sha256_hex: String,
    claim_id: String,
}

#[derive(Debug, Deserialize)]
struct FixtureInput {
    lookup_generation: u32,
    tenant: String,
    project: String,
    owner_kind: u8,
    owner_id: String,
    connector: String,
    issuer: String,
    app_scope: u8,
    app_project: Option<String>,
    app_id: String,
    resource: Option<String>,
    subject_kind: i32,
    account_id: String,
    subject_id: Option<String>,
    organization_id: Option<String>,
    workspace_id: Option<String>,
    installation_id: Option<String>,
}

fn decode_hex(value: &str) -> Vec<u8> {
    assert_eq!(value.len() % 2, 0);
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).expect("hex"))
        .collect()
}

#[test]
fn framing_and_hmac_match_every_public_fixture_vector() {
    let fixture: Fixture = serde_json::from_str(include_str!(
        "../../../../../../docs/public/connector-fixtures/connector-account-identity-v1.json"
    ))
    .expect("fixture");
    let key = AccountIdentityKey::from_bytes(decode_hex(&fixture.public_test_key_hex).try_into().unwrap());
    let control = aws_lc_rs::hmac::Key::new(
        aws_lc_rs::hmac::HMAC_SHA256,
        &decode_hex(&fixture.hmac_library_control.public_test_key_hex),
    );
    let control = aws_lc_rs::hmac::sign(&control, fixture.hmac_library_control.data_utf8.as_bytes());
    assert_eq!(
        control.as_ref(),
        decode_hex(&fixture.hmac_library_control.hmac_sha256_hex)
    );

    for vector in fixture.vectors {
        let input = &vector.input;
        let owner = match input.owner_kind {
            1 => IdentityOwner::Project(input.owner_id.clone()),
            2 => IdentityOwner::Workspace(input.owner_id.clone()),
            3 => IdentityOwner::Person(input.owner_id.clone()),
            other => panic!("unknown owner kind {other}"),
        };
        let app = match input.app_scope {
            1 => IdentityAppBoundary::Platform {
                provider_app_id: input.app_id.clone(),
            },
            2 => IdentityAppBoundary::Project {
                project_id: input.app_project.clone().expect("app project"),
                provider_app_id: input.app_id.clone(),
            },
            other => panic!("unknown app scope {other}"),
        };
        let identity = ProviderIdentityTuple::new(
            input.account_id.clone(),
            input.subject_id.clone(),
            input.organization_id.clone(),
            input.workspace_id.clone(),
            input.installation_id.clone(),
        )
        .expect("identity");
        let subject_kind = ProviderSubjectKind::from_i32(input.subject_kind).expect("subject kind");
        let frame = frame_with_tenant_key(
            input.lookup_generation,
            &input.tenant,
            &input.project,
            &owner,
            &input.connector,
            &input.issuer,
            &app,
            input.resource.as_deref(),
            subject_kind,
            &identity,
        )
        .expect("frame");
        assert_eq!(frame, decode_hex(&vector.frame_hex), "frame for {}", vector.name);
        let hmac = key.hmac(&frame);
        assert_eq!(
            hmac.as_slice(),
            decode_hex(&vector.hmac_sha256_hex),
            "hmac for {}",
            vector.name
        );
        assert_eq!(
            claim_id(input.lookup_generation, &hmac).expect("claim id"),
            vector.claim_id,
            "claim id for {}",
            vector.name
        );
    }
}

#[test]
fn user_provider_accounts_do_not_expose_provider_ids() {
    let identity = ProviderIdentityTuple::new(
        "account-A",
        Some("subject-A".to_owned()),
        Some("organization-A".to_owned()),
        None,
        None,
    )
    .expect("identity");
    let fingerprint = ProviderAccountFingerprint {
        value: vec![1; 32],
        generation: 7,
    };
    let account = provider_account(ProviderSubjectKind::User, fingerprint.clone(), &identity).expect("account");
    assert_eq!(account.fingerprint.as_option(), Some(&fingerprint));
    assert_eq!(account.account_id, None);
    assert_eq!(account.organization_id, None);
    assert!(account.subject_kind.as_known() == Some(ProviderSubjectKind::User));
}

#[test]
fn authorized_boundary_comes_from_live_owner_release_and_app_state() {
    let tenant = tenant();
    let owner = ConnectionOwner {
        owner: Some(connection_owner::Owner::Project(Box::new(ProjectOwner {
            project_id: MessageField::some(ProjectId {
                value: PROJECT.to_owned(),
            }),
        }))),
    };
    let release = ConnectorReleaseRef {
        release_id: MessageField::some(ConnectorReleaseId {
            value: "release-1".to_owned(),
        }),
        definition_digest: MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: vec![9; 32],
        }),
        resource_parent: MessageField::some(ConnectorReleaseParent {
            connector_id: MessageField::some(ConnectorId {
                value: "provider-test".to_owned(),
            }),
        }),
    };
    let app = ProviderAppRef {
        provider_app_id: MessageField::some(ProviderAppId {
            value: "app-test".to_owned(),
        }),
        resource_parent: MessageField::some(ProviderAppParent {
            scope: Some(provider_app_parent::Scope::Project(Box::new(ProjectResourceParent {
                project_id: MessageField::some(ProjectId {
                    value: PROJECT.to_owned(),
                }),
            }))),
        }),
    };
    let boundary = FingerprintBoundary::from_authorized_state(AuthorizedBoundary {
        tenant: tenant.clone(),
        custody_project_id: PROJECT.to_owned(),
        owner,
        connector_release: release,
        provider_app: app,
        exact_issuer: "https://issuer.example.invalid".to_owned(),
        canonical_resource: Some("https://api.example.invalid".to_owned()),
        subject_kind: ProviderSubjectKind::User,
    })
    .expect("boundary");
    assert_eq!(boundary.tenant, tenant);
    assert_eq!(boundary.owner, IdentityOwner::Project(PROJECT.to_owned()));
    assert_eq!(boundary.connector_id, "provider-test");
    assert_eq!(
        boundary.app,
        IdentityAppBoundary::Project {
            project_id: PROJECT.to_owned(),
            provider_app_id: "app-test".to_owned(),
        }
    );
}

#[tokio::test]
async fn allocation_replays_one_canonical_claim_and_receipt_for_the_attempt() {
    let tenant = tenant();
    let scope = scope(&tenant);
    let admitted = keyring();
    let store = MemoryStore::default();
    let registry = AccountIdentityRegistry::new(store.clone());
    registry.initialize(&scope, &admitted).await.expect("initialize");
    let attempt = authorized_attempt(&tenant, "attempt-1", &correlation("correlation-1"));
    let aliases = BTreeMap::from([(7, [1u8; 32])]);
    let provider = provider_account(
        ProviderSubjectKind::User,
        ProviderAccountFingerprint {
            value: vec![1; 32],
            generation: 7,
        },
        &ProviderIdentityTuple::new("account-A", Some("subject-A".to_owned()), None, None, None).expect("identity"),
    )
    .expect("provider account");
    let request = RegistryAllocation {
        scope: scope.clone(),
        attempt_ref: attempt.attempt_ref.clone(),
        staged_bundle_ref: attempt.staged_bundle_ref.clone(),
        correlation_id: attempt.correlation_id.clone(),
        provider_account: provider.clone(),
        aliases: aliases.clone(),
        admitted: admitted.clone(),
        valid_until: attempt.attempt_expires_at,
        attempt_expires_at: attempt.attempt_expires_at,
        now: SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS),
    };
    let first = registry.allocate(request.clone()).await.expect("first");
    let replay = registry.allocate(request.clone()).await.expect("replay");
    assert_eq!(first, replay);
    assert_eq!(
        first.claim_id.as_option().unwrap().value,
        replay.claim_id.as_option().unwrap().value
    );
    assert!(first.claim_id.as_option().unwrap().value.starts_with("g7_"));
    assert_eq!(first.registry_revision, 2);
    let image = store.image().expect("image");
    assert_eq!(image.claims.len(), 1);
    assert_eq!(image.aliases.len(), 1);
    assert_eq!(image.receipts.len(), 1);

    let other = RegistryAllocation {
        attempt_ref: attempt_ref("attempt-2"),
        correlation_id: correlation("correlation-2"),
        ..request.clone()
    };
    let second = registry.allocate(other).await.expect("second");
    assert_eq!(first.claim_id, second.claim_id);
    assert_ne!(first.registry_revision, second.registry_revision);
}

#[tokio::test]
async fn two_generation_lookup_keeps_the_canonical_claim_after_cutover() {
    let tenant = tenant();
    let scope = scope(&tenant);
    let admitted = AdmittedKeyRing::new(1, 7, BTreeSet::from([7, 8]), 1).expect("keyring");
    let keys = StaticAccountIdentityKeys::new([(
        scope.clone(),
        StaticKeyRing::new(
            admitted.clone(),
            [
                (7, AccountIdentityKey::from_bytes([7; 32])),
                (8, AccountIdentityKey::from_bytes([8; 32])),
            ],
        )
        .expect("key ring"),
    )])
    .expect("keys");
    let store = MemoryStore::default();
    let registry = AccountIdentityRegistry::new(store.clone());
    registry.initialize(&scope, &admitted).await.expect("initialize");
    let attempt = authorized_attempt(&tenant, "attempt-1", &correlation("correlation-1"));
    let identity =
        ProviderIdentityTuple::new("account-A", Some("subject-A".to_owned()), None, None, None).expect("identity");
    let input7 = FingerprintInput::new(7, attempt.boundary.clone(), identity.clone()).expect("input");
    let input8 = FingerprintInput::new(8, attempt.boundary.clone(), identity.clone()).expect("input");
    let alias7 = keys.alias(&scope, 7, &input7).await.expect("alias 7");
    let alias8 = keys.alias(&scope, 8, &input8).await.expect("alias 8");
    assert_ne!(alias7, alias8);
    let provider7 = provider_account(
        ProviderSubjectKind::User,
        ProviderAccountFingerprint {
            value: alias7.to_vec(),
            generation: 7,
        },
        &identity,
    )
    .expect("provider");
    let first = registry
        .allocate(RegistryAllocation {
            scope: scope.clone(),
            attempt_ref: attempt.attempt_ref.clone(),
            staged_bundle_ref: attempt.staged_bundle_ref.clone(),
            correlation_id: attempt.correlation_id.clone(),
            provider_account: provider7,
            aliases: BTreeMap::from([(7, alias7), (8, alias8)]),
            admitted: admitted.clone(),
            valid_until: attempt.attempt_expires_at,
            attempt_expires_at: attempt.attempt_expires_at,
            now: SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS),
        })
        .await
        .expect("first");
    assert_eq!(store.image().expect("image").aliases.len(), 2);

    let stored = registry.load(&scope).await.expect("load");
    let mut image = stored.image().clone();
    image.epoch = 2;
    image.write_generation = 8;
    image.accepted_generations = BTreeSet::from([8]);
    image.recovery_fence = 2;
    store
        .compare_and_swap(&scope, stored.store_revision(), image)
        .await
        .expect("cutover");

    let admitted = AdmittedKeyRing::new(2, 8, BTreeSet::from([8]), 2).expect("keyring");
    let provider8 = provider_account(
        ProviderSubjectKind::User,
        ProviderAccountFingerprint {
            value: alias8.to_vec(),
            generation: 8,
        },
        &identity,
    )
    .expect("provider");
    let retry = RegistryAllocation {
        scope,
        attempt_ref: attempt.attempt_ref,
        staged_bundle_ref: attempt.staged_bundle_ref,
        correlation_id: attempt.correlation_id,
        provider_account: provider8,
        aliases: BTreeMap::from([(8, alias8)]),
        admitted,
        valid_until: attempt.attempt_expires_at,
        attempt_expires_at: attempt.attempt_expires_at,
        now: SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS),
    };
    assert_eq!(registry.allocate(retry.clone()).await, Err(RegistryError::Fenced));

    let second = registry
        .allocate(RegistryAllocation {
            attempt_ref: attempt_ref("attempt-2"),
            staged_bundle_ref: SecretVersionRef {
                secret: MessageField::some(SecretRef {
                    id: "staged-secret-2".to_owned(),
                }),
                version: 1,
            },
            correlation_id: correlation("correlation-2"),
            ..retry
        })
        .await
        .expect("after cutover");
    assert_eq!(first.claim_id, second.claim_id);
    assert_eq!(
        second
            .provider_account
            .as_option()
            .unwrap()
            .fingerprint
            .as_option()
            .unwrap()
            .generation,
        7
    );
}

#[tokio::test]
async fn cutover_without_alias_coverage_fails_closed() {
    let tenant = tenant();
    let scope = scope(&tenant);
    let admitted = AdmittedKeyRing::new(1, 7, BTreeSet::from([7]), 1).expect("keyring");
    let store = MemoryStore::default();
    let registry = AccountIdentityRegistry::new(store.clone());
    registry.initialize(&scope, &admitted).await.expect("initialize");
    let attempt = authorized_attempt(&tenant, "attempt-1", &correlation("correlation-1"));
    let identity =
        ProviderIdentityTuple::new("account-A", Some("subject-A".to_owned()), None, None, None).expect("identity");
    let provider = |generation: u32, value: [u8; 32]| {
        provider_account(
            ProviderSubjectKind::User,
            ProviderAccountFingerprint {
                value: value.to_vec(),
                generation,
            },
            &identity,
        )
        .expect("provider")
    };
    registry
        .allocate(RegistryAllocation {
            scope: scope.clone(),
            attempt_ref: attempt.attempt_ref.clone(),
            staged_bundle_ref: attempt.staged_bundle_ref.clone(),
            correlation_id: attempt.correlation_id.clone(),
            provider_account: provider(7, [1; 32]),
            aliases: BTreeMap::from([(7, [1; 32])]),
            admitted: admitted.clone(),
            valid_until: attempt.attempt_expires_at,
            attempt_expires_at: attempt.attempt_expires_at,
            now: SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS),
        })
        .await
        .expect("first");
    let stored = registry.load(&scope).await.expect("load");
    let mut image = stored.image().clone();
    image.epoch = 2;
    image.write_generation = 8;
    image.accepted_generations = BTreeSet::from([8]);
    image.recovery_fence = 2;
    store
        .compare_and_swap(&scope, stored.store_revision(), image)
        .await
        .expect("cutover without backfill");
    assert_eq!(
        registry
            .allocate(RegistryAllocation {
                scope: scope.clone(),
                attempt_ref: attempt_ref("attempt-2"),
                staged_bundle_ref: staged_ref(1),
                correlation_id: correlation("correlation-2"),
                provider_account: provider(8, [2; 32]),
                aliases: BTreeMap::from([(8, [2; 32])]),
                admitted: AdmittedKeyRing::new(2, 8, BTreeSet::from([8]), 2).expect("keyring"),
                valid_until: attempt.attempt_expires_at,
                attempt_expires_at: attempt.attempt_expires_at,
                now: SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS),
            })
            .await,
        Err(RegistryError::Fenced)
    );
}

#[tokio::test]
async fn a_different_identity_for_one_attempt_quarantines_the_registry() {
    let tenant = tenant();
    let scope = scope(&tenant);
    let admitted = keyring();
    let store = MemoryStore::default();
    let registry = AccountIdentityRegistry::new(store.clone());
    registry.initialize(&scope, &admitted).await.expect("initialize");
    let attempt = authorized_attempt(&tenant, "attempt-1", &correlation("correlation-1"));
    let identity =
        ProviderIdentityTuple::new("account-A", Some("subject-A".to_owned()), None, None, None).expect("identity");
    let provider = |value: u8| {
        provider_account(
            ProviderSubjectKind::User,
            ProviderAccountFingerprint {
                value: vec![value; 32],
                generation: 7,
            },
            &identity,
        )
        .expect("provider")
    };
    let base = RegistryAllocation {
        scope: scope.clone(),
        attempt_ref: attempt.attempt_ref.clone(),
        staged_bundle_ref: attempt.staged_bundle_ref.clone(),
        correlation_id: attempt.correlation_id.clone(),
        provider_account: provider(1),
        aliases: BTreeMap::from([(7, [1u8; 32])]),
        admitted: admitted.clone(),
        valid_until: attempt.attempt_expires_at,
        attempt_expires_at: attempt.attempt_expires_at,
        now: SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS),
    };
    registry.allocate(base.clone()).await.expect("first");
    let conflict = RegistryAllocation {
        provider_account: provider(2),
        aliases: BTreeMap::from([(7, [2u8; 32])]),
        ..base.clone()
    };
    assert_eq!(registry.allocate(conflict).await, Err(RegistryError::Integrity));
    assert_eq!(store.image().expect("image").status, RegistryStatus::Quarantined);
    let next = RegistryAllocation {
        attempt_ref: attempt_ref("attempt-2"),
        correlation_id: correlation("correlation-2"),
        provider_account: provider(3),
        aliases: BTreeMap::from([(7, [3u8; 32])]),
        ..base
    };
    assert_eq!(registry.allocate(next).await, Err(RegistryError::Fenced));
}

#[tokio::test]
async fn receipt_lookup_requires_exact_attempt_stage_and_correlation() {
    let tenant = tenant();
    let scope = scope(&tenant);
    let store = MemoryStore::default();
    let registry = AccountIdentityRegistry::new(store);
    registry.initialize(&scope, &keyring()).await.expect("initialize");
    let attempt = authorized_attempt(&tenant, "attempt-1", &correlation("correlation-1"));
    let identity =
        ProviderIdentityTuple::new("account-A", Some("subject-A".to_owned()), None, None, None).expect("identity");
    let provider = provider_account(
        ProviderSubjectKind::User,
        ProviderAccountFingerprint {
            value: vec![1; 32],
            generation: 7,
        },
        &identity,
    )
    .expect("provider");
    registry
        .allocate(RegistryAllocation {
            scope: scope.clone(),
            attempt_ref: attempt.attempt_ref.clone(),
            staged_bundle_ref: attempt.staged_bundle_ref.clone(),
            correlation_id: attempt.correlation_id.clone(),
            provider_account: provider,
            aliases: BTreeMap::from([(7, [1u8; 32])]),
            admitted: keyring(),
            valid_until: attempt.attempt_expires_at,
            attempt_expires_at: attempt.attempt_expires_at,
            now: SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS),
        })
        .await
        .expect("allocate");
    let lookup = ReceiptLookup {
        scope: scope.clone(),
        attempt_ref: attempt.attempt_ref.clone(),
        staged_bundle_ref: attempt.staged_bundle_ref.clone(),
        correlation_id: attempt.correlation_id.clone(),
        admitted: keyring(),
        attempt_expires_at: attempt.attempt_expires_at,
        now: SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS),
    };
    assert!(registry.receipt(lookup.clone()).await.expect("receipt").is_some());
    assert_eq!(
        registry
            .receipt(ReceiptLookup {
                staged_bundle_ref: staged_ref(2),
                ..lookup.clone()
            })
            .await
            .expect("wrong stage"),
        None
    );
    assert_eq!(
        registry
            .receipt(ReceiptLookup {
                correlation_id: correlation("other"),
                ..lookup
            })
            .await
            .expect("wrong correlation"),
        None
    );
}

#[tokio::test]
async fn missing_registry_is_not_admitted_absence_and_unknown_scope_is_denied() {
    let tenant = tenant();
    let scope = scope(&tenant);
    let attempt = authorized_attempt(&tenant, "attempt-1", &correlation("correlation-1"));
    let worker_key = XKey::new();
    let worker_xkey = RequesterXkey::parse(&worker_key.public_key()).expect("worker xkey");
    let service_seed = seed();
    let custody_key = XKey::from_seed(service_seed.as_str()).expect("custody key");
    let custody_public = XKey::from_public_key(&custody_key.public_key()).expect("public");
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let service = service_for(
        MemoryStore::default(),
        TestAuthority::new("connections", "probe-worker", worker_xkey, [attempt.clone()]),
        &scope,
        &service_seed,
        clock.clone(),
    );
    let sealed = probe(
        &worker_key,
        &custody_public,
        &attempt,
        clock.system_time() - Duration::from_secs(1),
        identity_input("account-A", Some("subject-A")),
    );
    let fingerprint_caller = caller(
        &tenant,
        "probe-worker",
        AccountIdentityMethod::FingerprintAccountIdentity,
    );
    assert_eq!(
        service
            .fingerprint(&fingerprint_caller, fingerprint_request(&attempt, sealed))
            .await,
        Err(AccountIdentityError::Unavailable(
            AccountIdentityAuthorityOwner::AccountIdentityRegistry
        ))
    );
    let get_caller = caller(&tenant, "connections", AccountIdentityMethod::GetAccountIdentityReceipt);
    assert_eq!(
        service
            .account_identity_receipt(&get_caller, get_request(&attempt, 1, attempt.correlation_id.clone()),)
            .await,
        Err(AccountIdentityError::Unavailable(
            AccountIdentityAuthorityOwner::AccountIdentityRegistry
        ))
    );
    let unknown = authorized_attempt(&tenant, "unknown", &correlation("correlation-x"));
    assert_eq!(
        service
            .account_identity_receipt(&get_caller, get_request(&unknown, 1, unknown.correlation_id.clone()),)
            .await,
        Err(AccountIdentityError::Denied)
    );
}

#[test]
fn strict_probe_decoding_rejects_unknown_fields() {
    let tenant = tenant();
    let attempt = authorized_attempt(&tenant, "attempt-1", &correlation("correlation-1"));
    let probe = AccountIdentityProbe {
        attempt_ref: MessageField::some(wire_attempt(&attempt.attempt_ref, &attempt.staged_bundle_ref)),
        connector_definition_digest: MessageField::some(attempt.connector_definition_digest.clone()),
        subject_kind: attempt.subject_kind.into(),
        identity: MessageField::some(identity_input("account-A", Some("subject-A"))),
        observed_at: MessageField::some((SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS - 1)).into()),
        correlation_id: MessageField::some(attempt.correlation_id.clone()),
    };
    let wire = AccountIdentityWire::new().expect("wire");
    let encoded = probe.encode_to_vec();
    assert!(wire.decode_probe(&encoded).is_ok());
    let mut unknown = encoded;
    unknown.extend_from_slice(&[0x38, 0x01]);
    assert!(wire.decode_probe(&unknown).is_err());
}

#[tokio::test]
async fn concurrent_jetstream_allocations_commit_one_canonical_claim() {
    let nats = JetStreamTestServer::start().await;
    let context = nats.jetstream().await;
    context
        .create_key_value(kv::Config {
            bucket: ACCOUNT_IDENTITY_REGISTRY_BUCKET.to_owned(),
            history: 1,
            storage: jetstream::stream::StorageType::File,
            num_replicas: 1,
            ..Default::default()
        })
        .await
        .expect("create registry bucket");
    let store = JetStreamAccountIdentityStore::open(&context)
        .await
        .expect("open registry store");
    let tenant = tenant();
    let scope = scope(&tenant);
    let worker_key = XKey::new();
    let worker_xkey = RequesterXkey::parse(&worker_key.public_key()).expect("worker xkey");
    let service_seed = seed();
    let custody_key = XKey::from_seed(service_seed.as_str()).expect("custody key");
    let custody_public = XKey::from_public_key(&custody_key.public_key()).expect("public");
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let first = authorized_attempt(&tenant, "attempt-1", &correlation("correlation-1"));
    let second = authorized_attempt(&tenant, "attempt-2", &correlation("correlation-2"));
    let authority = TestAuthority::new(
        "connections",
        "probe-worker",
        worker_xkey,
        [first.clone(), second.clone()],
    );
    let service = |store: JetStreamAccountIdentityStore| {
        AccountIdentityService::new(
            store,
            authority.clone(),
            key_authority(&scope),
            XkeyAccountIdentityProbeSealer::from_seed(&service_seed).expect("sealer"),
            clock.clone(),
        )
        .expect("service")
    };
    let first_service = Arc::new(service(store.clone()));
    first_service
        .registry()
        .initialize(&scope, &keyring())
        .await
        .expect("initialize");
    let second_service = Arc::new(service(store.clone()));
    let first_request = fingerprint_request(
        &first,
        probe(
            &worker_key,
            &custody_public,
            &first,
            clock.system_time() - Duration::from_secs(1),
            identity_input("account-A", Some("subject-A")),
        ),
    );
    let second_request = fingerprint_request(
        &second,
        probe(
            &worker_key,
            &custody_public,
            &second,
            clock.system_time() - Duration::from_secs(1),
            identity_input("account-A", Some("subject-A")),
        ),
    );
    let first_caller = caller(
        &tenant,
        "probe-worker",
        AccountIdentityMethod::FingerprintAccountIdentity,
    );
    let second_caller = first_caller.clone();
    let first_task = tokio::spawn(async move { first_service.fingerprint(&first_caller, first_request).await });
    let second_task = tokio::spawn(async move { second_service.fingerprint(&second_caller, second_request).await });
    let first = first_task.await.expect("first task").expect("first receipt");
    let second = second_task.await.expect("second task").expect("second receipt");
    assert_eq!(first.claim_id, second.claim_id);
    let image = store.read(&scope).await.expect("read").expect("image");
    assert_eq!(image.image().claims.len(), 1);
    assert_eq!(image.image().aliases.len(), 1);
    assert_eq!(image.image().receipts.len(), 2);
}

#[tokio::test]
async fn protected_nats_routes_issue_and_read_the_authoritative_receipt() {
    let nats = JetStreamTestServer::start().await;
    let context = nats.jetstream().await;
    context
        .create_key_value(kv::Config {
            bucket: ACCOUNT_IDENTITY_REGISTRY_BUCKET.to_owned(),
            history: 1,
            storage: jetstream::stream::StorageType::File,
            num_replicas: 1,
            ..Default::default()
        })
        .await
        .expect("create registry bucket");
    let store = JetStreamAccountIdentityStore::open(&context)
        .await
        .expect("open registry store");
    let tenant = tenant();
    let scope = scope(&tenant);
    let worker_key = XKey::new();
    let worker_xkey = RequesterXkey::parse(&worker_key.public_key()).expect("worker xkey");
    let custody_key = XKey::new();
    let custody_public = XKey::from_public_key(&custody_key.public_key()).expect("custody public");
    let sealer = XkeyAccountIdentityProbeSealer::from_xkey(custody_key);
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let attempt = authorized_attempt(&tenant, "attempt-1", &correlation("correlation-1"));
    let absent_attempt = authorized_attempt(&tenant, "attempt-2", &correlation("correlation-2"));
    let authority = TestAuthority::new(
        "connections",
        "probe-worker",
        worker_xkey,
        [attempt.clone(), absent_attempt.clone()],
    );
    let service = AccountIdentityService::new(store, authority.clone(), key_authority(&scope), sealer, clock.clone())
        .expect("service");
    service
        .registry()
        .initialize(&scope, &keyring())
        .await
        .expect("initialize");
    let server = AccountIdentityServer::bind(nats.client().await, service, crate::AdmissionLimit::default())
        .await
        .expect("bind");
    let shutdown = CancellationToken::new();
    let running = tokio::spawn(server.run(shutdown.clone()));
    let worker = async_nats::ConnectOptions::new()
        .custom_inbox_prefix(format!("_INBOX.{tenant}.service.probe-worker"))
        .connect(nats.address())
        .await
        .expect("worker client");
    let connections = async_nats::ConnectOptions::new()
        .custom_inbox_prefix(format!("_INBOX.{tenant}.service.connections"))
        .connect(nats.address())
        .await
        .expect("connections client");
    let identity = identity_input("account-A", Some("subject-A"));
    let sealed = probe(
        &worker_key,
        &custody_public,
        &attempt,
        clock.system_time() - Duration::from_secs(1),
        identity,
    );
    let request = fingerprint_request(&attempt, sealed);
    let reply = worker
        .request(
            format!("{tenant}.secrets.v1.service.probe-worker.SecretExchangeService.FingerprintAccountIdentity"),
            request.encode_to_vec().into(),
        )
        .await
        .expect("fingerprint reply");
    let response: FingerprintAccountIdentityResponse =
        decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).expect("decode");
    let Some(fingerprint_account_identity_response::Result::Identified(receipt)) = response.result else {
        panic!("fingerprint did not issue a receipt");
    };
    assert_eq!(
        receipt.claim_id.as_option().unwrap().value,
        receipt
            .provider_account
            .as_option()
            .unwrap()
            .fingerprint
            .as_option()
            .map(
                |fingerprint| claim_id(fingerprint.generation, fingerprint.value.as_slice().try_into().unwrap())
                    .unwrap()
            )
            .unwrap()
    );

    let reply = connections
        .request(
            format!("{tenant}.secrets.v1.service.connections.SecretExchangeService.GetAccountIdentityReceipt"),
            get_request(&attempt, 1, attempt.correlation_id.clone())
                .encode_to_vec()
                .into(),
        )
        .await
        .expect("get reply");
    let response: GetAccountIdentityReceiptResponse =
        decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).expect("decode get");
    let Some(get_account_identity_receipt_response::Result::Receipt(stored)) = response.result else {
        panic!("authoritative receipt was not returned");
    };
    assert_eq!(&*receipt, &*stored);

    let reply = connections
        .request(
            format!("{tenant}.secrets.v1.service.connections.SecretExchangeService.GetAccountIdentityReceipt"),
            get_request(&attempt, 2, attempt.correlation_id.clone())
                .encode_to_vec()
                .into(),
        )
        .await
        .expect("wrong-stage reply");
    let response: GetAccountIdentityReceiptResponse =
        decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).expect("decode");
    assert!(matches!(
        response.result,
        Some(get_account_identity_receipt_response::Result::Failure(_))
    ));

    let reply = connections
        .request(
            format!("{tenant}.secrets.v1.service.connections.SecretExchangeService.GetAccountIdentityReceipt"),
            get_request(&absent_attempt, 1, absent_attempt.correlation_id.clone())
                .encode_to_vec()
                .into(),
        )
        .await
        .expect("absent reply");
    let response: GetAccountIdentityReceiptResponse =
        decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).expect("decode");
    assert!(matches!(
        response.result,
        Some(get_account_identity_receipt_response::Result::Absent(_))
    ));

    let other_worker = async_nats::ConnectOptions::new()
        .custom_inbox_prefix(format!("_INBOX.{tenant}.service.other"))
        .connect(nats.address())
        .await
        .expect("other client");
    let wrong_inbox = other_worker
        .request(
            format!("{tenant}.secrets.v1.service.probe-worker.SecretExchangeService.FingerprintAccountIdentity"),
            request.encode_to_vec().into(),
        )
        .await;
    assert!(wrong_inbox.is_err(), "reply escaped the caller's scoped inbox");

    shutdown.cancel();
    running.await.expect("server task").expect("clean shutdown");

    let reopened = JetStreamAccountIdentityStore::open(&nats.jetstream().await)
        .await
        .expect("reopen store");
    let reopened = service_for(reopened, authority, &scope, &seed(), clock);
    let caller = caller(&tenant, "connections", AccountIdentityMethod::GetAccountIdentityReceipt);
    let durable = reopened
        .account_identity_receipt(&caller, get_request(&attempt, 1, attempt.correlation_id.clone()))
        .await
        .expect("durable read")
        .expect("durable receipt");
    assert_eq!(&*receipt, &durable);
}

#[test]
fn unavailable_authorities_name_the_missing_owner() {
    let error = AccountIdentityError::Unavailable(AccountIdentityAuthorityOwner::AccountIdentityKeyring);
    assert_eq!(error.reason(), AccountIdentityFailureReason::Unavailable);
    assert_eq!(
        AccountIdentityAuthorityOwner::AccountIdentityKeyring.description(),
        "secrets-service custody account-identity key authority"
    );
}
