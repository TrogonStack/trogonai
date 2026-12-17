use trogon_std::{ByteSize, HttpBodySizeMax};

pub const HTTP_BODY_SIZE_MAX: HttpBodySizeMax = HttpBodySizeMax::new(ByteSize::mib(2)).unwrap();

pub const HEADER_CONTENT_DIGEST: &str = "content-digest";
pub const HEADER_SIGNATURE_INPUT: &str = "signature-input";
pub const HEADER_SIGNATURE: &str = "signature";

pub const NATS_HEADER_CALL: &str = "X-Enroute-Call";
pub const NATS_HEADER_REPO: &str = "X-Enroute-Repo";

pub const SUBJECT_REF_PROPOSED: &str = "ref.proposed";
pub const SUBJECT_REF_UPDATED: &str = "ref.updated";
