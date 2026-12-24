use std::time::Duration;

pub(crate) const RELAY_PATH_PREFIX: &str = "/v1/connection-proxy";

pub const DEFAULT_MAX_REQUEST_CONTENT: usize = 256 * 1024;

pub const DEFAULT_MAX_RESPONSE_CONTENT: usize = 2 * 1024 * 1024;

pub const DEFAULT_MAX_HEADER_SECTION: usize = 16 * 1024;

pub const DEFAULT_MAX_HEADER_FIELDS: usize = 128;

pub const DEFAULT_MAX_REQUEST_TARGET: usize = 8 * 1024;

pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

pub const DEFAULT_TOTAL_DEADLINE: Duration = Duration::from_secs(30);

pub const MAX_MODEL_STREAM_DEADLINE: Duration = Duration::from_secs(60);

pub const DEFAULT_MAX_IN_FLIGHT_PER_GRANT: usize = 4;

pub const ABSOLUTE_MAX_REQUEST_CONTENT: usize = 1024 * 1024;

pub const ABSOLUTE_MAX_RESPONSE_CONTENT: usize = 8 * 1024 * 1024;

pub const ABSOLUTE_MAX_HEADER_SECTION: usize = 16 * 1024;

pub const ABSOLUTE_MAX_HEADER_FIELDS: usize = 128;

pub const ABSOLUTE_MAX_REQUEST_TARGET: usize = 8 * 1024;

pub const ABSOLUTE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

pub const ABSOLUTE_TOTAL_DEADLINE: Duration = Duration::from_secs(30);

pub const ABSOLUTE_MAX_IN_FLIGHT_PER_GRANT: usize = 4;

pub(super) const MAX_DNS_NAME_BYTES: usize = 253;

pub(super) const MAX_DNS_LABEL_BYTES: usize = 63;

pub(super) const MAX_ANTHROPIC_BETA_BYTES: usize = 4096;

pub const MAX_NATIVE_RESPONSES_ERROR_BYTES: usize = 16 * 1024;
