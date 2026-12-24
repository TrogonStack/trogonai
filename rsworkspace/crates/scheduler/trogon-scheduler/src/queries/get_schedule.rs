use async_nats::jetstream::kv;

use crate::error::SchedulerError;

use super::ScheduleId;
use super::decode::decode_schedule;
use super::read_model::Schedule;

#[derive(Debug, Clone)]
pub struct GetSchedule {
    pub id: ScheduleId,
}

impl GetSchedule {
    pub const fn new(id: ScheduleId) -> Self {
        Self { id }
    }
}

/// Trusted administrative read across namespaces. Use [`run_for_owner`] for end-user queries.
pub async fn run(store: &kv::Store, command: GetSchedule) -> Result<Option<Schedule>, SchedulerError> {
    let Some(value) = store
        .get(command.id.storage_key())
        .await
        .map_err(|source| SchedulerError::kv_source("failed to read projected schedule", source))?
    else {
        return Ok(None);
    };

    decode_schedule(&value).map(Some)
}

/// Returns only the verified owner's schedule. Foreign ids and rows whose
/// embedded identifier disagrees with the key are indistinguishable from absence.
pub async fn run_for_owner(
    store: &kv::Store,
    owner: crate::ScheduleOwner,
    command: GetSchedule,
) -> Result<Option<Schedule>, SchedulerError> {
    if !owner.owns_key(&command.id.storage_key()) {
        return Ok(None);
    }
    let id = command.id.to_string();
    Ok(run(store, command).await?.filter(|row| row.id == id))
}
