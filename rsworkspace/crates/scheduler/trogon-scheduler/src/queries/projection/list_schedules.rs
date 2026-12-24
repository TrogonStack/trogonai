use crate::error::SchedulerError;
use crate::projections::PostgresSchedulesProjection;
use crate::queries::ListSchedules;
use crate::queries::decode::schedule_from_view;
use crate::queries::read_model::Schedule;

/// Trusted administrative read across namespaces. Use [`run_for_owner`] for end-user queries.
pub async fn run(
    store: &PostgresSchedulesProjection,
    _command: ListSchedules,
) -> Result<Vec<Schedule>, SchedulerError> {
    list(store, None).await
}

/// Lists the verified owner's schedules, filtering namespaces in Postgres.
pub async fn run_for_owner(
    store: &PostgresSchedulesProjection,
    owner: crate::ScheduleOwner,
) -> Result<Vec<Schedule>, SchedulerError> {
    list(store, Some(owner)).await
}

async fn list(
    store: &PostgresSchedulesProjection,
    owner: Option<crate::ScheduleOwner>,
) -> Result<Vec<Schedule>, SchedulerError> {
    let projections = store.list_projections_in(owner).await?;
    let mut schedules = Vec::with_capacity(projections.len());
    for projection in &projections {
        if owner.is_some_and(|owner| !owner.owns_key(&projection.schedule_id)) {
            continue;
        }
        // One malformed projection must not suppress every other schedule in the
        // listing. Skip it with a warning; catch-up rebuilds the read model on restart.
        match schedule_from_view(projection) {
            Ok(schedule) => schedules.push(schedule),
            Err(source) => {
                tracing::warn!(schedule_id = %projection.schedule_id, %source, "skipping unreadable projected schedule during list");
            }
        }
    }

    Ok(schedules)
}
