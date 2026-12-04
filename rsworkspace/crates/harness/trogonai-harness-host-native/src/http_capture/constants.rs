/// The record format; version 2 replaced the `scrubbed` flag with a redaction level.
pub(super) const SCHEMA_VERSION: u32 = 2;

/// Headers that carry credentials. The recorder never writes their values.
pub(super) const CREDENTIAL_HEADERS: [&str; 5] =
    ["authorization", "proxy-authorization", "x-api-key", "api-key", "cookie"];
