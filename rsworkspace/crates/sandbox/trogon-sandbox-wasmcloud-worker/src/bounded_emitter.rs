use async_trait::async_trait;
use tokio::time::timeout;
use tracing::warn;
use trogon_sandbox_contract::LifecycleEvent;
use trogon_sandbox_protocol::LifecycleEmitter;

use crate::constants;

pub(crate) struct BoundedEmitter<'a>(pub(crate) &'a dyn LifecycleEmitter);

#[async_trait]
impl LifecycleEmitter for BoundedEmitter<'_> {
    async fn emit(&self, event: LifecycleEvent) {
        if timeout(constants::EVENT_DEADLINE, self.0.emit(event)).await.is_err() {
            warn!("worker lifecycle evidence delivery timed out");
        }
    }
}
