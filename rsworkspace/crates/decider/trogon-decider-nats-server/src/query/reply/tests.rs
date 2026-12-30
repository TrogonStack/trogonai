use buffa::Message as _;
use trogon_decider_runtime::{AuthorizationDeniedError, UnauthorizedError};
use trogonai_base_proto::google::rpc::{Code, ErrorInfo, Status};
use trogonai_base_proto::trogonai::decider::v1;

use super::QueryReply;
use crate::constants::{MAX_ERROR_TEXT_BYTES, NATS_SERVICE_ERROR_CODE_HEADER, NATS_SERVICE_ERROR_HEADER};
use crate::status::find_detail;

#[test]
fn a_response_is_the_method_body_without_an_error_header() {
    let response = v1::DecideResponse {
        stream_position: 7,
        events: Vec::new(),
    };

    let reply = QueryReply::response(&response);

    assert!(reply.status().is_none());
    let headers = reply.headers();
    assert!(headers.get(NATS_SERVICE_ERROR_CODE_HEADER).is_none());
    let decoded = v1::DecideResponse::decode_from_slice(&reply.into_body()).expect("the method response");
    assert_eq!(decoded.stream_position, 7);
}

#[test]
fn a_denial_carries_one_status_in_headers_and_body() {
    let reply = QueryReply::denied(&UnauthorizedError::Denied(AuthorizationDeniedError::new("no")));

    let headers = reply.headers();
    assert_eq!(
        headers
            .get(NATS_SERVICE_ERROR_CODE_HEADER)
            .expect("the error code header")
            .as_str(),
        (Code::PERMISSION_DENIED as i32).to_string()
    );
    assert_eq!(
        headers
            .get(NATS_SERVICE_ERROR_HEADER)
            .expect("the error message header")
            .as_str(),
        "command denied for this principal: no"
    );
    let status = reply.status().expect("a service error").clone();
    assert_eq!(status.code, Code::PERMISSION_DENIED as i32);
    assert_eq!(
        find_detail::<ErrorInfo>(&status).expect("an ErrorInfo").reason,
        "PRINCIPAL_UNAUTHORIZED"
    );
    let body = Status::decode_from_slice(&reply.into_body()).expect("one complete Status");
    assert_eq!(body, status);
}

#[test]
fn a_multiline_query_error_keeps_its_full_status_without_a_message_header() {
    let message = "bad\r\npayload";
    let reply = QueryReply::invalid_request(&std::io::Error::other(message));

    let headers = reply.headers();
    assert_eq!(
        headers
            .get(NATS_SERVICE_ERROR_CODE_HEADER)
            .expect("the error code header")
            .as_str(),
        (Code::INVALID_ARGUMENT as i32).to_string()
    );
    assert!(headers.get(NATS_SERVICE_ERROR_HEADER).is_none());
    let status = Status::decode_from_slice(&reply.into_body()).expect("one complete Status");
    assert_eq!(status.message, message);
    assert_eq!(status.code, Code::INVALID_ARGUMENT as i32);
    assert_eq!(
        find_detail::<ErrorInfo>(&status).expect("an ErrorInfo").reason,
        "QUERY_REQUEST_MALFORMED"
    );
}

#[test]
fn a_query_fault_names_the_query_reason_space() {
    let reply = QueryReply::invalid_request(&std::io::Error::other("bad payload"));

    let status = reply.status().expect("a service error");
    assert_eq!(status.code, Code::INVALID_ARGUMENT as i32);
    let info = find_detail::<ErrorInfo>(status).expect("an ErrorInfo");
    assert_eq!(info.reason, "QUERY_REQUEST_MALFORMED");
    assert_eq!(info.domain, "trogonai.decider.v1");
}

#[test]
fn an_unroutable_query_names_the_query_reason_space() {
    let reply = QueryReply::unroutable(&std::io::Error::other("no such method"));

    let status = reply.status().expect("a service error");
    assert_eq!(status.code, Code::UNIMPLEMENTED as i32);
    assert_eq!(
        find_detail::<ErrorInfo>(status).expect("an ErrorInfo").reason,
        "QUERY_UNROUTABLE"
    );
}

#[test]
fn a_long_error_message_is_bounded_in_the_reply() {
    let reply = QueryReply::from_status(Status {
        message: "x".repeat(MAX_ERROR_TEXT_BYTES * 2),
        ..Status::default()
    });

    let message = &reply.status().expect("a service error").message;
    assert!(message.len() <= MAX_ERROR_TEXT_BYTES, "{}", message.len());
}
