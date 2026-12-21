//! Exercises a worker reporting a lost lease on its authority check against a real broker and NATS server: the
//! broker answers releasing, runs its signed cleanup, releases the lease as failed and refunds its quota once.

use std::error::Error;

use trogon_sandbox_contract::{IsolationTier, ProviderKind};

mod targeted_quota_support;

use targeted_quota_support::{Ending, Scenario};

static LOST: Scenario = Scenario {
    provider: ProviderKind::Daytona,
    tier: IsolationTier::Container,
    worker: "lost-report-daytona",
    quota_bucket: "lost-report-quota",
    image_bucket: "lost-report-images",
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lease_its_worker_reports_lost_is_released_as_failed_and_refunded_once() -> Result<(), Box<dyn Error>> {
    targeted_quota_support::run_ending(&LOST, Ending::LostReport).await
}
