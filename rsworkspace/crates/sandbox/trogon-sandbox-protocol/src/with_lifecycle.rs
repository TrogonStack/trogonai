use std::future::Future;

use async_nats::jetstream;
use tracing::{info, warn};
use trogon_sandbox_contract::{LeaseId, LifecycleEvent, ProviderLease, SandboxId, SandboxPhase};

use crate::{PhaseTimer, lifecycle_subject, publish_lifecycle};

/// Runs `allocate` for `lease_id` between its lifecycle events: Started and the allocation phase before, Completed or
/// Failed after.
#[tracing::instrument(skip_all, fields(lease_id = %lease_id))]
pub async fn with_lifecycle<E: std::fmt::Display>(
    lease_id: &LeaseId,
    js: &jetstream::Context,
    allocate: impl Future<Output = Result<ProviderLease, E>>,
) -> Result<ProviderLease, E> {
    let subject = lifecycle_subject(lease_id);
    // A lease id the protocol would not accept as a sandbox id has no lifecycle events to name it in.
    let named = SandboxId::new(lease_id.as_str()).ok();
    if let Some(sandbox_id) = &named {
        publish_lifecycle(
            js,
            &subject,
            &LifecycleEvent::Started {
                sandbox_id: sandbox_id.clone(),
            },
        )
        .await;
    }
    let provision = PhaseTimer::start(SandboxPhase::Allocate);
    publish_lifecycle(js, &subject, &provision.phase_started()).await;
    let result = allocate.await;
    match &result {
        Ok(lease) => {
            publish_lifecycle(js, &subject, &provision.complete()).await;
            info!(sandbox_id = %lease.sandbox_id, "sandbox launched");
            publish_lifecycle(
                js,
                &subject,
                &LifecycleEvent::Completed {
                    sandbox_id: lease.sandbox_id.clone(),
                },
            )
            .await;
        }
        Err(error) => {
            publish_lifecycle(js, &subject, &provision.fail(error.to_string())).await;
            warn!(%error, "sandbox launch failed");
            if let Some(sandbox_id) = named {
                publish_lifecycle(
                    js,
                    &subject,
                    &LifecycleEvent::Failed {
                        sandbox_id,
                        error: error.to_string(),
                    },
                )
                .await;
            }
        }
    }
    result
}
