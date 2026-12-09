#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::convert::Infallible;
use std::num::NonZeroU32;

use nkeys::{KeyPair, KeyPairType};
use prost::Message as _;
use trogon_decider_runtime::EventId;
use trogon_key_management::{KeyPurpose, KeyRef, TenantId, test_support::InMemoryKeyManagement};
use trogon_nats::NatsToken;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::envelope::{AadLayout, SealedContent, SealingAlgorithm, WrappingAlgorithm};
use super::*;
use crate::SessionFactCodec;

const STREAM: &str = "SESSION_EVENTS";
const NAMESPACE: &str = "sessions-native";
const SESSION: &str = "session-1";

#[derive(Debug, thiserror::Error)]
#[error("authority unavailable")]
struct AuthorityUnavailableError;

#[derive(Clone)]
struct TestAuthority {
    data_key: [u8; 32],
    wraps: Vec<SessionKeyWrap>,
    fail: bool,
    series_override: Option<String>,
    open_generation: Option<NonZeroU32>,
    open_wraps: Option<Vec<SessionKeyWrap>>,
}

impl TestAuthority {
    fn new() -> Self {
        Self {
            data_key: [7; 32],
            wraps: vec![SessionKeyWrap::new("platform-key", vec![1, 2, 3]).unwrap()],
            fail: false,
            series_override: None,
            open_generation: None,
            open_wraps: None,
        }
    }

    fn lease(&self, context: &SessionFactContext) -> Result<SessionSealingLease, AuthorityUnavailableError> {
        if self.fail {
            return Err(AuthorityUnavailableError);
        }
        let series = self.series_override.clone().unwrap_or_else(|| context.series());
        let key_ref = SessionDataKeyRef::new(series, NonZeroU32::new(1).unwrap()).unwrap();
        SessionSealingLease::new(key_ref, Zeroizing::new(self.data_key), self.wraps.clone())
            .map_err(|_| AuthorityUnavailableError)
    }
}

impl SessionSealingAuthority for TestAuthority {
    type Error = AuthorityUnavailableError;

    async fn seal_lease(&self, context: &SessionFactContext) -> Result<SessionSealingLease, Self::Error> {
        self.lease(context)
    }

    async fn open_lease(
        &self,
        context: &SessionFactContext,
        _key_ref: &SessionDataKeyRef,
        _wraps: &[SessionKeyWrap],
    ) -> Result<SessionSealingLease, Self::Error> {
        if self.fail {
            return Err(AuthorityUnavailableError);
        }
        let mut lease = self.lease(context)?;
        if let Some(generation) = self.open_generation {
            lease = SessionSealingLease::new(
                SessionDataKeyRef::new(context.series(), generation).unwrap(),
                Zeroizing::new(self.data_key),
                self.wraps.clone(),
            )
            .unwrap();
        }
        if let Some(wraps) = &self.open_wraps {
            lease = SessionSealingLease::new(lease.key_ref().clone(), Zeroizing::new(self.data_key), wraps.clone())
                .unwrap();
        }
        Ok(lease)
    }
}

fn tenant() -> String {
    let key = KeyPair::new_account();
    assert_eq!(key.key_pair_type(), KeyPairType::Account);
    key.public_key()
}

fn codec(tenant: &str) -> SealedSessionFactCodec<TestAuthority> {
    SealedSessionFactCodec::new(TestAuthority::new(), tenant, STREAM).unwrap()
}

fn key() -> SessionKey {
    SessionKey::new(NatsToken::new(NAMESPACE).unwrap(), SESSION).unwrap()
}

fn event_id() -> EventId {
    EventId::new(Uuid::from_bytes([0x42; 16]))
}

fn original() -> Vec<u8> {
    vec![0, 1, 2, 3, 0, 255, 254, 128, 42, 0, 1, 2, 3]
}

fn sealed(codec: &SealedSessionFactCodec<TestAuthority>) -> Vec<u8> {
    futures::executor::block_on(codec.seal(
        &key(),
        event_id(),
        "trogonai.session.sessions.v1alpha1.SessionStarted",
        &original(),
    ))
    .unwrap()
}

#[test]
fn round_trip_preserves_the_exact_original_bytes() {
    let codec = codec(&tenant());
    let plaintext = original();
    let envelope = sealed(&codec);

    assert_ne!(envelope, plaintext);
    assert!(!envelope.windows(plaintext.len()).any(|window| window == plaintext));
    let opened = futures::executor::block_on(codec.open(
        &key(),
        event_id(),
        "trogonai.session.sessions.v1alpha1.SessionStarted",
        &envelope,
    ))
    .unwrap();
    assert_eq!(opened, plaintext);
}

#[test]
fn open_refuses_a_different_session_namespace_or_session_id() {
    let codec = codec(&tenant());
    let envelope = sealed(&codec);
    let other_namespace = SessionKey::new(NatsToken::new("other-namespace").unwrap(), SESSION).unwrap();
    let other_session = SessionKey::new(NatsToken::new(NAMESPACE).unwrap(), "session-2").unwrap();

    for key in [other_namespace, other_session] {
        assert!(matches!(
            futures::executor::block_on(codec.open(
                &key,
                event_id(),
                "trogonai.session.sessions.v1alpha1.SessionStarted",
                &envelope,
            )),
            Err(SealedSessionFactCodecError::Authentication)
        ));
    }
}

#[test]
fn open_refuses_a_different_event_id_or_concrete_type() {
    let codec = codec(&tenant());
    let envelope = sealed(&codec);
    let other_id = EventId::new(Uuid::from_bytes([0x24; 16]));

    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            other_id,
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &envelope,
        )),
        Err(SealedSessionFactCodecError::Authentication)
    ));
    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionClosed",
            &envelope,
        )),
        Err(SealedSessionFactCodecError::Authentication)
    ));
}

#[test]
fn open_refuses_a_different_tenant_or_stream() {
    let tenant = tenant();
    let envelope = sealed(&codec(&tenant));
    let other_tenant = SealedSessionFactCodec::new(TestAuthority::new(), tenant, "OTHER_EVENTS").unwrap();
    let other_account = codec(&self::tenant());

    assert!(matches!(
        futures::executor::block_on(other_tenant.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &envelope,
        )),
        Err(SealedSessionFactCodecError::ContextMismatch)
    ));
    assert!(matches!(
        futures::executor::block_on(other_account.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &envelope,
        )),
        Err(SealedSessionFactCodecError::ContextMismatch)
    ));
}

#[test]
fn open_refuses_malformed_and_unsupported_envelopes() {
    let codec = codec(&tenant());
    let envelope = sealed(&codec);

    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &[],
        )),
        Err(SealedSessionFactCodecError::MalformedEnvelope)
    ));
    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &envelope[..envelope.len() - 1],
        )),
        Err(SealedSessionFactCodecError::MalformedEnvelope)
    ));

    let mut wire = SealedContent::decode(envelope.as_slice()).unwrap();
    wire.algorithm = 99;
    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &wire.encode_to_vec(),
        )),
        Err(SealedSessionFactCodecError::UnsupportedFormat)
    ));

    let mut wire = SealedContent::decode(envelope.as_slice()).unwrap();
    wire.aad_descriptor.as_mut().unwrap().layout = 99;
    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &wire.encode_to_vec(),
        )),
        Err(SealedSessionFactCodecError::UnsupportedFormat)
    ));

    let mut wire = SealedContent::decode(envelope.as_slice()).unwrap();
    wire.wrapped_deks[0].wrapping_algorithm = 99;
    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &wire.encode_to_vec(),
        )),
        Err(SealedSessionFactCodecError::UnsupportedFormat)
    ));

    let mut wire = SealedContent::decode(envelope.as_slice()).unwrap();
    wire.key_ref.as_mut().unwrap().generation = 0;
    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &wire.encode_to_vec(),
        )),
        Err(SealedSessionFactCodecError::MalformedEnvelope)
    ));

    let mut wire = SealedContent::decode(envelope.as_slice()).unwrap();
    wire.nonce = vec![0; 11];
    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &wire.encode_to_vec(),
        )),
        Err(SealedSessionFactCodecError::MalformedEnvelope)
    ));

    let mut wire = SealedContent::decode(envelope.as_slice()).unwrap();
    wire.ciphertext = vec![0; 15];
    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &wire.encode_to_vec(),
        )),
        Err(SealedSessionFactCodecError::MalformedEnvelope)
    ));

    let mut wire = SealedContent::decode(envelope.as_slice()).unwrap();
    wire.wrapped_deks.clear();
    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &wire.encode_to_vec(),
        )),
        Err(SealedSessionFactCodecError::MalformedEnvelope)
    ));

    let mut wire = SealedContent::decode(envelope.as_slice()).unwrap();
    wire.wrapped_deks.push(wire.wrapped_deks[0].clone());
    wire.wrapped_deks.push(wire.wrapped_deks[0].clone());
    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &wire.encode_to_vec(),
        )),
        Err(SealedSessionFactCodecError::MalformedEnvelope)
    ));

    let mut wire = SealedContent::decode(envelope.as_slice()).unwrap();
    wire.ciphertext[0] ^= 1;
    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &wire.encode_to_vec(),
        )),
        Err(SealedSessionFactCodecError::Authentication)
    ));
}

#[test]
fn oversized_inputs_and_unavailable_authority_fail_closed() {
    let codec = codec(&tenant());
    let too_large = vec![0; MAX_SESSION_FACT_PLAINTEXT_BYTES + 1];
    assert!(matches!(
        futures::executor::block_on(codec.seal(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &too_large,
        )),
        Err(SealedSessionFactCodecError::TooLarge)
    ));
    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &vec![0; MAX_SEALED_SESSION_FACT_BYTES + 1],
        )),
        Err(SealedSessionFactCodecError::TooLarge)
    ));

    let unavailable = SealedSessionFactCodec::new(
        TestAuthority {
            fail: true,
            ..TestAuthority::new()
        },
        tenant(),
        STREAM,
    )
    .unwrap();
    assert!(matches!(
        futures::executor::block_on(unavailable.seal(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &original(),
        )),
        Err(SealedSessionFactCodecError::Authority(AuthorityUnavailableError))
    ));
}

#[test]
fn open_refuses_an_authority_lease_for_a_different_envelope() {
    let tenant = tenant();
    let codec = codec(&tenant);
    let envelope = sealed(&codec);
    let wrong_generation = SealedSessionFactCodec::new(
        TestAuthority {
            open_generation: Some(NonZeroU32::new(2).unwrap()),
            ..TestAuthority::new()
        },
        tenant.clone(),
        STREAM,
    )
    .unwrap();
    let wrong_wraps = SealedSessionFactCodec::new(
        TestAuthority {
            open_wraps: Some(vec![SessionKeyWrap::new("other-key", vec![9]).unwrap()]),
            ..TestAuthority::new()
        },
        tenant.clone(),
        STREAM,
    )
    .unwrap();

    for codec in [wrong_generation, wrong_wraps] {
        assert!(matches!(
            futures::executor::block_on(codec.open(
                &key(),
                event_id(),
                "trogonai.session.sessions.v1alpha1.SessionStarted",
                &envelope,
            )),
            Err(SealedSessionFactCodecError::ContextMismatch)
        ));
    }
}

#[derive(Clone)]
struct TestKeySource {
    current: SessionSealingKeySet,
    stored: SessionSealingKeySet,
}

impl SessionSealingKeySource for TestKeySource {
    type Error = Infallible;

    async fn current_key(&self, _context: &SessionFactContext) -> Result<SessionSealingKeySet, Self::Error> {
        Ok(self.current.clone())
    }

    async fn stored_key(
        &self,
        _context: &SessionFactContext,
        _key_ref: &SessionDataKeyRef,
        _wraps: &[SessionKeyWrap],
    ) -> Result<SessionSealingKeySet, Self::Error> {
        Ok(self.stored.clone())
    }
}

fn key_management_codec(
    tenant: &str,
    kms: InMemoryKeyManagement,
) -> SealedSessionFactCodec<KeyManagementSealing<TestKeySource, InMemoryKeyManagement>> {
    let key = KeyRef::new("platform-key").unwrap();
    let key_set = SessionSealingKeySet::new(
        format!("{tenant}.{STREAM}"),
        NonZeroU32::new(1).unwrap(),
        vec![key.clone()],
    )
    .unwrap();
    let source = TestKeySource {
        current: key_set.clone(),
        stored: key_set,
    };
    SealedSessionFactCodec::new(KeyManagementSealing::new(source, kms), tenant, STREAM).unwrap()
}

#[test]
fn key_management_adapter_seals_and_opens_with_real_wrapping() {
    let tenant = tenant();
    let kms = InMemoryKeyManagement::default();
    kms.install_key(
        KeyRef::new("platform-key").unwrap(),
        TenantId::new(tenant.clone()).unwrap(),
        KeyPurpose::new("sealing").unwrap(),
        Zeroizing::new([9; 32]),
    )
    .unwrap();
    let codec = key_management_codec(&tenant, kms);
    let plaintext = original();
    let envelope = futures::executor::block_on(codec.seal(
        &key(),
        event_id(),
        "trogonai.session.sessions.v1alpha1.SessionStarted",
        &plaintext,
    ))
    .unwrap();
    let opened = futures::executor::block_on(codec.open(
        &key(),
        event_id(),
        "trogonai.session.sessions.v1alpha1.SessionStarted",
        &envelope,
    ))
    .unwrap();
    assert_eq!(opened, plaintext);
}

#[test]
fn key_management_adapter_refuses_an_unusable_wrapping_key() {
    let tenant = tenant();
    let kms = InMemoryKeyManagement::default();
    kms.install_key(
        KeyRef::new("platform-key").unwrap(),
        TenantId::new(tenant.clone()).unwrap(),
        KeyPurpose::new("sealing").unwrap(),
        Zeroizing::new([9; 32]),
    )
    .unwrap();
    kms.set_admission(trogon_key_management::test_support::TestAdmission::Paused)
        .unwrap();
    let codec = key_management_codec(&tenant, kms);

    assert!(matches!(
        futures::executor::block_on(codec.seal(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &original(),
        )),
        Err(SealedSessionFactCodecError::Authority(
            KeyManagementSealingError::Wrapping(_)
        ))
    ));
}

#[test]
fn key_management_adapter_refuses_a_stored_key_that_does_not_match_the_envelope() {
    let tenant = tenant();
    let kms = InMemoryKeyManagement::default();
    kms.install_key(
        KeyRef::new("platform-key").unwrap(),
        TenantId::new(tenant.clone()).unwrap(),
        KeyPurpose::new("sealing").unwrap(),
        Zeroizing::new([9; 32]),
    )
    .unwrap();
    let codec = key_management_codec(&tenant, kms);
    let envelope = futures::executor::block_on(codec.seal(
        &key(),
        event_id(),
        "trogonai.session.sessions.v1alpha1.SessionStarted",
        &original(),
    ))
    .unwrap();

    let wrong_set = SessionSealingKeySet::new(
        format!("{tenant}.{STREAM}"),
        NonZeroU32::new(2).unwrap(),
        vec![KeyRef::new("platform-key").unwrap()],
    )
    .unwrap();
    let source = TestKeySource {
        current: wrong_set.clone(),
        stored: wrong_set,
    };
    let kms = InMemoryKeyManagement::default();
    kms.install_key(
        KeyRef::new("platform-key").unwrap(),
        TenantId::new(tenant.clone()).unwrap(),
        KeyPurpose::new("sealing").unwrap(),
        Zeroizing::new([9; 32]),
    )
    .unwrap();
    let codec = SealedSessionFactCodec::new(KeyManagementSealing::new(source, kms), tenant, STREAM).unwrap();

    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            &envelope,
        )),
        Err(SealedSessionFactCodecError::Authority(
            KeyManagementSealingError::InvalidSelection
        ))
    ));
}

#[test]
fn sealing_value_objects_reject_invalid_inputs() {
    assert!(SealedSessionFactCodec::new(TestAuthority::new(), "not-an-account", STREAM).is_err());
    assert!(SealedSessionFactCodec::new(TestAuthority::new(), tenant(), "bad.stream").is_err());
    assert!(SessionDataKeyRef::new("", NonZeroU32::new(1).unwrap()).is_err());
    assert!(SessionKeyWrap::new("", vec![1]).is_err());
    assert!(SessionKeyWrap::new("key", vec![]).is_err());
    assert!(SessionSealingKeySet::new("series", NonZeroU32::new(1).unwrap(), vec![]).is_err());
    let key = KeyRef::new("same").unwrap();
    assert!(SessionSealingKeySet::new("series", NonZeroU32::new(1).unwrap(), vec![key.clone(), key],).is_err());
    assert_eq!(AadLayout::StreamEvent as i32, 1);
    assert_eq!(SealingAlgorithm::Aes256GcmHkdfSha256 as i32, 1);
    assert_eq!(WrappingAlgorithm::EnvelopeWrappingV1 as i32, 1);
}

#[test]
fn key_derivation_matches_the_reviewed_sealing_vector() {
    let shares = [Zeroizing::new([0x11; 32]), Zeroizing::new([0x22; 32])];
    let data_key = super::key_management::derive_data_key(
        &shares,
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567ABCDEFGHIJKLMNOPQRSTUVWX.KV_creds",
        NonZeroU32::new(3).unwrap(),
    )
    .unwrap();

    assert_eq!(
        hex::encode(data_key.as_slice()),
        "74d65f461f36f391bd9102e818a24f01b74542c6a11f9cce1f1727783bcd7ece"
    );
}
