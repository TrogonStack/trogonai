//! Turning one unit of work's reporting clock.

use trogonai_harness_subagent::communication_manager::{Error, Manager, PollOutcome};
use trogonai_harness_subagent::execution::notification::NotificationPoller;
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::time::UnixMillis;

use crate::subagent_execution::tool_host_runtime::runtime::Runtime;

/// A `&self` cannot be null, so that arm has no counterpart: the trait is the erasure, and it
/// carries the receiver rather than hiding it.
#[async_trait::async_trait(?Send)]
impl NotificationPoller for Runtime<'_> {
    async fn poll(
        &self,
        child_id: &SessionId,
        work_id: &OperationId,
        now_ms: UnixMillis,
    ) -> Result<PollOutcome, Error> {
        Manager::with_persistence(self.scheduler)
            .poll(self.host, child_id, work_id, now_ms)
            .await
    }
}

#[cfg(test)]
mod tests;
