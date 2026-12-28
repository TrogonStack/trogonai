use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
use board_domain::board::BoardError;
use buffa::{Message as _, MessageName as _};
use connectrpc::{ConnectError, ErrorCode, ErrorDetail};
use grpc_nats_micro::{ContentType, Outcome, constants::HEADER_ERROR_CODE, status_codec::encode_reply};

use super::{Status, api::PendingAuthorizationChange, fault};

#[test]
fn pending_authorization_change_survives_connect_and_nats() {
    let error = crate::rpc::service_error(BoardError::AuthorizationChangePending(73).into());
    let expected = PendingAuthorizationChange {
        change_id: 73,
        ..Default::default()
    };
    let connect: ConnectError = serde_json::from_slice(&error.to_json()).expect("Connect error");
    assert_eq!(connect.code, ErrorCode::FailedPrecondition);
    assert_eq!(connect.message.as_deref(), Some("authorization change pending"));
    assert_eq!(connect.details.len(), 1);
    assert_eq!(connect.details[0].type_url, PendingAuthorizationChange::FULL_NAME);
    assert_eq!(
        connect.details[0].value,
        Some(STANDARD_NO_PAD.encode(expected.encode_to_vec()))
    );

    let reply = encode_reply(Outcome::Error(fault(error)), ContentType::Protobuf).expect("NATS error");
    assert_eq!(
        reply.headers.get(HEADER_ERROR_CODE).expect("service code").as_str(),
        "9"
    );
    let status = Status::decode_from_slice(&reply.body).expect("error status");
    assert_eq!(status.code, connect.code.grpc_code() as i32);
    assert_eq!(Some(status.message), connect.message);
    assert_eq!(status.details.len(), 1);
    let pending = status.details[0]
        .unpack_if::<PendingAuthorizationChange>(PendingAuthorizationChange::TYPE_URL)
        .expect("typed detail");
    assert_eq!(pending, Some(expected));
}

#[test]
fn nats_preserves_opaque_details_in_order_without_exposing_debug_data() {
    let error = ConnectError::new(ErrorCode::Aborted, "conflict")
        .with_detail(ErrorDetail {
            type_url: "example.org/other.Detail".into(),
            value: Some("+/8=".into()),
            debug: Some(serde_json::json!({"debug": true})),
        })
        .with_detail(ErrorDetail {
            type_url: "other.Empty".into(),
            value: None,
            debug: None,
        });
    let status = fault(error).into_status();
    assert_eq!(status.details.len(), 2);
    assert_eq!(status.details[0].type_url, "example.org/other.Detail");
    assert_eq!(status.details[0].value.as_ref(), &[0xfb, 0xff]);
    assert_eq!(status.details[1].type_url, "type.googleapis.com/other.Empty");
    assert!(status.details[1].value.is_empty());
}
