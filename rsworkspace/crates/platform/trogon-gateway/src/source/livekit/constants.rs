use trogon_std::{ByteSize, HttpBodySizeMax};

pub const HTTP_BODY_SIZE_MAX: HttpBodySizeMax = HttpBodySizeMax::new(ByteSize::mib(2)).unwrap();

pub const HEADER_AUTHORIZATION: &str = "authorization";

pub const NATS_HEADER_EVENT_TYPE: &str = "X-LiveKit-Event-Type";
pub const NATS_HEADER_EVENT_ID: &str = "X-LiveKit-Event-Id";
pub const NATS_HEADER_CREATED_AT: &str = "X-LiveKit-Created-At";
pub const NATS_HEADER_REJECT_REASON: &str = "X-LiveKit-Reject-Reason";
