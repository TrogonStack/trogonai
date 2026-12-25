// Registration, activation and revocation are the supported transitions.
pub(super) const SUPPORTED_HISTORY_LENGTH: u64 = 3;
pub(super) const CUSTODY_STREAM: &str = "PROVIDER_CREDENTIAL_CUSTODY";
pub(super) const CUSTODY_PREFIX: &str = "model-access.custody.credentials";
pub(super) const CUSTODY_SUBJECTS: &str = "model-access.custody.credentials.*.*";
pub(super) const MAX_CUSTODY_RECORD_BYTES: usize = 4096;

pub const BEDROCK_MODEL: &str = "amazon.nova-micro-v1:0";
/// Nova models whose Converse and `messages-v1` InvokeModel bodies share the
/// reviewed request and response contract in this crate.
pub const BEDROCK_MODELS: [&str; 3] = [
    "amazon.nova-micro-v1:0",
    "amazon.nova-lite-v1:0",
    "amazon.nova-pro-v1:0",
];
pub const BEDROCK_BASE_URL: &str = "https://bedrock-runtime.us-east-1.amazonaws.com";
pub(super) const MAX_TURN_PROMPT_BYTES: usize = 3 * 1024;
pub const MAX_CONTROL_RECORD_BYTES: u64 = 4096;
pub const NATS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
