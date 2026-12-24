//! Exercises real broker/NATS quota admission and signed assigned Substrate transport.
//! The synthetic worker stub creates no Substrate sandbox. Secure client authorization
//! and the Substrate worker's own ledger are separate contracts.

use std::error::Error;

use trogon_sandbox_contract::{IsolationTier, ProviderKind};

mod targeted_quota_support;

use targeted_quota_support::Scenario;

static SUBSTRATE: Scenario = Scenario {
    provider: ProviderKind::Substrate,
    tier: IsolationTier::UserSpaceKernel,
    worker: "quota-assigned-substrate",
    quota_bucket: "substrate-targeted-quota",
    image_bucket: "substrate-targeted-images",
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_substrate_targeted_lease_at_the_finite_cpu_cap_is_reserved_and_refunded_once() -> Result<(), Box<dyn Error>>
{
    targeted_quota_support::run(&SUBSTRATE).await
}
