//! Schema-only markers still expose generated codecs whose compatibility must
//! not depend on whether their current schema declares any payload fields.

use std::fmt::Debug;

use buffa::{DecodeError, Message};
use serde_json::json;

use crate::test_support::{assert_json_codec, assert_malformed, assert_wire_codec};
use crate::trogonai::decider::v1 as decider;

const FUTURE_WIRE: &[u8] = b"\x08\x96\x01\x11\x08\x07\x06\x05\x04\x03\x02\x01\x1a\x03a\xffb\x25\x04\x03\x02\x01";

fn assert_fieldless_wire_contract<M>()
where
    M: Message + Debug + PartialEq,
{
    let empty = M::decode_from_slice(b"").expect("empty marker");
    assert_wire_codec(FUTURE_WIRE, &empty);
    let decoded = M::decode_from_slice(FUTURE_WIRE).expect("future fields");
    assert!(decoded.try_encode_to_vec().expect("canonical marker wire").is_empty());

    assert_malformed::<M>(b"\x00", DecodeError::InvalidFieldNumber);
    assert_malformed::<M>(b"\x0f", DecodeError::InvalidWireType(7));
    assert_malformed::<M>(b"\x08\x80", DecodeError::UnexpectedEof);
    assert_malformed::<M>(b"\x1a\x02x", DecodeError::UnexpectedEof);
    assert_malformed::<M>(b"\x11\x01", DecodeError::UnexpectedEof);
    assert_malformed::<M>(b"\x25\x01", DecodeError::UnexpectedEof);
}

macro_rules! fault_codec {
    ($name:ident, $owned:ident) => {
        #[test]
        fn $name() {
            assert_fieldless_wire_contract::<decider::$owned>();
            assert_json_codec::<decider::$owned>(json!({}));
            let future: decider::$owned = serde_json::from_value(json!({"futureField": "data"}))
                .expect("unknown JSON field");
            assert_eq!(format!("{future:?}"), stringify!($owned));
            assert_eq!(serde_json::to_value(future).expect("canonical JSON"), json!({}));
        }
    };
}

fault_codec!(
    unroutable_marker_codec_preserves_future_wire,
    CommandTypeUnroutableError
);
fault_codec!(
    malformed_request_marker_codec_preserves_future_wire,
    CommandRequestMalformedError
);
fault_codec!(
    unroutable_query_marker_codec_preserves_future_wire,
    QueryUnroutableError
);
fault_codec!(
    malformed_query_marker_codec_preserves_future_wire,
    QueryRequestMalformedError
);
fault_codec!(
    unsatisfiable_revision_marker_codec_preserves_future_wire,
    ExpectedRevisionUnsatisfiableError
);
fault_codec!(conflict_marker_codec_preserves_future_wire, StreamWriteConflictError);
fault_codec!(guest_fault_marker_codec_preserves_future_wire, GuestFaultError);
fault_codec!(deadline_marker_codec_preserves_future_wire, GuestDeadlineExceededError);
fault_codec!(storage_marker_codec_preserves_future_wire, StorageUnavailableError);
fault_codec!(host_fault_marker_codec_preserves_future_wire, HostInternalError);
fault_codec!(admission_marker_codec_preserves_future_wire, AdmissionLimitReachedError);
fault_codec!(
    missing_principal_marker_codec_preserves_future_wire,
    PrincipalMissingError
);
fault_codec!(
    unauthorized_principal_marker_codec_preserves_future_wire,
    PrincipalUnauthorizedError
);
