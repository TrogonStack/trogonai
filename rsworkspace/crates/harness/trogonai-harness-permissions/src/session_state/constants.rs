/// The version permission state was written under before provenance dropped the
/// sandbox backend from command keys.
pub const LEGACY_SCHEMA_VERSION: u8 = 1;

/// The version a session file's permission state is written under.
pub const SCHEMA_VERSION: u8 = 2;

/// The most confirmed rules one session may hold.
pub const MAX_RULES: usize = 1024;

/// The longest canonical identity a rule may be keyed by.
pub const MAX_IDENTITY_BYTES: usize = 4096;

/// The longest identity a rule may be shown as.
pub const MAX_DISPLAY_IDENTITY_BYTES: usize = 4096;
