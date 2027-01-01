use std::num::NonZeroU32;
use std::time::Duration;
use std::time::UNIX_EPOCH;

use buffa_types::google::protobuf::Timestamp;
use trogon_key_custody::{KeyCustodyRead, KeyCustodyStoreConfig, KeyCustodyStores, StaticOpenBaoToken};
use trogon_key_management::test_support::{InMemoryKeyManagement, TestAdmission};
use trogon_key_management::{KeyPurpose, KeyRef, TenantId};
use trogon_key_management_openbao::ExecuteHttp;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::SecretString;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuditCorrelationId, access_expiry::Evidence,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_credentials_proto::v1alpha1::CredentialPurpose;
use zeroize::Zeroizing;

use crate::broker_material::{
    TokenSetOpenError, TokenSetOpener, TokenSetPlaintext, TokenSetSealBinding, TokenSetSealError, TokenSetSealer,
};

use super::envelope::TokenSetEnvelope;
use super::{KsmTokenSetEnvelope, TokenSetKeySelectionError, TokenSetKeySeries, TokenSetKeySeriesSource};

mod key_series_source_tests;
mod openbao_tests;

const TENANT: &str = "tenant-node";

#[derive(Clone)]
struct FixedKeySeries {
    key_ref: KeyRef,
    generation: u32,
    customer_key_ref: Option<KeyRef>,
}

impl TokenSetKeySeriesSource for FixedKeySeries {
    async fn select(
        &self,
        binding: &TokenSetSealBinding,
        generation: Option<NonZeroU32>,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<TokenSetKeySeries, TokenSetKeySelectionError> {
        let generation =
            generation.unwrap_or(NonZeroU32::new(self.generation).expect("fixture generation is positive"));
        match &self.customer_key_ref {
            Some(customer) => TokenSetKeySeries::customer_managed(
                &binding.tenant_id,
                generation.get(),
                self.key_ref.clone(),
                customer.clone(),
            ),
            None => TokenSetKeySeries::new(&binding.tenant_id, generation.get(), self.key_ref.clone()),
        }
    }
}

fn fixture() -> KsmTokenSetEnvelope<FixedKeySeries, InMemoryKeyManagement> {
    let key_ref = KeyRef::new("token-set-key").expect("key ref");
    let kms = InMemoryKeyManagement::default();
    kms.install_key(
        key_ref.clone(),
        TenantId::new(TENANT).expect("tenant"),
        KeyPurpose::new("sealing").expect("purpose"),
        Zeroizing::new([7u8; 32]),
    )
    .expect("install key");
    KsmTokenSetEnvelope::new(
        FixedKeySeries {
            key_ref,
            generation: 1,
            customer_key_ref: None,
        },
        kms,
    )
}

fn binding(tenant: &str, purpose: CredentialPurpose, generation: u64) -> TokenSetSealBinding {
    TokenSetSealBinding {
        tenant_id: NodeId {
            value: tenant.to_owned(),
        },
        secret_ref: SecretRef { id: "a".repeat(43) },
        purpose,
        bundle_generation: generation,
    }
}

fn correlation() -> AuditCorrelationId {
    AuditCorrelationId {
        value: "audit-1".to_owned(),
    }
}

fn plaintext(generation: u64) -> TokenSetPlaintext {
    TokenSetPlaintext {
        access_token: SecretString::new("access-token").expect("access"),
        refresh_token: Some(SecretString::new("refresh-token").expect("refresh")),
        token_type: "Bearer".to_owned(),
        access_expiry: AccessExpiry {
            evidence: Some(Evidence::ReportedExpiresAt(Box::new(Timestamp {
                seconds: 2_000,
                nanos: 0,
                ..Default::default()
            }))),
        },
        refresh_token_expires_at: Some(UNIX_EPOCH + Duration::from_secs(3_000)),
        earliest_refresh_at: None,
        granted_scope: Some(vec!["read".to_owned(), "write".to_owned()]),
        issuer: "https://issuer.example".to_owned(),
        resource: Some("https://mcp.example".to_owned()),
        bundle_generation: generation,
        operation_id: "op-1".to_owned(),
        fence: 1,
    }
}

#[derive(Clone)]
struct RefuseHttp;

impl ExecuteHttp for RefuseHttp {
    type Error = std::convert::Infallible;

    async fn execute(&self, _request: reqwest::Request) -> Result<reqwest::Response, Self::Error> {
        panic!("key custody must refuse an unregistered tenant before using OpenBao");
    }
}

#[tokio::test]
async fn the_custody_reader_without_a_tenant_default_cannot_seal() {
    let nats = JetStreamTestServer::start().await;
    let js = nats.jetstream().await;
    let config = KeyCustodyStoreConfig::default();
    KeyCustodyStores::open(js.clone(), config.clone())
        .await
        .expect("provision protected key-custody stores");
    let custody = KeyCustodyRead::open(js, config)
        .await
        .expect("attach to protected key-custody stores");
    let envelope = KsmTokenSetEnvelope::from_custody_read(
        &custody,
        RefuseHttp,
        StaticOpenBaoToken::new("fixture-token"),
        Duration::from_secs(1),
    );
    let binding = binding(TENANT, CredentialPurpose::Live, 1);

    assert!(matches!(
        envelope.seal(&plaintext(1), &binding, &correlation()).await,
        Err(TokenSetSealError::Unavailable)
    ));
}

#[tokio::test]
async fn round_trips_a_token_set_through_the_local_ksm_fixture() {
    let envelope = fixture();
    let binding = binding(TENANT, CredentialPurpose::Live, 1);
    let mut plaintext = plaintext(1);
    plaintext.earliest_refresh_at = Some(UNIX_EPOCH + Duration::from_secs(1_999));
    let sealed = envelope.seal(&plaintext, &binding, &correlation()).await.expect("seal");
    let opened = envelope.open(&sealed, &binding, &correlation()).await.expect("open");
    assert_eq!(opened.access_token.as_str(), "access-token");
    assert_eq!(
        opened.refresh_token.as_ref().map(SecretString::as_str),
        Some("refresh-token")
    );
    assert_eq!(opened.access_expiry, plaintext.access_expiry);
    assert_eq!(opened.earliest_refresh_at, plaintext.earliest_refresh_at);
    assert_eq!(
        opened.refresh_token_expires_at,
        Some(UNIX_EPOCH + Duration::from_secs(3_000))
    );
    assert_eq!(opened.granted_scope, Some(vec!["read".to_owned(), "write".to_owned()]));
    assert_eq!(opened.bundle_generation, 1);
    assert_eq!(opened.operation_id, "op-1");
    assert_eq!(opened.fence, 1);
}

#[tokio::test]
async fn customer_managed_open_requires_both_shares_in_authoritative_order() {
    let keys = InMemoryKeyManagement::default();
    let platform = KeyRef::new("platform-key").expect("platform ref");
    let customer = KeyRef::new("customer-key").expect("customer ref");
    for (key, material) in [(&platform, [7; 32]), (&customer, [9; 32])] {
        keys.install_key(
            key.clone(),
            TenantId::new(TENANT).expect("tenant"),
            KeyPurpose::new("sealing").expect("purpose"),
            Zeroizing::new(material),
        )
        .expect("install key");
    }
    let envelope = KsmTokenSetEnvelope::new(
        FixedKeySeries {
            key_ref: platform,
            generation: 1,
            customer_key_ref: Some(customer),
        },
        keys,
    );
    let binding = binding(TENANT, CredentialPurpose::Live, 1);
    let sealed = envelope
        .seal(&plaintext(1), &binding, &correlation())
        .await
        .expect("seal both shares");
    envelope
        .open(&sealed, &binding, &correlation())
        .await
        .expect("open both shares");

    let mut decoded = TokenSetEnvelope::decode(&sealed).expect("decode");
    assert_eq!(decoded.wraps[0].kek_ref, "platform-key");
    assert_eq!(decoded.wraps[1].kek_ref, "customer-key");
    decoded.wraps.swap(0, 1);
    assert!(matches!(
        envelope.open(&decoded.encode(), &binding, &correlation()).await,
        Err(TokenSetOpenError::Integrity)
    ));
    decoded.wraps.remove(0);
    assert!(matches!(
        envelope.open(&decoded.encode(), &binding, &correlation()).await,
        Err(TokenSetOpenError::Integrity)
    ));
}

#[tokio::test]
async fn refuses_a_different_tenant() {
    let envelope = fixture();
    let sealed = envelope
        .seal(
            &plaintext(1),
            &binding(TENANT, CredentialPurpose::Live, 1),
            &correlation(),
        )
        .await
        .expect("seal");
    let other = binding("other-tenant", CredentialPurpose::Live, 1);
    assert_eq!(
        envelope
            .open(&sealed, &other, &correlation())
            .await
            .expect_err("tenant mismatch"),
        TokenSetOpenError::Integrity
    );
}

#[tokio::test]
async fn envelope_names_the_token_set_series_and_data_key_generation() {
    let envelope = fixture();
    let sealed = envelope
        .seal(
            &plaintext(7),
            &binding(TENANT, CredentialPurpose::Live, 7),
            &correlation(),
        )
        .await
        .expect("seal");
    let decoded = TokenSetEnvelope::decode(&sealed).expect("decode");
    assert_eq!(decoded.series_id, format!("{TENANT}.token-sets"));
    assert_eq!(decoded.generation, 1);
}

#[tokio::test]
async fn seal_refuses_plaintext_for_another_bundle_generation() {
    let envelope = fixture();
    let error = envelope
        .seal(
            &plaintext(2),
            &binding(TENANT, CredentialPurpose::Live, 1),
            &correlation(),
        )
        .await
        .expect_err("generation mismatch");
    assert_eq!(error, TokenSetSealError::Internal);
}

#[tokio::test]
async fn seal_maps_a_paused_key_backend_to_key_denied() {
    let key_ref = KeyRef::new("token-set-key").expect("key ref");
    let kms = InMemoryKeyManagement::default();
    kms.install_key(
        key_ref.clone(),
        TenantId::new(TENANT).expect("tenant"),
        KeyPurpose::new("sealing").expect("purpose"),
        Zeroizing::new([7u8; 32]),
    )
    .expect("install key");
    kms.set_admission(TestAdmission::Paused).expect("pause");
    let envelope = KsmTokenSetEnvelope::new(
        FixedKeySeries {
            key_ref,
            generation: 1,
            customer_key_ref: None,
        },
        kms,
    );
    let error = envelope
        .seal(
            &plaintext(1),
            &binding(TENANT, CredentialPurpose::Live, 1),
            &correlation(),
        )
        .await
        .expect_err("paused backend");
    assert_eq!(error, TokenSetSealError::KeyDenied);
}

#[tokio::test]
async fn refuses_a_different_bundle_generation() {
    let envelope = fixture();
    let sealed = envelope
        .seal(
            &plaintext(1),
            &binding(TENANT, CredentialPurpose::Live, 1),
            &correlation(),
        )
        .await
        .expect("seal");
    let wrong = binding(TENANT, CredentialPurpose::Live, 2);
    assert_eq!(
        envelope
            .open(&sealed, &wrong, &correlation())
            .await
            .expect_err("generation mismatch"),
        TokenSetOpenError::Integrity
    );
}

#[tokio::test]
async fn refuses_a_different_purpose() {
    let envelope = fixture();
    let sealed = envelope
        .seal(
            &plaintext(1),
            &binding(TENANT, CredentialPurpose::Live, 1),
            &correlation(),
        )
        .await
        .expect("seal");
    let staged = binding(TENANT, CredentialPurpose::Staged, 1);
    assert_eq!(
        envelope
            .open(&sealed, &staged, &correlation())
            .await
            .expect_err("purpose mismatch"),
        TokenSetOpenError::Integrity
    );
}

#[tokio::test]
async fn refuses_tampered_ciphertext() {
    let envelope = fixture();
    let sealed = envelope
        .seal(
            &plaintext(1),
            &binding(TENANT, CredentialPurpose::Live, 1),
            &correlation(),
        )
        .await
        .expect("seal");
    let mut decoded = TokenSetEnvelope::decode(&sealed).expect("decode");
    decoded.ciphertext[0] ^= 1;
    let tampered = decoded.encode();
    assert_eq!(
        envelope
            .open(&tampered, &binding(TENANT, CredentialPurpose::Live, 1), &correlation())
            .await
            .expect_err("ciphertext tampering"),
        TokenSetOpenError::Integrity
    );
}

#[tokio::test]
async fn refuses_an_unknown_envelope_version() {
    let envelope = fixture();
    let mut sealed = envelope
        .seal(
            &plaintext(1),
            &binding(TENANT, CredentialPurpose::Live, 1),
            &correlation(),
        )
        .await
        .expect("seal");
    sealed[0] = 99;
    assert_eq!(
        envelope
            .open(&sealed, &binding(TENANT, CredentialPurpose::Live, 1), &correlation())
            .await
            .expect_err("version"),
        TokenSetOpenError::Malformed
    );
}
