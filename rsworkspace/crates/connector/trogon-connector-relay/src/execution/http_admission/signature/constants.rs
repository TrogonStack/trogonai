pub(crate) const ACCEPT_ENCODING_HEADER: &str = "accept-encoding";

pub(crate) const CONTENT_DIGEST_HEADER: &str = "content-digest";

pub(crate) const CONTENT_ENCODING_HEADER: &str = "content-encoding";

pub(crate) const CONTENT_TYPE_HEADER: &str = "content-type";

pub(crate) const CONNECTION_CONTEXT_HEADER: &str = "trogon-connection-context";

pub(crate) const SIGNATURE_HEADER: &str = "signature";

pub(crate) const SIGNATURE_INPUT_HEADER: &str = "signature-input";

pub(crate) const MAX_PROOF_LIFETIME_SECS: i64 = 60;

pub(crate) const RELAY_PATH_PREFIX: &str = "/v1/connection-proxy";

pub(super) const REQUIRED_COMPONENTS: [&str; 6] = [
    "@method",
    "@target-uri",
    CONTENT_DIGEST_HEADER,
    CONNECTION_CONTEXT_HEADER,
    ACCEPT_ENCODING_HEADER,
    CONTENT_TYPE_HEADER,
];
