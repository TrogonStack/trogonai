use std::time::Duration;

pub const DEFAULT_CALLBACK_HANDOFF_TIMEOUT: Duration = Duration::from_secs(10);
pub const CALLBACK_HANDOFF_SUBJECT_DOMAIN: &str = "connections.v1";
pub const CALLBACK_HANDOFF_SERVICE_NAME: &str = "CallbackHandoffService";
pub const CALLBACK_DELIVER_METHOD: &str = "DeliverCallback";
pub const CALLBACK_HANDOFF_SUBSCRIPTION: &str = "*.connections.v1.service.*.CallbackHandoffService.DeliverCallback";
pub const MAX_HANDOFF_QUERY_BYTES: usize = 8 * 1024;
pub const MAX_HANDOFF_COOKIE_HEADER_BYTES: usize = 8 * 1024;
pub const MAX_HANDOFF_REQUEST_PLAINTEXT_BYTES: usize = 24 * 1024;
pub const MAX_HANDOFF_REQUEST_CIPHERTEXT_BYTES: usize = 32 * 1024;
pub const MAX_HANDOFF_REPLY_PLAINTEXT_BYTES: usize = 4 * 1024;
pub const MAX_HANDOFF_REPLY_CIPHERTEXT_BYTES: usize = 8 * 1024;
pub const MAX_DELIVER_CALLBACK_REQUEST_BYTES: usize = MAX_HANDOFF_REQUEST_CIPHERTEXT_BYTES + 1024;
pub const MAX_DELIVER_CALLBACK_RESPONSE_BYTES: usize = MAX_HANDOFF_REPLY_CIPHERTEXT_BYTES + 1024;
