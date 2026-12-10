use anyhow::{Context, Result, ensure};
use board_domain::thread::{ConnectorTargetKind, ThreadChangeCase, ThreadEvent};
use serde::Serialize;
use trogonai_proto::board::threads::ConnectorDeliveryActionCase;

use trogon_decider_nats::{CheckpointSequence, ProjectionApply, Projector};
use trogon_decider_runtime::StreamEvent;

use super::{Checkpoint, ProjectionError, dimension, observe, observe_latest, sequence};
use crate::{Store, board_id, constants::ORIGINAL_RECORDED_AT};

#[derive(Clone, Copy, Eq, PartialEq, Serialize)]
pub(crate) enum Location<'a> {
    Thread(&'a str),
    Message(&'a str, &'a str),
    GroupMessage(&'a str, &'a str),
    ChannelMessage(&'a str, &'a str),
}

impl Location<'_> {
    pub(crate) fn thread(&self) -> &str {
        match self {
            Self::Thread(thread)
            | Self::Message(thread, _)
            | Self::GroupMessage(thread, _)
            | Self::ChannelMessage(thread, _) => thread,
        }
    }

    fn index_key(&self, board: &str, actor: &str) -> Result<String> {
        let identity = serde_json::to_string(&(actor, self))?;
        Ok(format!("connector.{board}.{}", dimension(&identity)))
    }
}

pub(crate) fn locations(event: &ThreadEvent) -> Vec<Location<'_>> {
    if event.actor_is_workload != Some(true) {
        return Vec::new();
    }
    match event.change().and_then(|change| change.case()) {
        Some(ThreadChangeCase::Posted(_)) => {
            let Some(message) = event.message() else {
                return Vec::new();
            };
            if let Some(origin) = message
                .sync_import
                .as_option()
                .and_then(|metadata| metadata.origin.as_option())
            {
                let mut locations = vec![
                    Location::Thread(origin.thread()),
                    Location::Message(origin.subthread().unwrap_or(origin.thread()), origin.message()),
                    Location::GroupMessage(origin.thread(), origin.message()),
                ];
                if let Some(channel) = origin.channel() {
                    locations.push(Location::ChannelMessage(channel, origin.message()));
                }
                locations
            } else if let Some(origin) = message
                .slack_origin
                .as_option()
                .and_then(|metadata| metadata.origin.as_option())
            {
                vec![Location::ChannelMessage(&origin.channel, &origin.message)]
            } else {
                Vec::new()
            }
        }
        Some(ThreadChangeCase::ConnectorDelivery(change)) => {
            let Some(delivery) = change.delivery.as_option() else {
                return Vec::new();
            };
            match delivery.action() {
                Some(ConnectorDeliveryActionCase::Thread(thread))
                    if thread.target_kind.as_known() == Some(ConnectorTargetKind::Thread) =>
                {
                    vec![Location::Thread(delivery.target().as_str())]
                }
                Some(ConnectorDeliveryActionCase::Message(message)) => {
                    message.external.as_option().map_or_else(Vec::new, |external| {
                        vec![
                            Location::Thread(external.thread().as_str()),
                            Location::Message(external.thread().as_str(), external.message()),
                        ]
                    })
                }
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

fn actor_owner(actor: &str) -> &str {
    actor.split_once('+').map_or(actor, |(owner, _)| owner)
}

struct Apply<'a> {
    bucket: &'a async_nats::jetstream::kv::Store,
    board: &'a str,
}

impl ProjectionApply for Apply<'_> {
    type Error = ProjectionError;

    async fn apply(&mut self, stored: StreamEvent) -> Result<CheckpointSequence, Self::Error> {
        // Copied history keeps its original board's claims.
        if stored.event.headers.get_str(ORIGINAL_RECORDED_AT).is_none()
            && let Some(event) = stored
                .decode::<ThreadEvent>()
                .map_err(anyhow::Error::from)?
                .into_decoded()
        {
            let seq = stored.stream_position.as_u64();
            for location in locations(&event) {
                let actor_header = stored.event.headers.get_str("actor");
                let legacy_channel_alias = actor_header.is_none()
                    && matches!(location, Location::ChannelMessage(..))
                    && event.message().is_some_and(|message| message.slack_origin.is_set());
                if actor_header != Some(event.actor.as_str()) && !legacy_channel_alias {
                    return Err(anyhow::anyhow!("connector location has no matching actor header").into());
                }
                let key = location.index_key(self.board, actor_owner(&event.actor))?;
                // Sibling subthreads can reuse a message ID. The group alias tracks the most recent post.
                if matches!(location, Location::GroupMessage(..) | Location::ChannelMessage(..)) {
                    observe_latest(self.bucket, &key, seq).await?;
                } else {
                    observe(self.bucket, key, seq).await?;
                }
            }
        }
        Ok(stored.stream_position.into())
    }
}

impl Store {
    pub(crate) async fn catch_up_connector_locations(&self, board: &str) -> Result<()> {
        board_id(board)?;
        let checkpoint = Checkpoint {
            bucket: &self.snapshots,
            key: format!("connector-checkpoint.v2.{board}"),
            replay_all: false,
        };
        Box::pin(
            Projector::new(self.stream().clone(), "board-connector-locations", checkpoint)
                .with_filter_subject(format!("trogonai.board.v1.events.{board}.thread.*"))
                .catch_up(Apply {
                    bucket: &self.snapshots,
                    board,
                }),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn connector_location(
        &self,
        board: &str,
        actor: &str,
        location: Location<'_>,
    ) -> Result<Option<(String, String)>> {
        let key = location.index_key(board, actor)?;
        let Some(stored) = self.snapshots.get(key).await? else {
            return Ok(None);
        };
        let event = Box::pin(self.thread_event(board, sequence(&stored)?)).await?;
        ensure!(
            actor_owner(&event.actor) == actor && locations(&event).contains(&location),
            "connector location points to a different thread event"
        );
        let message = event.message().context("connector event lacks its message")?.id.clone();
        Ok(Some((event.thread_id, message)))
    }
}
