/// The headers the transport sets itself, which a configuration may not.
///
/// `mcp-param-` is a prefix rather than a name, so it is checked separately.
pub const RESERVED_HEADERS: [&str; 12] = [
    "accept",
    "accept-encoding",
    "connection",
    "content-length",
    "content-type",
    "host",
    "last-event-id",
    "mcp-method",
    "mcp-name",
    "mcp-protocol-version",
    "mcp-session-id",
    "transfer-encoding",
];

/// The prefix reserved for parameters the transport puts in headers.
pub const RESERVED_HEADER_PREFIX: &str = "mcp-param-";
