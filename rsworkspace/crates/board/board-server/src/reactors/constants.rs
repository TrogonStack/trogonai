use std::time::Duration;

use board_runtime::watchers::RetryPolicy;

pub(super) const WATCHER_RETRY: RetryPolicy = RetryPolicy {
    limit: 3,
    initial_backoff: Duration::from_secs(1),
};
