/// What this backend is called where a person is told where their key lives.
pub const BACKEND_LABEL: &str = "profile file";

/// The variable that turns trogonai's stored credentials off.
pub const DISABLE_VARIABLE: &str = "TROGONAI_AGENT_DISABLE_KEYCHAIN";

/// How much of a key file is worth reading.
pub(super) const MAX_KEY_FILE_BYTES: usize = 8 * 1024;

/// The trace scope every step of a load or a store is recorded under.
pub(super) const TRACE_SCOPE: &str = "stored_key";

/// The one load failure that is about who can read the file rather than whether.
pub(super) const INSECURE: &str = "StoredKeyInsecure";
