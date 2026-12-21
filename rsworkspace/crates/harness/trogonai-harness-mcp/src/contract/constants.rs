/// How long a server has to finish starting up.
pub const DEFAULT_STARTUP_TIMEOUT_MS: u32 = 30_000;

/// How long one request to a started server has to finish.
pub const DEFAULT_OPERATION_TIMEOUT_MS: u32 = 60_000;

/// How long a person has to answer an elicitation.
pub const DEFAULT_ELICITATION_TIMEOUT_MS: u32 = 30 * 60_000;

/// How many times a crashed server is restarted before it is left down.
pub const DEFAULT_RESTART_LIMIT: u8 = 1;

/// How many bytes of a suspicious profile key are kept on a warning.
pub const MAX_PROFILE_CONFIG_WARNING_KEY_BYTES: usize = 128;
