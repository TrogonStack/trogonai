use std::time::Duration;

use buffa::{Message as _, MessageField};
use nkeys::XKey;
use trogon_sealing::{
    DataKey, DataKeyRef, Generation, KekRef, NamingKey, OpenLease, SealLease, SeriesId, ShareWrap, ShareWraps,
    StoreName, StreamName, TenantId, WrappedDek, WrappingAlgorithm,
};
use trogonai_proto::key_custody::v1alpha1::KeyRef as WireKeyRef;
use trogonai_proto::sealing::v1::sealing_lease_reply;
use trogonai_proto::sealing::v1::session_lease_request;
use trogonai_proto::sealing::v1::{
    DataKeyRef as WireDataKeyRef, DataKeySeriesId, DekWrap, SealSessionLeaseRequest, SealingLeaseRefusal,
    SealingLeaseReply, SessionLeaseGrant, SessionLeaseKey, SessionLeaseRequest as WireSessionLeaseRequest,
};

use super::{
    MAX_REQUEST_BYTES, SESSION_EVENTS, SESSION_SEAL_UNITS, STREAM_CUTOVER_SEQUENCE, SessionLeaseOperation,
    SessionLeaseWire, SessionLeaseWireError, encode_refusal,
};
use crate::RequesterXkey;

fn tenant() -> TenantId {
    TenantId::new("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567ABCDEFGHIJKLMNOPQRSTUVWX").unwrap()
}

fn series() -> SeriesId {
    SeriesId::new(tenant(), StoreName::Stream(StreamName::new(SESSION_EVENTS).unwrap()))
}

fn other_series() -> SeriesId {
    SeriesId::new(tenant(), StoreName::Stream(StreamName::new("OTHER_EVENTS").unwrap()))
}

fn wire() -> SessionLeaseWire {
    SessionLeaseWire::new().unwrap()
}

fn requester() -> (XKey, RequesterXkey) {
    let key = XKey::new();
    let public = RequesterXkey::parse(&key.public_key()).unwrap();
    (key, public)
}

fn wrap(kek: &str, bytes: &[u8]) -> DekWrap {
    DekWrap {
        kek_ref: MessageField::some(WireKeyRef { value: kek.to_owned() }),
        wrapping_algorithm: WrappingAlgorithm::EnvelopeWrappingV1.to_wire(),
        wrapped_dek: bytes.to_vec(),
    }
}

fn seal_request(series: &SeriesId, requester: &RequesterXkey, units: u32) -> Vec<u8> {
    WireSessionLeaseRequest {
        requester_xkey: requester.as_str().to_owned(),
        operation: Some(session_lease_request::Operation::Seal(Box::new(
            SealSessionLeaseRequest {
                series_id: MessageField::some(DataKeySeriesId {
                    value: series.to_string(),
                }),
                requested_units: units,
            },
        ))),
    }
    .encode_to_vec()
}

fn open_request(series: &SeriesId, requester: &RequesterXkey, wraps: Vec<DekWrap>) -> Vec<u8> {
    WireSessionLeaseRequest {
        requester_xkey: requester.as_str().to_owned(),
        operation: Some(session_lease_request::Operation::Open(Box::new(SessionLeaseKey {
            key_ref: MessageField::some(WireDataKeyRef {
                series_id: MessageField::some(DataKeySeriesId {
                    value: series.to_string(),
                }),
                generation: 3,
            }),
            wrapped_deks: wraps,
        }))),
    }
    .encode_to_vec()
}

fn share_wraps() -> ShareWraps {
    ShareWraps::new(vec![
        ShareWrap::new(
            KekRef::new("platform-key").unwrap(),
            WrappingAlgorithm::EnvelopeWrappingV1,
            WrappedDek::new(vec![1, 2, 3]).unwrap(),
        ),
        ShareWrap::new(
            KekRef::new("customer-key").unwrap(),
            WrappingAlgorithm::EnvelopeWrappingV1,
            WrappedDek::new(vec![4, 5, 6]).unwrap(),
        ),
    ])
    .unwrap()
}

fn data_key(series: &SeriesId) -> DataKey {
    DataKey::new(DataKeyRef::new(series.clone(), Generation::new(3).unwrap()), [7u8; 32])
}

fn naming_key() -> NamingKey {
    NamingKey::new([8u8; 32])
}

#[test]
fn decodes_a_one_unit_seal_request_for_the_trusted_series() {
    let (_, requester) = requester();
    let trusted = series();
    let decoded = wire()
        .decode_request(&seal_request(&trusted, &requester, SESSION_SEAL_UNITS), &trusted)
        .unwrap();
    assert_eq!(decoded.requester_xkey(), &requester);
    assert_eq!(decoded.operation(), &SessionLeaseOperation::Seal);
}

#[test]
fn decodes_an_open_request_with_ordered_wraps() {
    let (_, requester) = requester();
    let trusted = series();
    let decoded = wire()
        .decode_request(
            &open_request(
                &trusted,
                &requester,
                vec![wrap("platform-key", &[1, 2, 3]), wrap("customer-key", &[4, 5, 6])],
            ),
            &trusted,
        )
        .unwrap();
    match decoded.operation() {
        SessionLeaseOperation::Open { key_ref, wraps } => {
            assert_eq!(key_ref.series_id(), &trusted);
            assert_eq!(key_ref.generation().get(), 3);
            assert_eq!(wraps.as_slice().len(), 2);
            assert_eq!(wraps.as_slice()[0].kek_ref().as_str(), "platform-key");
            assert_eq!(wraps.as_slice()[1].kek_ref().as_str(), "customer-key");
        }
        SessionLeaseOperation::Seal => panic!("expected open"),
    }
}

#[test]
fn rejects_a_series_that_does_not_match_the_trusted_parameter() {
    let (_, requester) = requester();
    let err = wire()
        .decode_request(
            &seal_request(&other_series(), &requester, SESSION_SEAL_UNITS),
            &series(),
        )
        .unwrap_err();
    assert!(matches!(err, SessionLeaseWireError::Series));
}

#[test]
fn rejects_seal_units_other_than_one() {
    let (_, requester) = requester();
    let trusted = series();
    let err = wire()
        .decode_request(&seal_request(&trusted, &requester, 2), &trusted)
        .unwrap_err();
    assert!(matches!(err, SessionLeaseWireError::Units));
}

#[test]
fn rejects_an_invalid_requester_curve_checksum() {
    let trusted = series();
    let bad = WireSessionLeaseRequest {
        requester_xkey: "XAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_owned(),
        operation: Some(session_lease_request::Operation::Seal(Box::new(
            SealSessionLeaseRequest {
                series_id: MessageField::some(DataKeySeriesId {
                    value: trusted.to_string(),
                }),
                requested_units: 1,
            },
        ))),
    }
    .encode_to_vec();
    let err = wire().decode_request(&bad, &trusted).unwrap_err();
    assert!(matches!(err, SessionLeaseWireError::RequesterXkey));
}

#[test]
fn rejects_duplicate_singular_fields_before_decode() {
    let (_, requester) = requester();
    let trusted = series();
    let mut bytes = seal_request(&trusted, &requester, 1);
    // Append a second requester_xkey field (field 1, length-delimited).
    let key = requester.as_str().as_bytes();
    bytes.push(0x0a);
    bytes.push(key.len() as u8);
    bytes.extend_from_slice(key);
    let err = wire().decode_request(&bytes, &trusted).unwrap_err();
    assert!(matches!(err, SessionLeaseWireError::Preflight(_)));
}

#[test]
fn rejects_oversized_requests_before_preflight() {
    let trusted = series();
    let bytes = vec![0u8; MAX_REQUEST_BYTES + 1];
    let err = wire().decode_request(&bytes, &trusted).unwrap_err();
    assert!(matches!(err, SessionLeaseWireError::RequestTooLarge));
}

#[test]
fn rejects_duplicate_kek_references_on_open() {
    let (_, requester) = requester();
    let trusted = series();
    let err = wire()
        .decode_request(
            &open_request(
                &trusted,
                &requester,
                vec![wrap("same-key", &[1]), wrap("same-key", &[2])],
            ),
            &trusted,
        )
        .unwrap_err();
    assert!(matches!(err, SessionLeaseWireError::Wraps));
}

#[test]
fn encodes_a_seal_reply_that_only_the_requester_opens() {
    let service = XKey::new();
    let (requester_private, requester) = requester();
    let trusted = series();
    let lease = SealLease::new(data_key(&trusted), naming_key(), share_wraps());
    let reply = wire()
        .encode_seal_reply(&service, &requester, &lease, Duration::from_secs(60), 13)
        .unwrap();
    let decoded = SealingLeaseReply::decode_from_slice(&reply).unwrap();
    let sealing_lease_reply::Outcome::XkeySealedGrant(box_bytes) = decoded.outcome.unwrap() else {
        panic!("expected sealed grant");
    };
    assert!(box_bytes.starts_with(b"xkv1"));
    let sender = XKey::from_public_key(&service.public_key()).unwrap();
    let plaintext = requester_private.open(&box_bytes, &sender).unwrap();
    let grant = SessionLeaseGrant::decode_from_slice(&plaintext).unwrap();
    assert_eq!(grant.stream_cutover_sequence, STREAM_CUTOVER_SEQUENCE);
    assert_eq!(grant.issuer_invalidation_revision, 13);
    assert_eq!(grant.data_key, [7u8; 32]);
    assert!(XKey::new().open(&box_bytes, &sender).is_err());
}

#[test]
fn encodes_an_open_reply_with_cutover_zero() {
    let service = XKey::new();
    let (requester_private, requester) = requester();
    let trusted = series();
    let lease = OpenLease::new(data_key(&trusted), share_wraps());
    let reply = wire()
        .encode_open_reply(&service, &requester, &lease, Duration::from_secs(54), 1)
        .unwrap();
    let decoded = SealingLeaseReply::decode_from_slice(&reply).unwrap();
    let sealing_lease_reply::Outcome::XkeySealedGrant(box_bytes) = decoded.outcome.unwrap() else {
        panic!("expected sealed grant");
    };
    let sender = XKey::from_public_key(&service.public_key()).unwrap();
    let plaintext = requester_private.open(&box_bytes, &sender).unwrap();
    let grant = SessionLeaseGrant::decode_from_slice(&plaintext).unwrap();
    assert_eq!(grant.stream_cutover_sequence, 0);
    assert!(matches!(
        grant.operation,
        Some(trogonai_proto::sealing::v1::session_lease_grant::Operation::Open(_))
    ));
}

#[test]
fn rejects_lifetimes_outside_the_bounded_window() {
    let service = XKey::new();
    let (_, requester) = requester();
    let trusted = series();
    let lease = SealLease::new(data_key(&trusted), naming_key(), share_wraps());
    let err = wire()
        .encode_seal_reply(&service, &requester, &lease, Duration::from_secs(53), 1)
        .unwrap_err();
    assert!(matches!(err, SessionLeaseWireError::Lifetime));
    let err = wire()
        .encode_seal_reply(&service, &requester, &lease, Duration::from_secs(61), 1)
        .unwrap_err();
    assert!(matches!(err, SessionLeaseWireError::Lifetime));
}

#[test]
fn encodes_a_safe_refusal_without_key_material() {
    let bytes = encode_refusal(SealingLeaseRefusal::NotGranted).unwrap();
    let reply = SealingLeaseReply::decode_from_slice(&bytes).unwrap();
    match reply.outcome.unwrap() {
        sealing_lease_reply::Outcome::Refusal(failure) => {
            assert_eq!(failure.reason, SealingLeaseRefusal::NotGranted);
        }
        sealing_lease_reply::Outcome::XkeySealedGrant(_) => panic!("refusal must not seal a grant"),
    }
    assert!(matches!(
        encode_refusal(SealingLeaseRefusal::Unspecified).unwrap_err(),
        SessionLeaseWireError::Refusal
    ));
}
