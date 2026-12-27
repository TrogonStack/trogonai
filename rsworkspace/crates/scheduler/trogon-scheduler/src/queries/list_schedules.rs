use futures::StreamExt;

use trogon_nats::jetstream::{JetStreamKvGet, JetStreamKvKeys};

use crate::{constants::SCHEDULES_CHECKPOINT_KEY, error::SchedulerError};

use super::ScheduleId;
use super::decode::decode_schedule;
use super::read_model::Schedule;

#[derive(Debug, Clone, Default)]
pub struct ListSchedules;

/// Trusted administrative read across namespaces. Use [`run_for_owner`] for end-user queries.
pub async fn run<K>(store: &K, _command: ListSchedules) -> Result<Vec<Schedule>, SchedulerError>
where
    K: JetStreamKvGet + JetStreamKvKeys,
{
    list(store, None).await
}

/// Lists the verified owner's schedules. Only matching values are fetched.
pub async fn run_for_owner<K>(store: &K, owner: crate::ScheduleOwner) -> Result<Vec<Schedule>, SchedulerError>
where
    K: JetStreamKvGet + JetStreamKvKeys,
{
    list(store, Some(owner)).await
}

async fn list<K>(store: &K, owner: Option<crate::ScheduleOwner>) -> Result<Vec<Schedule>, SchedulerError>
where
    K: JetStreamKvGet + JetStreamKvKeys,
{
    let mut keys = store
        .keys()
        .await
        .map_err(|source| SchedulerError::kv_source("failed to list projected schedule keys", source))?;
    let mut jobs = Vec::new();

    while let Some(result) = keys.next().await {
        let key =
            result.map_err(|source| SchedulerError::kv_source("failed to read projected schedule key", source))?;
        if key == SCHEDULES_CHECKPOINT_KEY || owner.is_some_and(|owner| !owner.owns_key(&key)) {
            continue;
        }
        let Some(value) = store
            .get(key.clone())
            .await
            .map_err(|source| SchedulerError::kv_source("failed to read projected schedule value", source))?
        else {
            continue;
        };
        // One corrupt entry must not suppress every other schedule in the listing.
        // Skip it with a warning; catch-up rebuilds the read model on restart.
        match decode_schedule(&value) {
            Ok(job) if ScheduleId::parse(&job.id).is_ok_and(|id| id.storage_key() == key) => jobs.push(job),
            Ok(_) => tracing::warn!(%key, "skipping projected schedule with a mismatched identifier"),
            Err(source) => {
                tracing::warn!(%key, %source, "skipping unreadable projected schedule entry during list");
            }
        }
    }

    Ok(jobs)
}

#[cfg(test)]
mod tests;
