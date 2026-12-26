use async_nats::jetstream::kv;

#[cfg(feature = "postgres")]
use crate::PostgresSchedulesProjection;
use crate::queries::read_model::Schedule;
use crate::{GetSchedule, ScheduleOwner, SchedulerError, get_schedule_for_owner, list_schedules_for_owner};

/// Where [`ScheduleQueryHost`](super::ScheduleQueryHost) reads schedules from.
/// Callers cannot tell which one answered.
#[derive(Clone)]
pub enum ScheduleReadModel {
    NatsKv(Box<kv::Store>),
    #[cfg(feature = "postgres")]
    Postgres(PostgresSchedulesProjection),
}

impl ScheduleReadModel {
    pub(super) async fn get(
        &self,
        owner: ScheduleOwner,
        query: GetSchedule,
    ) -> Result<Option<Schedule>, SchedulerError> {
        match self {
            Self::NatsKv(bucket) => get_schedule_for_owner(bucket, owner, query).await,
            #[cfg(feature = "postgres")]
            Self::Postgres(projection) => {
                crate::projection_queries::get_schedule_for_owner(projection, owner, query).await
            }
        }
    }

    pub(super) async fn list(&self, owner: ScheduleOwner) -> Result<Vec<Schedule>, SchedulerError> {
        match self {
            Self::NatsKv(bucket) => list_schedules_for_owner(bucket.as_ref(), owner).await,
            #[cfg(feature = "postgres")]
            Self::Postgres(projection) => crate::projection_queries::list_schedules_for_owner(projection, owner).await,
        }
    }
}

impl From<kv::Store> for ScheduleReadModel {
    fn from(bucket: kv::Store) -> Self {
        Self::NatsKv(Box::new(bucket))
    }
}

#[cfg(feature = "postgres")]
impl From<PostgresSchedulesProjection> for ScheduleReadModel {
    fn from(projection: PostgresSchedulesProjection) -> Self {
        Self::Postgres(projection)
    }
}
