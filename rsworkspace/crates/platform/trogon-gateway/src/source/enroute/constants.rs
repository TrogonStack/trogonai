use trogon_std::{ByteSize, HttpBodySizeMax};

pub const HTTP_BODY_SIZE_MAX: HttpBodySizeMax = HttpBodySizeMax::new(ByteSize::mib(2)).unwrap();

pub const HEADER_CONTENT_DIGEST: &str = "content-digest";
pub const HEADER_SIGNATURE_INPUT: &str = "signature-input";
pub const HEADER_SIGNATURE: &str = "signature";

pub const NATS_HEADER_CALL: &str = "X-Enroute-Call";
pub const NATS_HEADER_REPO: &str = "X-Enroute-Repo";

pub const SUBJECT_REF_PROPOSED: &str = "ref.proposed";
pub const SUBJECT_REF_UPDATED: &str = "ref.updated";

pub const CONTENT_TYPE_PROTOBUF: &str = "application/x-protobuf";

pub const PEM_BEGIN: &str = "-----BEGIN PUBLIC KEY-----";
pub const PEM_END: &str = "-----END PUBLIC KEY-----";

/// DER prefix of an Ed25519 `SubjectPublicKeyInfo`, followed by the 32 key bytes.
pub const SPKI_PREFIX: [u8; 12] = [0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];

/// The only component list a hook may cover. A library verifies whatever list a request names,
/// so a signature over fewer components would verify and leave the body or the target unbound.
pub const COMPONENTS: &str = r#"("@method" "@authority" "@path" "content-digest")"#;
