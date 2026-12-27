use crate::error::SchedulerError;
use crate::projections::PostgresSchedulesProjection;
use crate::queries::GetSchedule;
use crate::queries::decode::schedule_from_view;
use crate::queries::read_model::Schedule;

/// Reads a single schedule from the Postgres projection, or `None` if absent.
/// Trusted administrative read across namespaces. Use [`run_for_owner`] for end-user queries.
pub async fn run(
    store: &PostgresSchedulesProjection,
    command: GetSchedule,
) -> Result<Option<Schedule>, SchedulerError> {
    let Some(projection) = store.get_projection(&command.id).await? else {
        return Ok(None);
    };

    schedule_from_view(&projection).map(Some)
}

/// Returns only the verified owner's schedule. Foreign ids and rows whose
/// embedded identifier disagrees with the key are indistinguishable from absence.
pub async fn run_for_owner(
    store: &PostgresSchedulesProjection,
    owner: crate::ScheduleOwner,
    command: GetSchedule,
) -> Result<Option<Schedule>, SchedulerError> {
    if !owner.owns_key(&command.id.storage_key()) {
        return Ok(None);
    }
    let id = command.id.to_string();
    Ok(run(store, command).await?.filter(|row| row.id == id))
}
