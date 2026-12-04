use std::time::Duration;

pub const GEMINI_API_BASE: &str = "https://generativelanguage.googleapis.com/v1beta/models";
pub const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
