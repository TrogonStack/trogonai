//! Fences the lease effects of a lifecycle verb by the operation claim it
//! runs under (`tlaworkspace/sandbox-operations`, `Fenced`).
//!
//! The driver runs a verb inside [`fenced`]. Before each lease write and each
//! worker request, the verb checks [`claim_held`]. A lease write checks after
//! it read the record and, for a lease with a dispatch attempt, lands through
//! the attempt compare-and-swap: a driver whose claim was taken over before
//! the check is refused, and one taken over after it writes before the new
//! driver can. A legacy lease without an attempt is only checked, then put. A
//! worker request is checked just before it is sent; one already on its way
//! when the claim moves still lands.
//!
//! Creates do not use this: they carry their token explicitly and fence the
//! worker send through `save_dispatch`. The verbs share their lease paths with
//! the request handlers and reconcilers, which run unfenced.

use std::sync::Arc;

use tracing::warn;

use trogon_sandbox_contract::LeaseError;

use crate::operations::{ClaimToken, Operations};

tokio::task_local! {
    static FENCE: (Arc<Operations>, ClaimToken);
}

/// Runs `work` fenced by `token`'s claim.
pub(super) async fn fenced<F: std::future::Future>(
    operations: Arc<Operations>,
    token: ClaimToken,
    work: F,
) -> F::Output {
    FENCE.scope((operations, token), work).await
}

/// [`claim_held`] as the refusal a verb returns before acting.
pub(super) async fn ensure_claim_held() -> Result<(), LeaseError> {
    if claim_held().await {
        Ok(())
    } else {
        Err(LeaseError::Backend {
            message: "operation claim was taken over; not acting on the lease".to_string(),
        })
    }
}

/// Whether the claim the current verb runs under still holds; `true` outside
/// a fenced verb. A failed lookup counts as lost, so the verb retries.
pub(super) async fn claim_held() -> bool {
    let Ok((operations, token)) = FENCE.try_with(|(operations, token)| (Arc::clone(operations), token.clone())) else {
        return true;
    };
    match operations.holds(&token).await {
        Ok(held) => held,
        Err(error) => {
            warn!(%error, operation_id = %token.id, "could not read the operation claim; not acting on the lease");
            false
        }
    }
}
