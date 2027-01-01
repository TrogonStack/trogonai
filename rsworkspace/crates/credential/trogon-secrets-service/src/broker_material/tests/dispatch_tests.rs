use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, UNIX_EPOCH};
use tokio::sync::Notify;

use buffa::{Message, MessageField};
use sha2::{Digest as _, Sha256};
use trogon_std::time::FixedEpochClock;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuditCorrelationId, ConnectionId, ConnectionRef, CredentialOperationId, CredentialRoleName, Digest,
    GrantedAuthority, PrincipalId, ProviderAppId, ProviderAppParent, ProviderAppRef, ProviderScope, ScopeEvidence,
    provider_app_parent,
};
use trogonai_credential_broker_proto::custody::v1alpha1::{CredentialRefreshRef, CustodyOperationRef};
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionEvidence, AcquisitionFailureReason, AcquisitionMethod, AcquisitionPurpose, AcquisitionRecipient,
    AcquisitionRef, CredentialReply, SealedCredentialReply, StoredOAuthGrant, acquisition_method, acquisition_purpose,
    credential_reply,
};
use trogonai_secrets_credentials_proto::v1alpha1::{RefreshRejectionReason, RefreshTrigger};

use crate::broker::ports::{
    CustodyMaterial, CustodyMaterialOutcome, CustodyMaterialRequest, CustodyOperationWriter, KeyPolicy,
    KeyPolicyDecision, KeyPolicyRequest,
};
use crate::broker_material::refresh_profile::{ClientCredentialsProfile, ClientCredentialsProfileSource};
use crate::broker_material::{RecipientError, RecipientKeySource, RegisteredRecipient, ReplySealer};
use crate::provider_grants::{
    ClientAuthentication, OAuthResponseSpec, ProviderGrantEffects, ProviderHttp, ProviderHttpError,
    ProviderHttpRequest, ProviderHttpResponse, ProviderRequestBody, ScopeNormalization, ScopeSeparator, TokenEndpoint,
};
use crate::{RequesterXkey, SealError};

use super::*;

const NOW: u64 = 1_000;

fn tenant() -> NodeId {
    NodeId {
        value: "tenant-node".to_owned(),
    }
}

fn audit_correlation() -> AuditCorrelationId {
    AuditCorrelationId {
        value: "audit-1".to_owned(),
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
        acceptance: AcquisitionEvidence {
            connection_ref: MessageField::some(ConnectionRef {
                connection_id: MessageField::some(ConnectionId {
                    value: "connection-1".to_owned(),
                }),
                ..Default::default()
            }),
            authorization_generation: 1,
            credential_role: MessageField::some(CredentialRoleName {
                value: "oauth".to_owned(),
            }),
            method: MessageField::some(AcquisitionMethod {
                method: Some(acquisition_method::Method::StoredOauth(Box::new(StoredOAuthGrant {
                    provider_app_ref: MessageField::some(ProviderAppRef {
                        provider_app_id: MessageField::some(ProviderAppId {
                            value: "app-1".to_owned(),
                        }),
                        resource_parent: MessageField::some(ProviderAppParent {
                            scope: Some(provider_app_parent::Scope::Platform(Box::default())),
                        }),
                    }),
                }))),
            }),
            ..Default::default()
        },
        credential_generation: 1,
        correlation_id: audit_correlation(),
    }
}

fn outcome(generation: u64) -> CustodyMaterialOutcome {
    CustodyMaterialOutcome {
        access_metadata: trogonai_credential_broker_proto::v1alpha1::AcquiredAccessMetadata {
            credential_generation: generation,
            provider_expiry: MessageField::some(AccessExpiry::default()),
            valid_until: MessageField::default(),
        },
        sealed_reply: SealedCredentialReply {
            xkey_sealed_reply: vec![1, 2, 3],
        },
    }
}

#[derive(Clone, Default)]
struct FakeRead {
    generations: Arc<Mutex<Vec<u64>>>,
    results: Arc<Mutex<Vec<Result<CustodyMaterialOutcome, BrokerMaterialError>>>>,
}

impl FakeRead {
    fn returning(results: Vec<Result<CustodyMaterialOutcome, BrokerMaterialError>>) -> Self {
        Self {
            generations: Arc::new(Mutex::new(Vec::new())),
            results: Arc::new(Mutex::new(results)),
        }
    }

    fn generations(&self) -> Vec<u64> {
        self.generations.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl CustodyMaterial for FakeRead {
    type Error = BrokerMaterialError;

    fn refusal(&self, error: &Self::Error) -> Option<AcquisitionFailureReason> {
        broker_refusal(error)
    }

    async fn acquire(&self, request: CustodyMaterialRequest) -> Result<CustodyMaterialOutcome, Self::Error> {
        self.generations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.credential_generation);
        self.results.lock().unwrap_or_else(PoisonError::into_inner).remove(0)
    }
}

#[derive(Clone)]
struct FakeRefresh {
    requests: Arc<Mutex<Vec<RefreshRequest>>>,
    result: Arc<Mutex<Option<Result<RefreshSettlement, BrokerMaterialError>>>>,
}

impl FakeRefresh {
    fn returning(result: Result<RefreshSettlement, BrokerMaterialError>) -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            result: Arc::new(Mutex::new(Some(result))),
        }
    }

    fn requests(&self) -> Vec<RefreshRequest> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl RefreshRunner for FakeRefresh {
    async fn refresh(&self, request: RefreshRequest) -> Result<RefreshSettlement, BrokerMaterialError> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request);
        self.result
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .expect("refresh result")
    }
}

fn committed(generation: u64) -> Result<RefreshSettlement, BrokerMaterialError> {
    Ok(RefreshSettlement::Committed {
        bundle_generation: generation,
        secret_version_ref: Default::default(),
    })
}

#[tokio::test]
async fn a_usable_read_never_dispatches_refresh() {
    let read = FakeRead::returning(vec![Ok(outcome(1))]);
    let refresh = FakeRefresh::returning(committed(2));
    let material = AdmittedOAuthMaterial::new(read.clone(), refresh.clone());

    let result = material.acquire(request()).await.expect("material");

    assert_eq!(result.access_metadata.credential_generation, 1);
    assert_eq!(read.generations(), vec![1]);
    assert!(refresh.requests().is_empty());
}

#[tokio::test]
async fn refresh_required_runs_write_ahead_refresh_then_reads_the_committed_generation() {
    let read = FakeRead::returning(vec![Err(BrokerMaterialError::RefreshRequired), Ok(outcome(2))]);
    let refresh = FakeRefresh::returning(committed(2));
    let material = AdmittedOAuthMaterial::new(read.clone(), refresh.clone());

    let result = material.acquire(request()).await.expect("material");

    assert_eq!(result.access_metadata.credential_generation, 2);
    assert_eq!(read.generations(), vec![1, 2]);
    let requests = refresh.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].material.credential_generation, 1);
    assert_eq!(requests[0].trigger, RefreshTrigger::OnDemand);
}

#[tokio::test]
async fn a_pre_dispatch_refusal_does_not_reread() {
    let read = FakeRead::returning(vec![Err(BrokerMaterialError::RefreshRequired)]);
    let refresh = FakeRefresh::returning(Ok(RefreshSettlement::NotDispatched {
        reason: PreDispatchRefusal::KeyDenied,
    }));
    let material = AdmittedOAuthMaterial::new(read.clone(), refresh.clone());

    assert_eq!(
        material.acquire(request()).await.expect_err("refusal"),
        AdmittedOAuthMaterialError::Material(BrokerMaterialError::KeyDenied)
    );
    assert_eq!(read.generations(), vec![1]);
    assert_eq!(refresh.requests().len(), 1);
}

#[tokio::test]
async fn an_uncertain_refresh_does_not_read_or_emit_material() {
    let read = FakeRead::returning(vec![Err(BrokerMaterialError::RefreshRequired)]);
    let refresh = FakeRefresh::returning(Ok(RefreshSettlement::OutcomeUnknown {
        operation_id: CredentialOperationId {
            value: "refresh-op".to_owned(),
        },
    }));
    let material = AdmittedOAuthMaterial::new(read.clone(), refresh.clone());

    assert_eq!(
        material.acquire(request()).await.expect_err("unknown"),
        AdmittedOAuthMaterialError::RefreshOutcomeUnknown
    );
    assert_eq!(read.generations(), vec![1]);
    assert_eq!(
        material.refusal(&AdmittedOAuthMaterialError::RefreshOutcomeUnknown),
        None
    );
    assert_eq!(
        material.refusal(&AdmittedOAuthMaterialError::Material(
            BrokerMaterialError::RefreshPending
        )),
        Some(AcquisitionFailureReason::CustodyUnavailable)
    );
}

#[tokio::test]
async fn invalid_grant_and_authority_widening_require_reconnect() {
    for settlement in [
        RefreshSettlement::InvalidGrant {
            operation_id: CredentialOperationId {
                value: "refresh-op".to_owned(),
            },
        },
        RefreshSettlement::AuthorityWidened {
            operation_id: CredentialOperationId {
                value: "refresh-op".to_owned(),
            },
        },
    ] {
        let read = FakeRead::returning(vec![Err(BrokerMaterialError::RefreshRequired)]);
        let refresh = FakeRefresh::returning(Ok(settlement));
        let material = AdmittedOAuthMaterial::new(read.clone(), refresh.clone());

        assert_eq!(
            material.acquire(request()).await.expect_err("reconnect"),
            AdmittedOAuthMaterialError::Material(BrokerMaterialError::ReconnectRequired)
        );
        assert_eq!(read.generations(), vec![1]);
    }
}

#[tokio::test]
async fn a_transient_provider_rejection_is_unavailable() {
    let read = FakeRead::returning(vec![Err(BrokerMaterialError::RefreshRequired)]);
    let refresh = FakeRefresh::returning(Ok(RefreshSettlement::Rejected {
        reason: RefreshRejectionReason::ProviderRateLimited,
        retry_after: Some(Duration::from_secs(1)),
    }));
    let material = AdmittedOAuthMaterial::new(read.clone(), refresh.clone());

    assert_eq!(
        material.acquire(request()).await.expect_err("rejected"),
        AdmittedOAuthMaterialError::Material(BrokerMaterialError::Unavailable)
    );
    assert_eq!(read.generations(), vec![1]);
}

#[tokio::test]
async fn a_still_stale_read_after_commit_is_not_retried() {
    let read = FakeRead::returning(vec![
        Err(BrokerMaterialError::RefreshRequired),
        Err(BrokerMaterialError::RefreshRequired),
    ]);
    let refresh = FakeRefresh::returning(committed(2));
    let material = AdmittedOAuthMaterial::new(read.clone(), refresh.clone());

    assert_eq!(
        material.acquire(request()).await.expect_err("still stale"),
        AdmittedOAuthMaterialError::Material(BrokerMaterialError::RefreshRequired)
    );
    assert_eq!(read.generations(), vec![1, 2]);
}

#[derive(Clone, Default)]
struct FakeOperationWriter {
    links: Arc<Mutex<Vec<(CustodyOperationRef, CredentialRefreshRef)>>>,
}

impl CustodyOperationWriter for FakeOperationWriter {
    type Error = std::io::Error;

    async fn link_refresh(
        &self,
        operation: &CustodyOperationRef,
        refresh: CredentialRefreshRef,
    ) -> Result<(), Self::Error> {
        self.links
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((operation.clone(), refresh));
        Ok(())
    }

    async fn reserve_consumptive_exchange(&self, _operation: &CustodyOperationRef) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[tokio::test]
async fn custody_refresh_link_requires_complete_facts_before_delegating() {
    let writer = FakeOperationWriter::default();
    let link = CustodyRefreshLink::new(writer.clone());
    let operation = CustodyOperationRef {
        acquisition_ref: MessageField::some(AcquisitionRef::default()),
        credential_operation_id: MessageField::some(CredentialOperationId {
            value: "custody-op".to_owned(),
        }),
    };
    let complete = CredentialRefreshRef {
        resource_parent: MessageField::some(Default::default()),
        secret_ref: MessageField::some(trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef {
            id: "a".repeat(43),
        }),
        refresh_operation_id: MessageField::some(CredentialOperationId {
            value: "refresh-op".to_owned(),
        }),
        recovery_inputs: MessageField::default(),
    };

    link.link(&operation, complete.clone()).await.expect("linked");
    assert_eq!(
        writer.links.lock().unwrap_or_else(PoisonError::into_inner).as_slice(),
        &[(operation.clone(), complete.clone())]
    );

    let mut incomplete = complete;
    incomplete.resource_parent = MessageField::default();
    assert!(link.link(&operation, incomplete).await.is_err());
    assert_eq!(writer.links.lock().unwrap_or_else(PoisonError::into_inner).len(), 1);
}

#[derive(Clone)]
struct FakeProfiles {
    profile: ClientCredentialsProfile,
}

impl ClientCredentialsProfileSource for FakeProfiles {
    async fn profile(
        &self,
        _request: &CustodyMaterialRequest,
    ) -> Result<ClientCredentialsProfile, RefreshProfileError> {
        Ok(self.profile.clone())
    }
}

#[derive(Clone, Default)]
struct FakeProviderHttp {
    requests: Arc<Mutex<Vec<ProviderHttpRequest>>>,
    response: Arc<Mutex<Option<Result<ProviderHttpResponse, ProviderHttpError>>>>,
}

impl FakeProviderHttp {
    fn returning(response: Result<ProviderHttpResponse, ProviderHttpError>) -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            response: Arc::new(Mutex::new(Some(response))),
        }
    }

    fn requests(&self) -> Vec<ProviderHttpRequest> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

#[async_trait::async_trait]
impl ProviderHttp for FakeProviderHttp {
    async fn post(&self, request: ProviderHttpRequest) -> Result<ProviderHttpResponse, ProviderHttpError> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request);
        self.response
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .expect("provider response")
    }
}

fn client_credentials_profile() -> ClientCredentialsProfile {
    ClientCredentialsProfile {
        operation_id: CredentialOperationId {
            value: "client-credentials-op".to_owned(),
        },
        token_endpoint: TokenEndpoint::parse_fixture("http://127.0.0.1:9/token").expect("endpoint"),
        client_authentication: ClientAuthentication::ClientSecretBasic {
            client_id: "machine".to_owned(),
            client_secret: trogon_std::SecretString::new("secret").expect("secret"),
        },
        scope: vec!["read".to_owned()],
        resources: vec!["https://api.example.invalid".to_owned()],
        audiences: vec!["api".to_owned()],
        fixed_parameters: vec![("tenant".to_owned(), "acme".to_owned())],
        response: OAuthResponseSpec::rfc6749(ScopeNormalization::Exact, ScopeSeparator::Space),
        issuer: "https://issuer.example".to_owned(),
    }
}

fn provider_response() -> Result<ProviderHttpResponse, ProviderHttpError> {
    Ok(ProviderHttpResponse {
        status: 200,
        retry_after: None,
        body: br#"{"access_token":"access-1","token_type":"Bearer","expires_in":3600,"scope":"read"}"#.to_vec(),
    })
}

#[tokio::test]
async fn client_credentials_dispatch_uses_the_reviewed_grant_target() {
    let http = FakeProviderHttp::returning(provider_response());
    let dispatch = ClientCredentialsDispatch::new(
        FakeProfiles {
            profile: client_credentials_profile(),
        },
        ProviderGrantEffects::new(http.clone(), || UNIX_EPOCH + Duration::from_secs(NOW)),
    );

    let tokens = dispatch.dispatch(&request()).await.expect("tokens");

    assert_eq!(tokens.access_token.as_str(), "access-1");
    let requests = http.requests();
    assert_eq!(requests.len(), 1);
    let ProviderRequestBody::Form(form) = &requests[0].body else {
        panic!("form body");
    };
    assert!(form.contains(&("grant_type".to_owned(), "client_credentials".to_owned())));
    assert!(form.contains(&("scope".to_owned(), "read".to_owned())));
    assert!(form.contains(&("resource".to_owned(), "https://api.example.invalid".to_owned())));
    assert!(form.contains(&("audience".to_owned(), "api".to_owned())));
    assert!(form.contains(&("tenant".to_owned(), "acme".to_owned())));
}

#[derive(Clone)]
struct FakeKeyPolicy;

impl KeyPolicy for FakeKeyPolicy {
    type Error = Infallible;

    async fn recheck(&self, _request: KeyPolicyRequest) -> Result<KeyPolicyDecision, Self::Error> {
        Ok(KeyPolicyDecision::Eligible)
    }
}

#[derive(Clone)]
struct FakeRecipients {
    key: nkeys::XKey,
}

impl RecipientKeySource for FakeRecipients {
    async fn resolve_recipient(
        &self,
        _acquisition: &trogonai_credential_broker_proto::v1alpha1::AcquisitionRef,
        _recipient: &AcquisitionRecipient,
    ) -> Result<RegisteredRecipient, RecipientError> {
        Ok(RegisteredRecipient {
            principal_id: PrincipalId {
                value: "runtime".to_owned(),
            },
            registration_revision: 1,
            recovery_fence: 1,
            xkey: RequesterXkey::parse(&self.key.public_key()).expect("xkey"),
        })
    }
}

#[derive(Clone, Default)]
struct FakeReplySealer;

impl ReplySealer for FakeReplySealer {
    fn seal_reply(&self, plaintext: &[u8], _recipient: &RequesterXkey) -> Result<SealedCredentialReply, SealError> {
        Ok(SealedCredentialReply {
            xkey_sealed_reply: plaintext.to_vec(),
        })
    }
}

fn recipient_request(public_key: &str) -> CustodyMaterialRequest {
    let mut request = request();
    request.acceptance = AcquisitionEvidence {
        connection_ref: MessageField::some(ConnectionRef::default()),
        credential_role: MessageField::some(CredentialRoleName::default()),
        recipient: MessageField::some(AcquisitionRecipient {
            principal_id: MessageField::some(PrincipalId {
                value: "runtime".to_owned(),
            }),
            registration_revision: 1,
            recovery_fence: 1,
            reply_key_sha256: Sha256::digest(public_key.as_bytes()).to_vec(),
        }),
        request_digest: MessageField::some(Digest::default()),
        authorization_generation: 1,
        correlation_id: MessageField::some(audit_correlation()),
        purpose: MessageField::some(AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        }),
        ..AcquisitionEvidence::default()
    };
    request
}

#[tokio::test]
async fn client_credentials_material_seals_the_provider_token_to_the_registered_recipient() {
    let key = nkeys::XKey::new();
    let http = FakeProviderHttp::returning(provider_response());
    let material = ClientCredentialsMaterial::new(
        FakeProfiles {
            profile: client_credentials_profile(),
        },
        ProviderGrantEffects::new(http, || UNIX_EPOCH + Duration::from_secs(NOW)),
        FakeRecipients { key: key.clone() },
        FakeReplySealer,
        FakeKeyPolicy,
        FixedEpochClock::from_secs(NOW),
        ValidityPolicy::new(Duration::from_secs(300), Duration::from_secs(30)),
    );

    let outcome = material
        .acquire(recipient_request(&key.public_key()))
        .await
        .expect("material");

    assert_eq!(outcome.access_metadata.credential_generation, 1);
    let reply = CredentialReply::decode_from_slice(&outcome.sealed_reply.xkey_sealed_reply).expect("reply");
    assert_eq!(
        reply.credential,
        Some(credential_reply::Credential::AccessCredential(b"access-1".to_vec()))
    );
    assert_eq!(reply.access_metadata.as_option(), Some(&outcome.access_metadata));
}

#[tokio::test]
async fn client_credentials_material_maps_a_missing_profile_to_a_typed_refusal() {
    #[derive(Clone)]
    struct MissingProfile;

    impl ClientCredentialsProfileSource for MissingProfile {
        async fn profile(
            &self,
            _request: &CustodyMaterialRequest,
        ) -> Result<ClientCredentialsProfile, RefreshProfileError> {
            Err(RefreshProfileError::Unavailable)
        }
    }

    let key = nkeys::XKey::new();
    let material = ClientCredentialsMaterial::new(
        MissingProfile,
        ProviderGrantEffects::new(FakeProviderHttp::returning(provider_response()), || {
            UNIX_EPOCH + Duration::from_secs(NOW)
        }),
        FakeRecipients { key: key.clone() },
        FakeReplySealer,
        FakeKeyPolicy,
        FixedEpochClock::from_secs(NOW),
        ValidityPolicy::new(Duration::from_secs(300), Duration::from_secs(30)),
    );

    assert_eq!(
        material
            .acquire(recipient_request(&key.public_key()))
            .await
            .expect_err("unavailable"),
        BrokerMaterialError::Unavailable
    );
    assert_eq!(
        material.refusal(&BrokerMaterialError::Unavailable),
        Some(AcquisitionFailureReason::CustodyUnavailable)
    );
}

#[allow(dead_code)]
fn authority() -> GrantedAuthority {
    GrantedAuthority {
        scopes: vec![ProviderScope {
            value: "read".to_owned(),
        }],
        resource_refs: Vec::new(),
        evidence: ScopeEvidence::ProviderReported.into(),
    }
}

#[derive(Default)]
struct HeldRefresh {
    calls: AtomicUsize,
    finish: Notify,
    invalid_grant: bool,
}

impl RefreshRunner for HeldRefresh {
    async fn refresh(&self, request: RefreshRequest) -> Result<RefreshSettlement, BrokerMaterialError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.finish.notified().await;
        if self.invalid_grant {
            return Ok(RefreshSettlement::InvalidGrant {
                operation_id: CredentialOperationId {
                    value: "refresh-op".to_owned(),
                },
            });
        }
        committed(request.material.credential_generation + 1)
    }
}

#[tokio::test]
async fn simultaneous_acquisitions_share_only_the_generation_and_recheck_each_recipient() {
    let read = FakeRead::returning(vec![
        Err(BrokerMaterialError::RefreshRequired),
        Err(BrokerMaterialError::RefreshRequired),
        Ok(outcome(2)),
        Err(BrokerMaterialError::RecipientMismatch),
    ]);
    let material = AdmittedOAuthMaterial::new(read.clone(), HeldRefresh::default());
    let mut second = request();
    second.operation.credential_operation_id = MessageField::some(CredentialOperationId {
        value: "other-operation".to_owned(),
    });
    second.acceptance.recipient = MessageField::some(AcquisitionRecipient {
        principal_id: MessageField::some(PrincipalId {
            value: "other-recipient".to_owned(),
        }),
        ..Default::default()
    });
    let mut leader = Box::pin(material.acquire(request()));
    let mut follower = Box::pin(material.acquire(second));
    assert!(futures::poll!(&mut leader).is_pending());
    assert!(futures::poll!(&mut follower).is_pending());
    assert_eq!(material.refresh.calls.load(Ordering::Relaxed), 1);
    material.refresh.finish.notify_one();
    assert_eq!(leader.await.expect("leader").access_metadata.credential_generation, 2);
    assert_eq!(
        follower.await.expect_err("recipient changed"),
        AdmittedOAuthMaterialError::Material(BrokerMaterialError::RecipientMismatch)
    );
    assert_eq!(read.generations(), vec![1, 1, 2, 2]);
}

#[tokio::test]
async fn cancelled_sender_releases_the_slot_without_redispatching_a_waiter() {
    let manager = OAuthRefreshManager::default();
    let refresh = HeldRefresh::default();
    let first = request();
    let mut leader = Box::pin(manager.refresh(&first, &refresh));
    let mut follower = Box::pin(manager.refresh(&first, &refresh));
    assert!(futures::poll!(&mut leader).is_pending());
    assert!(futures::poll!(&mut follower).is_pending());
    drop(leader);
    assert_eq!(
        follower.await,
        Err(AdmittedOAuthMaterialError::Material(BrokerMaterialError::Unavailable))
    );
    assert_eq!(refresh.calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        manager.refresh(&first, &FakeRefresh::returning(committed(2))).await,
        Ok(2)
    );
}

fn for_tenant(tenant: &str) -> CustodyMaterialRequest {
    let mut input = request();
    input
        .operation
        .acquisition_ref
        .as_option_mut()
        .expect("acquisition")
        .tenant_id = MessageField::some(NodeId {
        value: tenant.to_owned(),
    });
    input
}

#[tokio::test]
async fn platform_app_reserves_capacity_for_other_tenants_and_bounds_the_total() {
    let manager = OAuthRefreshManager::default();
    let refresh = HeldRefresh::default();
    let mut active = Vec::new();
    for tenant in ["tenant-a", "tenant-b"] {
        for generation in 1..=4 {
            let mut input = for_tenant(tenant);
            input.acceptance.authorization_generation = generation;
            let shared = &manager;
            let runner = &refresh;
            let mut pending = Box::pin(async move { shared.refresh(&input, runner).await });
            assert!(futures::poll!(&mut pending).is_pending());
            active.push(pending);
        }
        let mut extra = for_tenant(tenant);
        extra.credential_generation = 2;
        assert_eq!(
            manager.refresh(&extra, &FakeRefresh::returning(committed(3))).await,
            Err(AdmittedOAuthMaterialError::Material(BrokerMaterialError::Unavailable))
        );
    }
    assert_eq!(refresh.calls.load(Ordering::Relaxed), 8);
    assert_eq!(
        manager
            .refresh(&for_tenant("tenant-c"), &FakeRefresh::returning(committed(2)))
            .await,
        Err(AdmittedOAuthMaterialError::Material(BrokerMaterialError::Unavailable))
    );
    drop(active);
    assert_eq!(
        manager.refresh(&request(), &FakeRefresh::returning(committed(2))).await,
        Ok(2)
    );
}

#[tokio::test(start_paused = true)]
async fn rate_limit_blocks_the_shared_app_before_dispatch_but_leaves_other_apps_available() {
    let manager = OAuthRefreshManager::default();
    let limited = FakeRefresh::returning(Ok(RefreshSettlement::Rejected {
        reason: RefreshRejectionReason::ProviderRateLimited,
        retry_after: Some(Duration::from_secs(60)),
    }));
    let unavailable = Err(AdmittedOAuthMaterialError::Material(BrokerMaterialError::Unavailable));
    assert_eq!(manager.refresh(&request(), &limited).await, unavailable);
    let sender = FakeRefresh::returning(committed(2));
    let mut other = for_tenant("another-tenant");
    assert_eq!(manager.refresh(&other, &sender).await, unavailable);
    assert!(sender.requests().is_empty());
    let Some(acquisition_method::Method::StoredOauth(grant)) =
        other.acceptance.method.as_option_mut().expect("method").method.as_mut()
    else {
        panic!("stored grant");
    };
    grant
        .provider_app_ref
        .as_option_mut()
        .expect("provider app")
        .provider_app_id = MessageField::some(ProviderAppId {
        value: "app-2".to_owned(),
    });
    assert_eq!(manager.refresh(&other, &sender).await, Ok(2));
    tokio::time::advance(Duration::from_secs(59)).await;
    assert_eq!(manager.refresh(&request(), &limited).await, unavailable);
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(
        manager.refresh(&request(), &FakeRefresh::returning(committed(2))).await,
        Ok(2)
    );
}

#[tokio::test]
async fn missing_app_and_unexpected_generations_never_release_credentials() {
    let manager = OAuthRefreshManager::default();
    let sender = FakeRefresh::returning(committed(3));
    let mut malformed = request();
    malformed.acceptance.method = MessageField::default();
    assert_eq!(
        manager.refresh(&malformed, &sender).await,
        Err(AdmittedOAuthMaterialError::Material(BrokerMaterialError::Denied))
    );
    assert!(sender.requests().is_empty());
    assert_eq!(
        manager.refresh(&request(), &sender).await,
        Err(AdmittedOAuthMaterialError::Material(
            BrokerMaterialError::IntegrityFailure
        ))
    );
}

#[tokio::test]
async fn invalid_grant_requires_reconnect_for_the_sender_and_waiters() {
    let manager = OAuthRefreshManager::default();
    let refresh = HeldRefresh {
        invalid_grant: true,
        ..Default::default()
    };
    let first = request();
    let mut leader = Box::pin(manager.refresh(&first, &refresh));
    let mut follower = Box::pin(manager.refresh(&first, &refresh));
    assert!(futures::poll!(&mut leader).is_pending());
    assert!(futures::poll!(&mut follower).is_pending());
    assert_eq!(refresh.calls.load(Ordering::Relaxed), 1);
    refresh.finish.notify_one();
    let reconnect = Err(AdmittedOAuthMaterialError::Material(
        BrokerMaterialError::ReconnectRequired,
    ));
    assert_eq!(leader.await, reconnect);
    assert_eq!(follower.await, reconnect);
}
