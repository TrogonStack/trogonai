use async_nats::jetstream::{self, kv};

use crate::error::SchedulerError;
use crate::{
    kv::{get_or_create_command_snapshot_bucket, get_or_create_events_stream},
    nats::validate_events_stream,
    projections::{catch_up_schedules_read_model, storage::get_or_create_schedules_bucket},
};

use super::event_store::EventStore;
use crate::processor::execution::wakeup::{
    DurableRRuleWakeupProcessor,
    journal::{JetStreamWakeupJournal, WakeupJournalError},
};

#[derive(Clone)]
pub struct Store {
    pub event_store: EventStore,
    pub schedules_bucket: kv::Store,
}

impl Store {
    pub async fn durable_wakeup_processor(
        &self,
    ) -> Result<DurableRRuleWakeupProcessor<EventStore, JetStreamWakeupJournal>, WakeupJournalError> {
        let journal = JetStreamWakeupJournal::open(self.event_store.as_jetstream()).await?;
        Ok(DurableRRuleWakeupProcessor::new(self.event_store.clone(), journal))
    }
}

pub async fn connect_store(nats: async_nats::Client) -> Result<Store, SchedulerError> {
    let js = jetstream::new(nats);
    let schedules_bucket = get_or_create_schedules_bucket(&js).await?;
    let command_snapshot_bucket = get_or_create_command_snapshot_bucket(&js).await?;
    let events_stream = get_or_create_events_stream(&js).await?;
    validate_events_stream(&events_stream)?;
    catch_up_schedules_read_model(&js).await?;
    Ok(Store {
        event_store: EventStore::new(js, events_stream, command_snapshot_bucket, schedules_bucket.clone()),
        schedules_bucket,
    })
}
