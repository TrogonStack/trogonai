//! Exercises real broker/NATS quota admission and signed assigned Modal transport.
//! The synthetic worker stub creates no Modal sandbox. Secure client authorization
//! and the Modal worker's own ledger are separate contracts.

use std::error::Error;

use trogon_sandbox_contract::{IsolationTier, ProviderKind};

mod targeted_quota_support;

use targeted_quota_support::Scenario;

static MODAL: Scenario = Scenario {
    provider: ProviderKind::Modal,
    tier: IsolationTier::UserSpaceKernel,
    worker: "quota-assigned-modal",
    quota_bucket: "modal-targeted-quota",
    image_bucket: "modal-targeted-images",
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_modal_targeted_lease_at_the_finite_cpu_cap_is_reserved_and_refunded_once() -> Result<(), Box<dyn Error>> {
    targeted_quota_support::run(&MODAL).await
}
