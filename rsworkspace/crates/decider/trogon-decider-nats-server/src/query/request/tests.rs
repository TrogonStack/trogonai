use async_nats::HeaderMap;

use super::{QueryRequest, QueryRequestError};
use crate::constants::{CONTENT_TYPE_HEADER, PROTOBUF_CONTENT_TYPE};

#[test]
fn an_absent_content_type_is_accepted() {
    let request = QueryRequest::parse(b"payload", None).expect("an absent content type is accepted");

    assert_eq!(request.payload(), b"payload");
}

#[test]
fn protobuf_is_accepted() {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE_HEADER, PROTOBUF_CONTENT_TYPE);

    assert!(QueryRequest::parse(b"payload", Some(&headers)).is_ok());
}

#[test]
fn another_content_type_is_refused() {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE_HEADER, "application/json");

    assert!(matches!(
        QueryRequest::parse(b"payload", Some(&headers)),
        Err(QueryRequestError::UnsupportedContentType { content_type }) if content_type == "application/json"
    ));
}
