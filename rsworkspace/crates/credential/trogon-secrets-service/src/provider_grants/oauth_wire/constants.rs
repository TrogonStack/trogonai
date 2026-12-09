use std::time::Duration;

pub(super) const MAX_RESPONSE_BYTES: usize = 16 * 1024;

pub(super) const MAX_JSON_DEPTH: usize = 32;

pub(super) const JWT_BEARER_ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";

pub(crate) const TOKEN_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
