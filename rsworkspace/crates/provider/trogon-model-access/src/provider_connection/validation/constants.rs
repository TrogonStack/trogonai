use std::time::Duration;

pub const PROVIDER_VALIDATION_STREAM: &str = "PROVIDER_CONNECTION_VALIDATIONS";
pub const PROVIDER_VALIDATION_SUBJECTS: &str = "model-access.validation.receipts.*.*";
pub(super) const SUBJECT_PREFIX: &str = "model-access.validation.receipts";
pub(super) const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub(super) const OPENAI_RESPONSES_URI: &str = "https://api.openai.com/v1/responses";
pub(super) const VALIDATION_TIMEOUT: Duration = Duration::from_secs(20);
pub(super) const RECEIPT_LIFETIME: Duration = Duration::from_secs(60);
pub(super) const MAX_RESPONSE_BYTES: usize = 64 * 1024;
pub(super) const MAX_OUTPUT_TOKENS: u8 = 16;
