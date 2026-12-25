pub(crate) mod attachments;
pub(crate) mod connector_locations;

use crate::{Store, board_id, thread_id};
use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{
    self,
    consumer::{DeliverPolicy, pull},
    kv,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    board::{BoardEvent, BoardEventCase, ChannelPath},
    thread::{ThreadChangeCase, ThreadEvent},
};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use trogon_decider::{EventData, EventDecode};
use trogon_decider_nats::{
    CheckpointSequence, ProjectionApply, ProjectionCheckpointStore, Projector, TROGON_EVENT_TYPE, ensure_bucket,
};
use trogon_decider_runtime::StreamEvent;
use trogon_nats::jetstream::ReadConsumer;

#[derive(Clone)]
pub struct Lookups {
    pub(crate) store: Store,
    pub(crate) buckets: LookupBuckets,
}

#[derive(Clone)]
pub(crate) struct LookupBuckets {
    pub(crate) messages: kv::Store,
    pub(crate) threads: kv::Store,
    pub(crate) channels: kv::Store,
    pub(crate) actors: kv::Store,
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub(crate) struct ProjectionError(#[from] anyhow::Error);

pub(crate) fn component(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(value.as_bytes())
}

pub(crate) fn dimension(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(value.as_bytes()))
}

pub(crate) fn posted(event: &ThreadEvent) -> bool {
    matches!(
        event.change().and_then(|change| change.case()),
        Some(ThreadChangeCase::Posted(_) | ThreadChangeCase::TaskCreated(_))
    )
}

pub(crate) async fn bucket(js: &jetstream::Context, name: &str) -> Result<kv::Store> {
    Ok(ensure_bucket(
        js,
        kv::Config {
            bucket: name.into(),
            history: 1,
            ..Default::default()
        },
    )
    .await?)
}

// Each key records its first observation. Replaying after a crash can safely write it again.
pub(crate) async fn observe(bucket: &kv::Store, key: String, seq: u64) -> Result<()> {
    match bucket.create(key, seq.to_be_bytes().to_vec().into()).await {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn sequence(value: &[u8]) -> Result<u64> {
    Ok(u64::from_be_bytes(
        value.try_into().context("invalid projection coordinate")?,
    ))
}

pub(crate) struct Checkpoint<'a> {
    pub(crate) bucket: &'a kv::Store,
    pub(crate) key: String,
    pub(crate) replay_all: bool,
}

async fn observe_latest(bucket: &kv::Store, key: &str, seq: u64) -> Result<()> {
    loop {
        let entry = bucket.entry(key).await?;
        let revision = if let Some(entry) = entry {
            if entry.operation == kv::Operation::Put && sequence(&entry.value)? >= seq {
                return Ok(());
            }
            entry.revision
        } else {
            0
        };
        match bucket.update(key, seq.to_be_bytes().to_vec().into(), revision).await {
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

impl Checkpoint<'_> {
    async fn advance(&self, seq: u64) -> Result<()> {
        observe_latest(self.bucket, &self.key, seq).await
    }
}

impl ProjectionCheckpointStore for Checkpoint<'_> {
    type Error = ProjectionError;
    async fn load(&self) -> Result<CheckpointSequence, Self::Error> {
        if self.replay_all {
            return Ok(CheckpointSequence::NONE);
        }
        let value = self.bucket.get(&self.key).await.map_err(anyhow::Error::from)?;
        Ok(CheckpointSequence::new(
            value.as_deref().map(sequence).transpose()?.unwrap_or(0),
        ))
    }
    async fn save(&self, seq: CheckpointSequence) -> Result<(), Self::Error> {
        Ok(self.advance(seq.as_u64()).await?)
    }
}

struct Apply<'a> {
    index: &'a Lookups,
    board: &'a str,
}

impl ProjectionApply for Apply<'_> {
    type Error = ProjectionError;
    async fn apply(&mut self, event: StreamEvent) -> Result<CheckpointSequence, Self::Error> {
        self.index.index(self.board, &event).await?;
        Ok(event.stream_position.into())
    }
}

impl Lookups {
    pub async fn open(store: &Store) -> Result<Self> {
        let buckets = store
            .lookup_buckets
            .get_or_try_init(|| async {
                let js = store.js.clone();
                tokio::spawn(async move {
                    let (messages, threads, channels, actors) = tokio::try_join!(
                        Box::pin(bucket(&js, "board-messages")),
                        Box::pin(bucket(&js, "board-threads")),
                        Box::pin(bucket(&js, "board-channels")),
                        Box::pin(bucket(&js, "board-actors"))
                    )?;
                    Ok::<_, anyhow::Error>(LookupBuckets {
                        messages,
                        threads,
                        channels,
                        actors,
                    })
                })
                .await?
            })
            .await?;
        Ok(Self {
            store: store.clone(),
            buckets: buckets.clone(),
        })
    }

    pub async fn catch_up(&self, board: &str) -> Result<()> {
        self.replay(board, false).await
    }

    pub async fn rebuild(&self, board: &str) -> Result<()> {
        self.replay(board, true).await
    }

    async fn replay(&self, board: &str, replay_all: bool) -> Result<()> {
        board_id(board)?;
        let checkpoint = Checkpoint {
            bucket: &self.store.snapshots,
            key: format!("board.lookups.v4.{board}"),
            replay_all,
        };
        Projector::new(self.store.stream().clone(), "board-lookups", checkpoint)
            .with_filter_subject(format!("trogonai.board.v1.events.{board}.*.*"))
            .catch_up(Apply { index: self, board })
            .await?;
        Ok(())
    }

    async fn index(&self, board: &str, stored: &StreamEvent) -> Result<()> {
        if crate::fences::is_issue_fence(&stored.event.r#type) {
            return Ok(());
        }
        let seq = stored.stream_position.as_u64();
        if let Some(BoardEventCase::ChannelCreated(event)) = stored
            .decode::<BoardEvent>()?
            .into_decoded()
            .and_then(|event| event.event)
        {
            let path = ChannelPath::try_from(event.path.as_option().context("channel event missing path")?)?;
            observe(
                &self.buckets.channels,
                format!("v2.{board}.{}", dimension(path.as_str())),
                seq,
            )
            .await?;
        } else if let Some(event) = stored.decode::<ThreadEvent>()?.into_decoded() {
            let channel = dimension(&event.channel);
            thread_id(&event.thread_id)?;
            let actor_key = format!("v3.{board}.{}.{channel}.{}", dimension(&event.actor), event.thread_id);
            if event.actor_profile().is_some() {
                observe_latest(&self.buckets.actors, &actor_key, seq).await?;
            } else {
                observe(&self.buckets.actors, actor_key, seq).await?;
            }
            for (actor, _) in event
                .message()
                .into_iter()
                .flat_map(|message| message.mentioned_profiles())
            {
                let key = format!("v3.{board}.{}.{channel}.{}", dimension(actor), event.thread_id);
                observe_latest(&self.buckets.actors, &key, seq).await?;
            }
            if posted(&event) {
                observe(
                    &self.buckets.messages,
                    format!(
                        "{board}.{}",
                        component(event.message().map_or("", |message| message.id.as_str()))
                    ),
                    seq,
                )
                .await?;
                if event.message().is_some_and(|message| message.id == event.thread_id) {
                    observe(
                        &self.buckets.threads,
                        format!("v2.{board}.{channel}.{}", event.thread_id),
                        seq,
                    )
                    .await?;
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn thread_event(&self, board: &str, seq: u64) -> Result<ThreadEvent> {
        self.store.thread_event(board, seq).await
    }
}

impl Store {
    async fn thread_event(&self, board: &str, seq: u64) -> Result<ThreadEvent> {
        let record = self.stream().get_raw_message(seq).await?;
        let header = record
            .headers
            .get(TROGON_EVENT_TYPE)
            .context("projection target lacks event type")?;
        let event = ThreadEvent::decode(EventData::new(header.as_str(), &record.payload))?
            .into_decoded()
            .context("projection target is not a thread event")?;
        thread_id(&event.thread_id)?;
        ensure!(
            record.subject.as_str() == format!("trogonai.board.v1.events.{board}.thread.{}", event.thread_id),
            "projection target is outside the board"
        );
        Ok(event)
    }
}

pub(crate) async fn rows(bucket: &kv::Store, prefix: &str, limit: usize) -> Result<Vec<(String, u64)>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let prefix = format!("{}{prefix}.", bucket.prefix);
    let consumer = bucket
        .stream
        .create_consumer(pull::OrderedConfig {
            filter_subject: format!("{prefix}>"),
            deliver_policy: DeliverPolicy::LastPerSubject,
            ..Default::default()
        })
        .await?;
    let count = consumer.cached_info().num_pending.min(limit as u64);
    let _finished = ReadConsumer::new(&bucket.stream, &consumer.cached_info().name);
    let mut messages = consumer.messages().await?;
    let mut rows = Vec::new();
    for _ in 0..count {
        let row = messages.next().await.context("lookup consumer ended")??;
        let key = row
            .subject
            .as_str()
            .strip_prefix(&prefix)
            .context("KV key outside projected prefix")?;
        if !row.payload.is_empty() {
            rows.push((key.to_owned(), sequence(&row.payload)?));
        }
    }
    Ok(rows)
}
