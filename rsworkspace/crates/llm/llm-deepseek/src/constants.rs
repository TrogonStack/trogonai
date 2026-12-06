use std::time::Duration;

pub const CHAT_COMPLETIONS_URL: &str = "https://api.deepseek.com/v1/chat/completions";
pub const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
