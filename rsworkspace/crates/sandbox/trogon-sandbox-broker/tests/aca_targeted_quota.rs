//! Exercises real broker/NATS quota admission and signed assigned Azure Container Apps transport.
//! The synthetic worker stub creates no session. Secure client authorization and the ACA worker's
//! own ledger are separate contracts.

use std::error::Error;

use trogon_sandbox_contract::{IsolationTier, ProviderKind};

mod targeted_quota_support;

use targeted_quota_support::Scenario;

static ACA: Scenario = Scenario {
    provider: ProviderKind::AzureContainerApps,
    tier: IsolationTier::MicroVm,
    worker: "quota-assigned-aca",
    quota_bucket: "aca-targeted-quota",
    image_bucket: "aca-targeted-images",
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_aca_targeted_lease_at_the_finite_cpu_cap_is_reserved_and_refunded_once() -> Result<(), Box<dyn Error>> {
    targeted_quota_support::run(&ACA).await
}
