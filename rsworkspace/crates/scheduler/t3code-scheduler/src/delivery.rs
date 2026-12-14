use anyhow::{Result, ensure};
use async_nats::jetstream::{self, stream};
use trogon_decider_runtime::CommandPrincipal;
use trogon_nats::NatsToken;
use trogon_scheduler::command_host::SubjectAccess;

use crate::constants::{DELIVERY_FILTER, DELIVERY_STREAM};

#[cfg(test)]
mod tests;

pub(super) fn authorize(principal: &CommandPrincipal, access: SubjectAccess<'_>) -> bool {
    let SubjectAccess::Deliver(route) = access else {
        return false;
    };
    let prefix = format!("t3code.due.v1.{}.{}.", principal.kind(), principal.id());
    route
        .as_str()
        .strip_prefix(&prefix)
        .is_some_and(|task| NatsToken::new(task).is_ok())
}

pub(super) async fn provision(js: &jetstream::Context) -> Result<()> {
    let stream = js
        .get_or_create_stream(stream::Config {
            name: DELIVERY_STREAM.to_owned(),
            subjects: vec![DELIVERY_FILTER.to_owned()],
            storage: stream::StorageType::File,
            retention: stream::RetentionPolicy::Limits,
            allow_message_ttl: true,
            ..Default::default()
        })
        .await?;
    let config = &stream.cached_info().config;
    ensure!(
        config.subjects == [DELIVERY_FILTER]
            && config.storage == stream::StorageType::File
            && config.retention == stream::RetentionPolicy::Limits
            && config.allow_message_ttl
            && !config.no_ack
            && !config.sealed
            && config.subject_transform.is_none(),
        "incompatible {DELIVERY_STREAM} stream: require file storage, limits retention, per-message TTL, publish acknowledgements and {DELIVERY_FILTER}"
    );
    Ok(())
}
