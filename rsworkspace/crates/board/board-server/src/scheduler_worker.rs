//! Rings the tenant's alarms apart from the rest of the server, so a server that stops hands the
//! scheduler to another process instead of leaving it to wait for the lease to lapse.

use std::time::Duration;

use board_runtime::{Store, schedules::Schedules};
use tokio_util::sync::CancellationToken;

const RETRY_DELAY: Duration = Duration::from_secs(1);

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
            tokio::time::sleep(RETRY_DELAY).await;
        }
    }
}
