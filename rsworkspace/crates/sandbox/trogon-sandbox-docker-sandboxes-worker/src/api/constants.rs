use std::time::Duration;

pub(super) const CLOUD_MANAGEMENT_BASE: &str = "https://connect.docker.com/sandboxes";
pub(super) const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const CONTROL_RESPONSE_LIMIT: usize = 4 * 1024 * 1024;

pub(super) const DOCKER_HUB_TOKEN_ENDPOINT: &str = "https://hub.docker.com/v2/auth/token";
pub(super) const TOKEN_RESPONSE_LIMIT: usize = 64 * 1024;
pub(super) const MAX_CACHE_AGE: Duration = Duration::from_secs(300);
pub(super) const MAX_EXPIRY_MARGIN: Duration = Duration::from_secs(60);

pub(super) const IDEMPOTENCY_KEY: &str = "Idempotency-Key";
pub(super) const MAX_LIST_PAGES: usize = 128;
pub(super) const MAX_PAGE_TOKEN_LEN: usize = 4096;
pub(super) const OWNER_LABEL: &str = "trogon.ownership";

pub(super) const DATA_EXEC_RESPONSE_LIMIT: usize = 24 * 1024 * 1024;
pub(super) const FILE_CONTENT_TYPE: &str = "application/octet-stream";
