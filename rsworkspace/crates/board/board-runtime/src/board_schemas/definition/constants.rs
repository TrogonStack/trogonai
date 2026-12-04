pub(super) const MAX_BYTES: usize = 32_768;
pub(super) const MAX_NODES: usize = 512;
pub(super) const MAX_SUBSCHEMAS: usize = 64;
pub(super) const MAX_DEPTH: usize = 16;
pub(super) const TYPES: &[&str] = &["object", "array", "string", "number", "integer", "boolean", "null"];
pub(super) const FORMATS: &[&str] = &[
    "date-time",
    "date",
    "time",
    "email",
    "uri",
    "uuid",
    "hostname",
    "ipv4",
    "ipv6",
];
