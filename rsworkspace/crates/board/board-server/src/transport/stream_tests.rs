use super::mark_stream_end;
use bytes::Bytes;
use grpc_nats_micro::{ContentType, Outcome, ServiceFault, status_codec::encode_reply};

#[test]
fn tail_marks_only_successful_completion() {
    let mut end = encode_reply(Outcome::Success(Bytes::new()), ContentType::Protobuf).unwrap();
    mark_stream_end("Tail", &mut end.headers);
    assert_eq!(end.headers.get("Board-Stream-End").unwrap().as_str(), "true");
    assert_eq!(end.headers.get("grpc-status").map(|v| v.as_str()), Some("0"));

    let fault = ServiceFault::invalid_argument("invalid cursor\ntry again");
    let mut failure = encode_reply(Outcome::Error(fault), ContentType::Protobuf).unwrap();
    mark_stream_end("Tail", &mut failure.headers);
    assert_eq!(failure.headers.get("Board-Stream-End").unwrap().as_str(), "true");
    assert_eq!(failure.headers.get("Nats-Service-Error-Code").unwrap().as_str(), "3");
    assert!(failure.headers.get("Nats-Service-Error").is_none());
    assert!(failure.headers.get("grpc-status").is_none());

    let mut unary = encode_reply(Outcome::Success(Bytes::new()), ContentType::Protobuf).unwrap();
    mark_stream_end("GetBoard", &mut unary.headers);
    assert!(unary.headers.get("Board-Stream-End").is_none());
    assert!(unary.headers.get("grpc-status").is_none());
}
