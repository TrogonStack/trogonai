use std::time::Duration;

pub(super) const ISSUER: &str = "https://auth.openai.com";
pub(super) const RESOURCE: &str = "https://api.openai.com/v1";
pub(super) const DYNAMIC: &str = "dynamic_agent_client";
pub(super) const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
pub const ATTEMPT_TTL: Duration = Duration::from_secs(600);

pub(super) const DOCUMENT_LIMIT: usize = 256 * 1024;
pub(super) const REQUIRED: [&str; 2] = ["resource.invoke", "chatgpt.tokens.use.direct"];
