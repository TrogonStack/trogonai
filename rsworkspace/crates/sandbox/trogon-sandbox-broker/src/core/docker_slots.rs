//! Bridge the gap between selecting a single-slot Docker worker and its next heartbeat.
//! Worker admission remains authoritative, including after a broker or KV outage.
use async_nats::jetstream::{self, kv};
use bytes::Bytes;
use tokio::time::Instant;
use trogon_sandbox_contract::{DispatchAttemptId, NativeVolumeBinding, WorkerHeartbeat, WorkerId};

use super::*;

#[derive(Clone)]
pub(crate) struct DockerSlots {
    store: kv::Store,
    wait: Duration,
}

pub(super) struct DockerPlacement {
    pub requirements: Option<CapabilityRequirements>,
    pub native_bindings: Vec<NativeVolumeBinding>,
    pub snapshot_input: Option<ArtifactType>,
    pub snapshot_output: Option<ArtifactType>,
    pub native_snapshot_input: bool,
}

impl DockerSlots {
    pub(crate) async fn open(js: &jetstream::Context, cli: &crate::cli::Cli) -> anyhow::Result<Self> {
        // An abandoned reservation ages out once both the dispatch timeout and the
        // lifetime of the preceding heartbeat have elapsed.
        let max_age = Duration::from_secs(cli.provider_dispatch_timeout_secs)
            .saturating_add(Duration::from_secs(cli.worker_heartbeat_ttl_secs));
        let store = js
            .create_or_update_key_value(kv::Config {
                bucket: "sandbox_docker_slot_claims".into(),
                history: 1,
                max_age,
                num_replicas: cli.jetstream_replicas,
                ..Default::default()
            })
            .await?;
        Ok(Self {
            store,
            wait: Duration::from_millis(cli.docker_slot_wait_ms.into()),
        })
    }

    pub(super) async fn assign(
        &self,
        registry: &dyn WorkerRegistry,
        placement: &DockerPlacement,
        digest: Option<&Digest>,
        cached_only: bool,
        lease: &LeaseId,
        attempt: &DispatchAttemptId,
        arrived: Instant,
    ) -> Result<WorkerHeartbeat, LeaseError> {
        let constraints = WorkerSelectionConstraints {
            native_volume_bindings: &placement.native_bindings,
            snapshot_input: placement.snapshot_input,
            snapshot_output: placement.snapshot_output,
            native_snapshot_input: placement.native_snapshot_input,
            ..Default::default()
        };
        let owner = slot_owner(lease, attempt);
        tokio::time::timeout_at(arrived + self.wait, async {
            loop {
                let workers = crate::worker_registry::targeted_workers(
                    registry,
                    ProviderKind::LocalDocker,
                    placement.requirements.as_ref(),
                    digest,
                    cached_only,
                    constraints,
                )
                .await;
                for worker in workers {
                    if worker.capacity.max_concurrent_leases != 1 {
                        return Ok(worker);
                    }
                    match self.store.create(worker.worker_id.as_str(), owner.clone()).await {
                        Ok(_) => return Ok(worker),
                        Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => continue,
                        Err(error) => return Err(backend(format!("Docker slot claim failed: {error}"))),
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap_or(Err(LeaseError::NoProviderAvailable))
    }

    async fn release(&self, worker: &WorkerId, lease: &LeaseId, attempt: &DispatchAttemptId) -> anyhow::Result<()> {
        if let Some(entry) = self.store.entry(worker.as_str()).await?
            && entry.operation == kv::Operation::Put
            && entry.value == slot_owner(lease, attempt)
        {
            self.store
                .delete_expect_revision(worker.as_str(), Some(entry.revision))
                .await?;
        }
        Ok(())
    }
}

fn slot_owner(lease: &LeaseId, attempt: &DispatchAttemptId) -> Bytes {
    Bytes::from(format!("{}.{}", lease.as_str(), attempt.as_str()))
}

impl BrokerCore {
    pub(super) async fn release_docker_slot(&self, record: &LeaseRecord) {
        if record.provider == ProviderKind::LocalDocker
            && let (Some(slots), Some(worker), Some(attempt)) =
                (&self.docker_slots, &record.worker_id, &record.dispatch_attempt)
            && let Err(error) = slots.release(worker, &record.lease_id, &attempt.id).await
        {
            warn!(%error, %worker, lease_id = %record.lease_id, "Docker slot release failed");
        }
    }
}
