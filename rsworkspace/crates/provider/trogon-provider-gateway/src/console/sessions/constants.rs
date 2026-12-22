use std::time::Duration;

pub(super) const MAX_ENTRIES: usize = 1024;
pub(super) const LOGIN_TTL: Duration = Duration::from_secs(5 * 60);
pub(super) const SESSION_TTL: Duration = Duration::from_secs(60 * 60);
pub(super) const COOKIE_NAME: &str = "__Host-trogon_console";
pub(super) const COOKIE_ATTRIBUTES: &str = "Path=/; Secure; HttpOnly; SameSite=Lax";
pub(super) const RANDOM_BYTES: usize = 32;
// How often expired sessions are dropped, credentials included, when nothing else touches the session store.
pub(super) const SWEEP_INTERVAL: Duration = Duration::from_secs(60);
