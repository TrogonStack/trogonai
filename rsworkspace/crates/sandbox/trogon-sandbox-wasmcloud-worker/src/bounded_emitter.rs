use std::time::Duration;

use async_trait::async_trait;
use tokio::time::timeout;
use tracing::warn;
use trogon_sandbox_contract::LifecycleEvent;
use trogon_sandbox_protocol::LifecycleEmitter;

const EVENT_DEADLINE: Duration = Duration::from_secs(1);

pub(crate) struct BoundedEmitter<'a>(pub(crate) &'a dyn LifecycleEmitter);

#[async_trait]
impl LifecycleEmitter for BoundedEmitter<'_> {
    async fn emit(&self, event: LifecycleEvent) {
        if timeout(EVENT_DEADLINE, self.0.emit(event)).await.is_err() {
            warn!("worker lifecycle evidence delivery timed out");
        }
    }
}
