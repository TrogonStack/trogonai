use async_nats::{Client, jetstream::kv};
use trogon_decider_nats_server::SubjectPrefix;

pub struct ScheduleQueryHost;

impl ScheduleQueryHost {
    pub async fn subscribe(_: Client, _: SubjectPrefix, _: kv::Store) -> Result<Self, async_nats::SubscribeError> {
        Ok(Self)
    }

    pub async fn serve(self) -> Result<(), async_nats::PublishError> {
        Ok(())
    }
}
