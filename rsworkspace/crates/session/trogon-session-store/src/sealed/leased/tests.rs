#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::convert::Infallible;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};

use nkeys::{KeyPair, KeyPairType};
use trogon_decider_runtime::EventId;
use trogon_key_management::{KeyPurpose, KeyRef, TenantId, test_support::InMemoryKeyManagement};
use trogon_nats::NatsToken;
use trogon_sealing::{
    DataKeyRef, Generation, KekRef, LeaseForOpen, LeaseForSeal, OpenLease, SealLease, SealingAlgorithm, SealingKeySet,
    SealingKeySource, SealingUnits, SeriesId, Share, ShareWrap, ShareWraps, StreamName, WrappedDek, WrappingAlgorithm,
    derive_keys,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{LeasedSessionFactCodec, LeasedSessionFactCodecError};
use crate::SessionFactCodec;
use crate::SessionKey;
use crate::sealed::{
    KeyManagementSealing, MAX_SEALED_SESSION_FACT_BYTES, MAX_SESSION_FACT_PLAINTEXT_BYTES, SealedSessionFactCodec,
    SessionDataKeyRef, SessionFactContext, SessionKeyWrap, SessionSealingKeySet, SessionSealingKeySource,
};

const STREAM: &str = "SESSION_EVENTS";
const NAMESPACE: &str = "sessions-native";
const SESSION: &str = "session-1";
const EVENT_TYPE: &str = "trogonai.session.sessions.v1alpha1.SessionStarted";
const PLATFORM_KEY: &str = "platform-key";

fn tenant() -> String {
    let key = KeyPair::new_account();
    assert_eq!(key.key_pair_type(), KeyPairType::Account);
    key.public_key()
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

fn series_for(tenant: &str) -> SeriesId {
    SeriesId::new(tenant.parse().unwrap(), StreamName::new(STREAM).unwrap().into())
}

fn install_kms(tenant: &str) -> InMemoryKeyManagement {
    let kms = InMemoryKeyManagement::default();
    kms.install_key(
        KeyRef::new(PLATFORM_KEY).unwrap(),
        TenantId::new(tenant).unwrap(),
        KeyPurpose::new("sealing").unwrap(),
        Zeroizing::new([9; 32]),
    )
    .unwrap();
    kms
}

#[derive(Clone)]
struct SharedKeys(SealingKeySet);

impl SealingKeySource for SharedKeys {
    type Error = Infallible;

    async fn current_key(&self, series: &SeriesId, units: SealingUnits) -> Result<SealingKeySet, Self::Error> {
        assert_eq!(series, self.0.series());
        assert_eq!(units.get(), 1);
        Ok(self.0.clone())
    }

    async fn stored_key(&self, key_ref: &DataKeyRef, _wraps: &ShareWraps) -> Result<SealingKeySet, Self::Error> {
        assert_eq!(key_ref.series_id(), self.0.series());
        Ok(self.0.clone())
    }
}

#[derive(Clone)]
struct SessionKeys(SessionSealingKeySet);

impl SessionSealingKeySource for SessionKeys {
    type Error = Infallible;

    async fn current_key(&self, _context: &SessionFactContext) -> Result<SessionSealingKeySet, Self::Error> {
        Ok(self.0.clone())
    }

    async fn stored_key(
        &self,
        _context: &SessionFactContext,
        _key_ref: &SessionDataKeyRef,
        _wraps: &[SessionKeyWrap],
    ) -> Result<SessionSealingKeySet, Self::Error> {
        Ok(self.0.clone())
    }
}

fn leased_codec(
    tenant: &str,
    kms: InMemoryKeyManagement,
) -> LeasedSessionFactCodec<trogon_sealing::KeyManagementSealing<SharedKeys, InMemoryKeyManagement>> {
    let keys = SealingKeySet::new(
        series_for(tenant),
        Generation::new(1).unwrap(),
        vec![KeyRef::new(PLATFORM_KEY).unwrap()],
    )
    .unwrap();
    LeasedSessionFactCodec::new(
        trogon_sealing::KeyManagementSealing::new(SharedKeys(keys), kms),
        tenant,
        STREAM,
    )
    .unwrap()
}

fn sealed_codec(
    tenant: &str,
    kms: InMemoryKeyManagement,
) -> SealedSessionFactCodec<KeyManagementSealing<SessionKeys, InMemoryKeyManagement>> {
    let keys = SessionSealingKeySet::new(
        format!("{tenant}.{STREAM}"),
        NonZeroU32::new(1).unwrap(),
        vec![KeyRef::new(PLATFORM_KEY).unwrap()],
    )
    .unwrap();
    SealedSessionFactCodec::new(KeyManagementSealing::new(SessionKeys(keys), kms), tenant, STREAM).unwrap()
}

#[derive(Debug, thiserror::Error)]
#[error("lease unavailable")]
struct LeaseUnavailableError;

#[derive(Clone)]
struct RecordingAuthority {
    series: SeriesId,
    share: [u8; 32],
    wraps: ShareWraps,
    reserved: Arc<Mutex<Option<SealingUnits>>>,
    fail: bool,
    wrong_series: bool,
}

impl RecordingAuthority {
    fn new(tenant: &str) -> Self {
        let series = series_for(tenant);
        let wraps = ShareWraps::new(vec![ShareWrap::new(
            KekRef::new(PLATFORM_KEY).unwrap(),
            WrappingAlgorithm::EnvelopeWrappingV1,
            WrappedDek::new(vec![1, 2, 3]).unwrap(),
        )])
        .unwrap();
        Self {
            series,
            share: [7; 32],
            wraps,
            reserved: Arc::new(Mutex::new(None)),
            fail: false,
            wrong_series: false,
        }
    }

    fn keys_for(&self, series: &SeriesId) -> (trogon_sealing::DataKey, trogon_sealing::NamingKey) {
        derive_keys(
            &[Share::new(self.share)],
            SealingAlgorithm::Aes256GcmHkdfSha256,
            series,
            Generation::new(1).unwrap(),
        )
        .unwrap()
    }
}

impl LeaseForSeal for RecordingAuthority {
    type Error = LeaseUnavailableError;

    async fn lease_for_seal(&self, series: &SeriesId, units: SealingUnits) -> Result<SealLease, Self::Error> {
        *self.reserved.lock().unwrap() = Some(units);
        if self.fail {
            return Err(LeaseUnavailableError);
        }
        let series = if self.wrong_series {
            SeriesId::new(
                self.series.tenant().clone(),
                StreamName::new("OTHER_EVENTS").unwrap().into(),
            )
        } else if series != &self.series {
            return Err(LeaseUnavailableError);
        } else {
            series.clone()
        };
        let (data_key, naming_key) = self.keys_for(&series);
        Ok(SealLease::new(data_key, naming_key, self.wraps.clone()))
    }
}

impl LeaseForOpen for RecordingAuthority {
    type Error = LeaseUnavailableError;

    async fn lease_for_open(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> Result<OpenLease, Self::Error> {
        if self.fail {
            return Err(LeaseUnavailableError);
        }
        if key_ref.series_id() != &self.series || wraps != &self.wraps {
            return Err(LeaseUnavailableError);
        }
        let (data_key, _) = self.keys_for(&self.series);
        Ok(OpenLease::new(data_key, wraps.clone()))
    }
}

#[test]
fn round_trip_preserves_the_exact_original_bytes() {
    let tenant = tenant();
    let codec = leased_codec(&tenant, install_kms(&tenant));
    let plaintext = original();
    let envelope = futures::executor::block_on(codec.seal(&key(), event_id(), EVENT_TYPE, &plaintext)).unwrap();

    assert_ne!(envelope, plaintext);
    assert!(!envelope.windows(plaintext.len()).any(|window| window == plaintext));
    let opened = futures::executor::block_on(codec.open(&key(), event_id(), EVENT_TYPE, &envelope)).unwrap();
    assert_eq!(opened, plaintext);
}

#[test]
fn wire_bytes_open_across_sealed_and_leased_codecs_with_shared_kms_material() {
    let tenant = tenant();
    let leased = leased_codec(&tenant, install_kms(&tenant));
    let sealed = sealed_codec(&tenant, install_kms(&tenant));
    let plaintext = original();

    let from_leased = futures::executor::block_on(leased.seal(&key(), event_id(), EVENT_TYPE, &plaintext)).unwrap();
    let opened_by_sealed =
        futures::executor::block_on(sealed.open(&key(), event_id(), EVENT_TYPE, &from_leased)).unwrap();
    assert_eq!(opened_by_sealed, plaintext);

    let from_sealed = futures::executor::block_on(sealed.seal(&key(), event_id(), EVENT_TYPE, &plaintext)).unwrap();
    let opened_by_leased =
        futures::executor::block_on(leased.open(&key(), event_id(), EVENT_TYPE, &from_sealed)).unwrap();
    assert_eq!(opened_by_leased, plaintext);
}

#[test]
fn open_refuses_cross_scope_and_malformed_envelopes() {
    let tenant = tenant();
    let codec = leased_codec(&tenant, install_kms(&tenant));
    let envelope = futures::executor::block_on(codec.seal(&key(), event_id(), EVENT_TYPE, &original())).unwrap();

    let other_namespace = SessionKey::new(NatsToken::new("other-namespace").unwrap(), SESSION).unwrap();
    assert!(matches!(
        futures::executor::block_on(codec.open(&other_namespace, event_id(), EVENT_TYPE, &envelope)),
        Err(LeasedSessionFactCodecError::Authentication)
    ));

    let other_id = EventId::new(Uuid::from_bytes([0x24; 16]));
    assert!(matches!(
        futures::executor::block_on(codec.open(&key(), other_id, EVENT_TYPE, &envelope)),
        Err(LeasedSessionFactCodecError::Authentication)
    ));
    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            event_id(),
            "trogonai.session.sessions.v1alpha1.SessionClosed",
            &envelope,
        )),
        Err(LeasedSessionFactCodecError::Authentication)
    ));

    let other_stream = LeasedSessionFactCodec::new(
        trogon_sealing::KeyManagementSealing::new(
            SharedKeys(
                SealingKeySet::new(
                    SeriesId::new(tenant.parse().unwrap(), StreamName::new("OTHER_EVENTS").unwrap().into()),
                    Generation::new(1).unwrap(),
                    vec![KeyRef::new(PLATFORM_KEY).unwrap()],
                )
                .unwrap(),
            ),
            install_kms(&tenant),
        ),
        tenant.clone(),
        "OTHER_EVENTS",
    )
    .unwrap();
    assert!(matches!(
        futures::executor::block_on(other_stream.open(&key(), event_id(), EVENT_TYPE, &envelope)),
        Err(LeasedSessionFactCodecError::ContextMismatch)
    ));

    let other_account_tenant = self::tenant();
    let other_account = leased_codec(&other_account_tenant, install_kms(&other_account_tenant));
    assert!(matches!(
        futures::executor::block_on(other_account.open(&key(), event_id(), EVENT_TYPE, &envelope)),
        Err(LeasedSessionFactCodecError::ContextMismatch)
    ));

    assert!(matches!(
        futures::executor::block_on(codec.open(&key(), event_id(), EVENT_TYPE, &[])),
        Err(LeasedSessionFactCodecError::MalformedEnvelope)
    ));
    assert!(matches!(
        futures::executor::block_on(codec.open(&key(), event_id(), EVENT_TYPE, &envelope[..envelope.len() - 1])),
        Err(LeasedSessionFactCodecError::MalformedEnvelope)
    ));
}

#[test]
fn oversized_inputs_and_unavailable_leases_fail_closed() {
    let tenant = tenant();
    let codec = leased_codec(&tenant, install_kms(&tenant));
    assert!(matches!(
        futures::executor::block_on(codec.seal(
            &key(),
            event_id(),
            EVENT_TYPE,
            &vec![0; MAX_SESSION_FACT_PLAINTEXT_BYTES + 1],
        )),
        Err(LeasedSessionFactCodecError::TooLarge)
    ));
    assert!(matches!(
        futures::executor::block_on(codec.open(
            &key(),
            event_id(),
            EVENT_TYPE,
            &vec![0; MAX_SEALED_SESSION_FACT_BYTES + 1],
        )),
        Err(LeasedSessionFactCodecError::TooLarge)
    ));

    let unavailable = LeasedSessionFactCodec::new(
        RecordingAuthority {
            fail: true,
            ..RecordingAuthority::new(&tenant)
        },
        tenant,
        STREAM,
    )
    .unwrap();
    assert!(matches!(
        futures::executor::block_on(unavailable.seal(&key(), event_id(), EVENT_TYPE, &original())),
        Err(LeasedSessionFactCodecError::Authority(LeaseUnavailableError))
    ));
}

#[test]
fn seal_reserves_units_and_rejects_a_lease_for_the_wrong_series() {
    let tenant = tenant();
    let authority = RecordingAuthority::new(&tenant);
    let reserved = authority.reserved.clone();
    let codec = LeasedSessionFactCodec::new(authority, tenant.clone(), STREAM).unwrap();
    let envelope = futures::executor::block_on(codec.seal(&key(), event_id(), EVENT_TYPE, &original())).unwrap();
    assert_eq!(reserved.lock().unwrap().map(SealingUnits::get), Some(1));
    let opened = futures::executor::block_on(codec.open(&key(), event_id(), EVENT_TYPE, &envelope)).unwrap();
    assert_eq!(opened, original());

    let wrong = LeasedSessionFactCodec::new(
        RecordingAuthority {
            wrong_series: true,
            ..RecordingAuthority::new(&tenant)
        },
        tenant,
        STREAM,
    )
    .unwrap();
    assert!(matches!(
        futures::executor::block_on(wrong.seal(&key(), event_id(), EVENT_TYPE, &original())),
        Err(LeasedSessionFactCodecError::InvalidLease)
    ));
}

#[test]
fn construction_rejects_untrusted_tenant_or_stream() {
    let authority = RecordingAuthority::new(&tenant());
    assert!(LeasedSessionFactCodec::new(authority.clone(), "not-an-account", STREAM).is_err());
    assert!(LeasedSessionFactCodec::new(authority.clone(), "A".repeat(55) + "B", STREAM).is_err());
    assert!(LeasedSessionFactCodec::new(authority.clone(), tenant(), "s".repeat(129)).is_err());
    assert!(LeasedSessionFactCodec::new(authority, tenant(), "bad.stream").is_err());
}

#[test]
fn refused_wraps_never_produce_unreadable_session_facts() {
    let tenant = tenant();
    let mut authority = RecordingAuthority::new(&tenant);
    let wrap = authority.wraps.as_slice()[0].clone();
    for wraps in [
        vec![wrap.clone(), wrap],
        vec![ShareWrap::new(
            KekRef::new(PLATFORM_KEY).unwrap(),
            WrappingAlgorithm::EnvelopeWrappingV1,
            WrappedDek::new(vec![1; super::MAX_WRAPPED_DEK_BYTES + 1]).unwrap(),
        )],
    ] {
        authority.wraps = ShareWraps::new(wraps).unwrap();
        let codec = LeasedSessionFactCodec::new(authority.clone(), &tenant, STREAM).unwrap();
        assert!(matches!(
            futures::executor::block_on(codec.seal(&key(), event_id(), EVENT_TYPE, &original())),
            Err(LeasedSessionFactCodecError::InvalidLease)
        ));
    }
}
