use super::Duration;

/// The longest container id the cidfile may hold.
pub const MAX_CONTAINER_ID_BYTES: usize = 128;

/// How long `docker rm` may run before it is ended.
pub const CLEANUP_TIMEOUT: Duration = Duration::from_secs(15);
