//! Constants for this module.

use std::time::Duration;

/// How long one usage request may take, body included.
pub const TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const USER_AGENT: &str = concat!("trogonai/", env!("CARGO_PKG_VERSION"));
pub(super) const VERCEL_API_ORIGIN: &str = "https://api.vercel.com";
pub(super) const CHATGPT_ORIGIN: &str = "https://chatgpt.com";
pub(super) const GROK_ORIGIN: &str = "https://cli-chat-proxy.grok.com/v1";
