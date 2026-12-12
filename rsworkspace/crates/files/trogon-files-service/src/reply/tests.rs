use trogon_decider_nats_server::constants::NATS_SERVICE_ERROR_HEADER;
use trogon_decider_nats_server::status::FaultClass;

use super::*;

#[derive(Debug, thiserror::Error)]
#[error("command_id '{0}' is not a UUID")]
struct HugeError(String);

#[test]
fn error_text_is_bounded_in_header_and_body() {
    let reply = FilesReply::faulted(FaultClass::InvalidRequest, &HugeError("x".repeat(600 * 1024)));
    let status = reply.status().expect("a service error");
    assert!(status.message.len() <= MAX_ERROR_TEXT_BYTES);
    assert!(status.message.ends_with(ERROR_TEXT_TRUNCATION_MARK));
    let header = reply.headers();
    let value = header.get(NATS_SERVICE_ERROR_HEADER).expect("error header");
    assert!(value.as_str().len() <= MAX_ERROR_TEXT_BYTES);
    assert!(reply.into_body().len() < 2 * MAX_ERROR_TEXT_BYTES);
}

#[test]
fn bounding_never_splits_a_character() {
    let reply = FilesReply::faulted(FaultClass::InvalidRequest, &HugeError("é".repeat(4096)));
    let status = reply.status().expect("a service error");
    assert!(status.message.len() <= MAX_ERROR_TEXT_BYTES);
}

#[test]
fn short_error_text_is_kept_whole() {
    let reply = FilesReply::faulted(FaultClass::InvalidRequest, &HugeError("abc".to_owned()));
    assert!(reply.status().expect("a service error").message.contains("'abc'"));
}

#[test]
fn header_carries_no_line_breaks() {
    let reply = FilesReply::faulted(FaultClass::InvalidRequest, &HugeError("a\r\nb".to_owned()));
    let header = reply.headers();
    let value = header.get(NATS_SERVICE_ERROR_HEADER).expect("error header");
    assert!(!value.as_str().contains(['\r', '\n']));
}
