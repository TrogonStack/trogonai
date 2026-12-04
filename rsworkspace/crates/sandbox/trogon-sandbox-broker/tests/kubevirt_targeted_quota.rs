//! Exercises real broker/NATS quota admission and signed assigned KubeVirt transport.
//! The synthetic worker stub creates no KubeVirt sandbox. Secure client authorization
//! and the KubeVirt worker's own ledger are separate contracts.

use std::error::Error;

use trogon_sandbox_contract::{IsolationTier, ProviderKind};

mod targeted_quota_support;

use targeted_quota_support::Scenario;

static KUBEVIRT: Scenario = Scenario {
    provider: ProviderKind::KubeVirt,
    tier: IsolationTier::FullVm,
    worker: "quota-assigned-kubevirt",
    quota_bucket: "kubevirt-targeted-quota",
    image_bucket: "kubevirt-targeted-images",
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kubevirt_targeted_lease_at_the_finite_cpu_cap_is_reserved_and_refunded_once() -> Result<(), Box<dyn Error>> {
    targeted_quota_support::run(&KUBEVIRT).await
}
