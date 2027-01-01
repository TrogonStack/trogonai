use std::convert::Infallible;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use buffa::{Message, MessageField};
use sha2::{Digest, Sha256};
use trogon_credential_domain::{
    AuditCorrelationId, CredentialIdentity, CredentialKind as StoreCredentialKind, CredentialOwnerId, CredentialRef,
    CredentialScope, CredentialVersion, SourceKind,
};
use trogon_secret_store::{SecretMaterial, SecretStoreCorrelatedGet, SecretStoreError};
use trogon_std::SecretString;
use trogon_std::time::FixedEpochClock;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuditCorrelationId as ProtoAuditCorrelationId, ConnectionId, ConnectionRef, CredentialBinding,
    CredentialOperationId, CredentialRoleName, Digest as TypesDigest, PrincipalId, access_expiry::Evidence,
};
use trogonai_credential_broker_proto::custody::v1alpha1::CustodyOperationRef;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionEvidence, AcquisitionFailureReason, AcquisitionMethod, AcquisitionPurpose, AcquisitionRecipient,
    AcquisitionRef, CredentialReply, SealedCredentialReply, StaticCredentialAcquisition, StaticCredentialKind,
    acquisition_method, acquisition_purpose, credential_reply,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_credentials_proto::v1alpha1::{CredentialKind, CredentialLifecycle};

use super::*;
use crate::broker::ports::{CustodyMaterial, CustodyMaterialRequest, KeyPolicy, KeyPolicyDecision, KeyPolicyRequest};
use crate::broker_material::{BindingError, RecipientError, RecipientKeySource, RegisteredRecipient, ReplySealer};
use crate::{RequesterXkey, SealError};

const NOW: u64 = 1_000;
const API_KEY: &str = "pat-secret";

fn secret_ref() -> SecretRef {
    SecretRef { id: "a".repeat(43) }
}

fn connection_ref() -> ConnectionRef {
    ConnectionRef {
        connection_id: MessageField::some(ConnectionId {
            value: "connection-1".to_owned(),
        }),
        ..Default::default()
    }
}

fn role() -> CredentialRoleName {
    CredentialRoleName {
        value: "api".to_owned(),
    }
}

fn store_ref(version: u64) -> CredentialRef {
    let identity = CredentialIdentity::derive(
        CredentialScope::source(CredentialOwnerId::new("tenant").expect("owner"), SourceKind::Linear),
        StoreCredentialKind::SecretToken,
    );
    CredentialRef::new(identity, CredentialVersion::new(version).expect("version"))
}

fn tenant() -> NodeId {
    NodeId {
        value: "tenant-node".to_owned(),
    }
}

fn correlation() -> ProtoAuditCorrelationId {
    ProtoAuditCorrelationId {
        value: "audit-1".to_owned(),
    }
}

fn recipient_key() -> nkeys::XKey {
    nkeys::XKey::new()
}

fn recipient(public_key: &str) -> AcquisitionRecipient {
    AcquisitionRecipient {
        principal_id: MessageField::some(PrincipalId {
            value: "runtime".to_owned(),
        }),
        registration_revision: 1,
        recovery_fence: 1,
        reply_key_sha256: Sha256::digest(public_key.as_bytes()).to_vec(),
    }
}

fn acceptance(recipient: AcquisitionRecipient, kind: StaticCredentialKind) -> AcquisitionEvidence {
    AcquisitionEvidence {
        connection_ref: MessageField::some(connection_ref()),
        credential_role: MessageField::some(role()),
        method: MessageField::some(AcquisitionMethod {
            method: Some(acquisition_method::Method::StaticCredential(Box::new(
                StaticCredentialAcquisition {
                    kind: kind.into(),
                    binding_generation: 1,
                },
            ))),
        }),
        recipient: MessageField::some(recipient),
        request_digest: MessageField::some(TypesDigest::default()),
        authorization_generation: 1,
        correlation_id: MessageField::some(correlation()),
        purpose: MessageField::some(AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        }),
        ..Default::default()
    }
}

fn request(recipient: AcquisitionRecipient, kind: StaticCredentialKind) -> CustodyMaterialRequest {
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
        acceptance: acceptance(recipient, kind),
        credential_generation: 1,
        correlation_id: correlation(),
    }
}

fn selected() -> SelectedStaticCredential {
    SelectedStaticCredential {
        connection_ref: connection_ref(),
        secret_ref: secret_ref(),
        store_ref: store_ref(3),
        binding: CredentialBinding {
            role: MessageField::some(role()),
            secret_ref: MessageField::some(secret_ref()),
            binding_generation: 1,
            borrowed: false,
        },
        kind: CredentialKind::ConnectorApiKey,
        lifecycle: CredentialLifecycle::Active,
    }
}

fn validity() -> ValidityPolicy {
    ValidityPolicy::new(Duration::from_secs(300), Duration::from_secs(30))
}

#[derive(Clone)]
struct FakeBindings {
    selections: Arc<Mutex<Vec<SelectedStaticCredential>>>,
    calls: Arc<Mutex<usize>>,
}

impl FakeBindings {
    fn new(selections: Vec<SelectedStaticCredential>) -> Self {
        Self {
            selections: Arc::new(Mutex::new(selections)),
            calls: Arc::new(Mutex::new(0)),
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl StaticCredentialBindingSource for FakeBindings {
    async fn select(&self, _admitted: &AdmittedStaticCredential) -> Result<SelectedStaticCredential, BindingError> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        let mut selections = self.selections.lock().unwrap_or_else(PoisonError::into_inner);
        if selections.len() > 1 {
            Ok(selections.remove(0))
        } else {
            Ok(selections[0].clone())
        }
    }
}

#[derive(Clone)]
struct FakeStore {
    calls: Arc<Mutex<usize>>,
    material: SecretMaterial,
}

impl FakeStore {
    fn new(material: SecretMaterial) -> Self {
        Self {
            calls: Arc::new(Mutex::new(0)),
            material,
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl SecretStoreCorrelatedGet for FakeStore {
    type Error = SecretStoreError;

    async fn get_correlated(
        &self,
        _credential: &CredentialRef,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<SecretMaterial, Self::Error> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Ok(self.material.clone())
    }
}

#[derive(Clone)]
struct FakeKeyPolicy {
    calls: Arc<Mutex<usize>>,
    decisions: Arc<Mutex<Vec<KeyPolicyDecision>>>,
}

impl FakeKeyPolicy {
    fn new(decisions: Vec<KeyPolicyDecision>) -> Self {
        Self {
            calls: Arc::new(Mutex::new(0)),
            decisions: Arc::new(Mutex::new(decisions)),
        }
    }
}

impl KeyPolicy for FakeKeyPolicy {
    type Error = Infallible;

    async fn recheck(&self, _request: KeyPolicyRequest) -> Result<KeyPolicyDecision, Self::Error> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        let mut decisions = self.decisions.lock().unwrap_or_else(PoisonError::into_inner);
        if decisions.is_empty() {
            Ok(KeyPolicyDecision::Eligible)
        } else {
            Ok(decisions.remove(0))
        }
    }
}

#[derive(Clone)]
struct FakeRecipients {
    key: nkeys::XKey,
    calls: Arc<Mutex<usize>>,
}

impl FakeRecipients {
    fn new(key: nkeys::XKey) -> Self {
        Self {
            key,
            calls: Arc::new(Mutex::new(0)),
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl RecipientKeySource for FakeRecipients {
    async fn resolve_recipient(
        &self,
        _acquisition: &trogonai_credential_broker_proto::v1alpha1::AcquisitionRef,
        _recipient: &AcquisitionRecipient,
    ) -> Result<RegisteredRecipient, RecipientError> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Ok(RegisteredRecipient {
            principal_id: PrincipalId {
                value: "runtime".to_owned(),
            },
            registration_revision: 1,
            recovery_fence: 1,
            xkey: RequesterXkey::parse(&self.key.public_key()).expect("recipient key"),
        })
    }
}

#[derive(Clone, Default)]
struct FakeSealer {
    calls: Arc<Mutex<usize>>,
}

impl FakeSealer {
    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ReplySealer for FakeSealer {
    fn seal_reply(&self, plaintext: &[u8], _recipient: &RequesterXkey) -> Result<SealedCredentialReply, SealError> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Ok(SealedCredentialReply {
            xkey_sealed_reply: plaintext.to_vec(),
        })
    }
}

#[tokio::test]
async fn a_denied_key_policy_stops_before_selection_or_fetch() {
    let key = recipient_key();
    let bindings = FakeBindings::new(vec![selected()]);
    let store = FakeStore::new(SecretMaterial::Plaintext(SecretString::new(API_KEY).expect("api key")));
    let recipients = FakeRecipients::new(key.clone());
    let sealer = FakeSealer::default();
    let material = StoredStaticCredentialMaterial::new(
        bindings.clone(),
        store.clone(),
        FakeKeyPolicy::new(vec![KeyPolicyDecision::Denied]),
        recipients.clone(),
        sealer.clone(),
        FixedEpochClock::from_secs(NOW),
        validity(),
    );

    assert_eq!(
        material
            .acquire(request(recipient(&key.public_key()), StaticCredentialKind::ApiKey))
            .await
            .expect_err("key denial"),
        StaticMaterialError::KeyDenied
    );
    assert_eq!(bindings.calls(), 0);
    assert_eq!(store.calls(), 0);
    assert_eq!(recipients.calls(), 0);
    assert_eq!(sealer.calls(), 0);
}

#[tokio::test]
async fn a_binding_change_after_the_store_read_is_stale() {
    let key = recipient_key();
    let mut changed = selected();
    changed.store_ref = store_ref(4);
    let bindings = FakeBindings::new(vec![selected(), changed]);
    let store = FakeStore::new(SecretMaterial::Plaintext(SecretString::new(API_KEY).expect("api key")));
    let sealer = FakeSealer::default();
    let material = StoredStaticCredentialMaterial::new(
        bindings.clone(),
        store.clone(),
        FakeKeyPolicy::new(Vec::new()),
        FakeRecipients::new(key.clone()),
        sealer.clone(),
        FixedEpochClock::from_secs(NOW),
        validity(),
    );

    assert_eq!(
        material
            .acquire(request(recipient(&key.public_key()), StaticCredentialKind::ApiKey))
            .await
            .expect_err("changed binding"),
        StaticMaterialError::StaleGeneration
    );
    assert_eq!(bindings.calls(), 2);
    assert_eq!(store.calls(), 1);
    assert_eq!(sealer.calls(), 0);
}

#[tokio::test]
async fn a_binding_generation_change_after_the_store_read_is_stale() {
    let key = recipient_key();
    let mut changed = selected();
    changed.binding.binding_generation = 2;
    let bindings = FakeBindings::new(vec![selected(), changed]);
    let store = FakeStore::new(SecretMaterial::Plaintext(SecretString::new(API_KEY).expect("api key")));
    let sealer = FakeSealer::default();
    let material = StoredStaticCredentialMaterial::new(
        bindings.clone(),
        store.clone(),
        FakeKeyPolicy::new(Vec::new()),
        FakeRecipients::new(key.clone()),
        sealer.clone(),
        FixedEpochClock::from_secs(NOW),
        validity(),
    );

    assert_eq!(
        material
            .acquire(request(recipient(&key.public_key()), StaticCredentialKind::ApiKey))
            .await
            .expect_err("changed binding generation"),
        StaticMaterialError::StaleGeneration
    );
    assert_eq!(bindings.calls(), 2);
    assert_eq!(store.calls(), 1);
    assert_eq!(sealer.calls(), 0);
}

#[tokio::test]
async fn an_api_key_reply_is_directly_sealed_and_network_safe() {
    let recipient_key = recipient_key();
    let service_key = nkeys::XKey::new();
    let sealer =
        NkeysReplySealer::from_seed(&SecretString::new(service_key.seed().expect("service seed")).expect("seed"))
            .expect("reply sealer");
    let material = StoredStaticCredentialMaterial::new(
        FakeBindings::new(vec![selected()]),
        FakeStore::new(SecretMaterial::Plaintext(SecretString::new(API_KEY).expect("api key"))),
        FakeKeyPolicy::new(Vec::new()),
        FakeRecipients::new(recipient_key.clone()),
        sealer,
        FixedEpochClock::from_secs(NOW),
        validity(),
    );

    let outcome = material
        .acquire(request(
            recipient(&recipient_key.public_key()),
            StaticCredentialKind::ApiKey,
        ))
        .await
        .expect("static material");

    assert!(
        !outcome
            .sealed_reply
            .xkey_sealed_reply
            .windows(API_KEY.len())
            .any(|window| window == API_KEY.as_bytes())
    );
    let opened = recipient_key
        .open(&outcome.sealed_reply.xkey_sealed_reply, &service_key)
        .expect("open sealed reply");
    let reply = CredentialReply::decode_from_slice(&opened).expect("decode reply");
    assert_eq!(
        reply.credential,
        Some(credential_reply::Credential::ApiKey(API_KEY.as_bytes().to_vec()))
    );
    assert_eq!(reply.access_metadata.as_option(), Some(&outcome.access_metadata));
    assert_eq!(outcome.access_metadata.credential_generation, 1);
    assert!(matches!(
        outcome
            .access_metadata
            .provider_expiry
            .as_option()
            .and_then(|expiry: &AccessExpiry| expiry.evidence.as_ref()),
        Some(Evidence::Unknown(_))
    ));
    assert!(
        outcome
            .access_metadata
            .valid_until
            .as_option()
            .is_some_and(|valid_until| valid_until.seconds > NOW as i64)
    );
}

#[tokio::test]
async fn a_basic_profile_is_refused_before_the_store_until_its_layout_is_pinned() {
    let key = recipient_key();
    let mut basic = selected();
    basic.kind = CredentialKind::ConnectorBasic;
    let bindings = FakeBindings::new(vec![basic]);
    let store = FakeStore::new(SecretMaterial::Plaintext(
        SecretString::new("username").expect("username"),
    ));
    let recipients = FakeRecipients::new(key.clone());
    let sealer = FakeSealer::default();
    let material = StoredStaticCredentialMaterial::new(
        bindings.clone(),
        store.clone(),
        FakeKeyPolicy::new(Vec::new()),
        recipients.clone(),
        sealer.clone(),
        FixedEpochClock::from_secs(NOW),
        validity(),
    );

    assert_eq!(
        material
            .acquire(request(recipient(&key.public_key()), StaticCredentialKind::Basic))
            .await
            .expect_err("unpinned Basic layout"),
        StaticMaterialError::BasicStorageNotPinned
    );
    assert_eq!(bindings.calls(), 1);
    assert_eq!(store.calls(), 0);
    assert_eq!(recipients.calls(), 0);
    assert_eq!(sealer.calls(), 0);
}

#[test]
fn basic_storage_is_an_unsupported_profile_refusal() {
    let key = recipient_key();
    let material = StoredStaticCredentialMaterial::new(
        FakeBindings::new(vec![selected()]),
        FakeStore::new(SecretMaterial::Plaintext(SecretString::new(API_KEY).expect("api key"))),
        FakeKeyPolicy::new(Vec::new()),
        FakeRecipients::new(key),
        FakeSealer::default(),
        FixedEpochClock::from_secs(NOW),
        validity(),
    );

    assert_eq!(
        material.refusal(&StaticMaterialError::BasicStorageNotPinned),
        Some(AcquisitionFailureReason::UnsupportedProfile)
    );
}

#[tokio::test]
async fn a_binding_generation_change_is_refused_before_the_store() {
    let key = recipient_key();
    let mut changed = selected();
    changed.binding.binding_generation = 2;
    let bindings = FakeBindings::new(vec![changed]);
    let store = FakeStore::new(SecretMaterial::Plaintext(SecretString::new(API_KEY).expect("api key")));
    let recipients = FakeRecipients::new(key.clone());
    let sealer = FakeSealer::default();
    let material = StoredStaticCredentialMaterial::new(
        bindings.clone(),
        store.clone(),
        FakeKeyPolicy::new(Vec::new()),
        recipients.clone(),
        sealer.clone(),
        FixedEpochClock::from_secs(NOW),
        validity(),
    );

    assert_eq!(
        material
            .acquire(request(recipient(&key.public_key()), StaticCredentialKind::ApiKey))
            .await
            .expect_err("stale binding generation"),
        StaticMaterialError::StaleGeneration
    );
    assert_eq!(store.calls(), 0);
    assert_eq!(recipients.calls(), 0);
    assert_eq!(sealer.calls(), 0);
}

#[tokio::test]
async fn an_unusable_credential_requires_reconnect_before_the_store() {
    let key = recipient_key();
    let mut unusable = selected();
    unusable.lifecycle = CredentialLifecycle::Unusable;
    let bindings = FakeBindings::new(vec![unusable]);
    let store = FakeStore::new(SecretMaterial::Plaintext(SecretString::new(API_KEY).expect("api key")));
    let recipients = FakeRecipients::new(key.clone());
    let sealer = FakeSealer::default();
    let material = StoredStaticCredentialMaterial::new(
        bindings.clone(),
        store.clone(),
        FakeKeyPolicy::new(Vec::new()),
        recipients.clone(),
        sealer.clone(),
        FixedEpochClock::from_secs(NOW),
        validity(),
    );

    assert_eq!(
        material
            .acquire(request(recipient(&key.public_key()), StaticCredentialKind::ApiKey))
            .await
            .expect_err("reconnect required"),
        StaticMaterialError::ReconnectRequired
    );
    assert_eq!(store.calls(), 0);
    assert_eq!(recipients.calls(), 0);
    assert_eq!(sealer.calls(), 0);
}

#[tokio::test]
async fn a_basic_request_for_another_credential_kind_is_denied_before_the_store() {
    let key = recipient_key();
    let bindings = FakeBindings::new(vec![selected()]);
    let store = FakeStore::new(SecretMaterial::Plaintext(SecretString::new(API_KEY).expect("api key")));
    let recipients = FakeRecipients::new(key.clone());
    let sealer = FakeSealer::default();
    let material = StoredStaticCredentialMaterial::new(
        bindings.clone(),
        store.clone(),
        FakeKeyPolicy::new(Vec::new()),
        recipients.clone(),
        sealer.clone(),
        FixedEpochClock::from_secs(NOW),
        validity(),
    );

    assert_eq!(
        material
            .acquire(request(recipient(&key.public_key()), StaticCredentialKind::Basic))
            .await
            .expect_err("kind mismatch"),
        StaticMaterialError::Denied
    );
    assert_eq!(store.calls(), 0);
    assert_eq!(recipients.calls(), 0);
    assert_eq!(sealer.calls(), 0);
}

#[tokio::test]
async fn a_recipient_that_is_not_the_registered_key_is_refused() {
    let requested_key = recipient_key();
    let registered_key = recipient_key();
    let bindings = FakeBindings::new(vec![selected()]);
    let store = FakeStore::new(SecretMaterial::Plaintext(SecretString::new(API_KEY).expect("api key")));
    let recipients = FakeRecipients::new(registered_key);
    let sealer = FakeSealer::default();
    let material = StoredStaticCredentialMaterial::new(
        bindings.clone(),
        store.clone(),
        FakeKeyPolicy::new(Vec::new()),
        recipients.clone(),
        sealer.clone(),
        FixedEpochClock::from_secs(NOW),
        validity(),
    );

    assert_eq!(
        material
            .acquire(request(
                recipient(&requested_key.public_key()),
                StaticCredentialKind::ApiKey,
            ))
            .await
            .expect_err("recipient mismatch"),
        StaticMaterialError::RecipientMismatch
    );
    assert_eq!(store.calls(), 1);
    assert_eq!(recipients.calls(), 1);
    assert_eq!(sealer.calls(), 0);
}
