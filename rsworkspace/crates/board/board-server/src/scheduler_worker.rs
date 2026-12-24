//! Rings the tenant's alarms apart from the rest of the server, so a server that stops hands the
//! scheduler to another process instead of leaving it to wait for the lease to lapse.

use board_runtime::{Store, schedules::Schedules};
use tokio_util::sync::CancellationToken;

use crate::constants::SCHEDULER_RETRY_DELAY;

pub(super) async fn run(store: Store, stop: CancellationToken) {
    while !stop.is_cancelled() {
        let ring = async {
            Box::pin(Schedules::open(&store))
                .await?
                .run_scheduler(stop.clone())
                .await
        };
        if let Err(error) = ring.await {
            tracing::warn!(%error, "Board scheduler could not start and will retry");
            tokio::time::sleep(SCHEDULER_RETRY_DELAY).await;
        }
    }
}
