//! Rebuildable lookup keys. Rows contain coordinates into the log, never message content.

pub(crate) mod attachments;
pub mod comments;
mod reply;

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{
    self,
    consumer::{DeliverPolicy, pull},
    kv,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    board::{AccessContext, BoardEvent, ChannelPath, ChannelPattern, Permission},
    filter::LabelFilter,
    thread::{Message, ThreadChange, ThreadEvent},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use trogon_decider::{EventData, EventDecode};
use trogon_decider_nats::{
    CheckpointSequence, ProjectionApply, ProjectionCheckpointStore, Projector, TROGON_EVENT_TYPE, ensure_bucket,
};
use trogon_decider_runtime::StreamEvent;

use crate::{Store, board_id, feed::Cursor, thread_id};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageAnchor {
    pub thread: String,
    pub cursor: Cursor,
    pub channel: ChannelPath,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadSummary {
    pub thread: String,
    pub channel: ChannelPath,
    pub root: Message,
    pub message_count: usize,
    pub root_reactions: board_domain::conversation::ReactionActors,
}

pub struct ActorObservation {
    pub id: String,
    pub position: u64,
    pub is_workload: Option<bool>,
    pub profile: Option<board_domain::thread::ActorProfile>,
}

#[derive(Clone)]
pub struct Lookups {
    store: Store,
    buckets: LookupBuckets,
}

#[derive(Clone)]
pub(crate) struct LookupBuckets {
    messages: kv::Store,
    threads: kv::Store,
    channels: kv::Store,
    actors: kv::Store,
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
struct ProjectionError(#[from] anyhow::Error);

fn component(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(value.as_bytes())
}

fn dimension(value: &str) -> String {
    use sha2::{Digest, Sha256};
    URL_SAFE_NO_PAD.encode(Sha256::digest(value.as_bytes()))
}

fn posted(event: &ThreadEvent) -> bool {
    matches!(event.change, ThreadChange::Posted | ThreadChange::TaskCreated)
}

async fn bucket(js: &jetstream::Context, name: &str) -> Result<kv::Store> {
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
async fn observe(bucket: &kv::Store, key: String, seq: u64) -> Result<()> {
    match bucket.create(key, seq.to_be_bytes().to_vec().into()).await {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn sequence(value: &[u8]) -> Result<u64> {
    Ok(u64::from_be_bytes(
        value.try_into().context("invalid projection coordinate")?,
    ))
}

struct Checkpoint<'a> {
    bucket: &'a kv::Store,
    key: String,
    replay_all: bool,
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

impl Store {
    pub async fn resolve_thread_id(&self, board: &str, caller: &AccessContext, id: &str) -> Result<String> {
        if !id.starts_with("msg-") {
            return Ok(id.into());
        }
        let lookups = Box::pin(Lookups::open(self)).await?;
        Ok(Box::pin(lookups.message(board, caller, id))
            .await?
            .ok_or(board_domain::thread::ThreadError::NoMessage)?
            .thread)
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
            key: format!("board.lookups.v3.{board}"),
            replay_all,
        };
        Projector::new(self.store.stream().clone(), "board-lookups", checkpoint)
            .with_filter_subject(format!("board.v1.events.{board}.>"))
            .catch_up(Apply { index: self, board })
            .await?;
        Ok(())
    }

    async fn index(&self, board: &str, stored: &StreamEvent) -> Result<()> {
        let seq = stored.stream_position.as_u64();
        if let Some(BoardEvent::ChannelCreated { path }) = stored.decode::<BoardEvent>()?.into_decoded() {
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
            if event.actor_profile.is_some() {
                observe_latest(&self.buckets.actors, &actor_key, seq).await?;
            } else {
                observe(&self.buckets.actors, actor_key, seq).await?;
            }
            if posted(&event) {
                observe(
                    &self.buckets.messages,
                    format!("{board}.{}", component(&event.message.id)),
                    seq,
                )
                .await?;
                if event.message.id == event.thread_id {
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

    async fn thread_event(&self, board: &str, seq: u64) -> Result<ThreadEvent> {
        let record = self.store.stream().get_raw_message(seq).await?;
        let header = record
            .headers
            .get(TROGON_EVENT_TYPE)
            .context("projection target lacks event type")?;
        let event = ThreadEvent::decode(EventData::new(header.as_str(), &record.payload))?
            .into_decoded()
            .context("projection target is not a thread event")?;
        thread_id(&event.thread_id)?;
        ensure!(
            record.subject.as_str() == format!("board.v1.events.{board}.thread.{}", event.thread_id),
            "projection target is outside the board"
        );
        Ok(event)
    }

    pub async fn message(&self, board: &str, caller: &AccessContext, id: &str) -> Result<Option<MessageAnchor>> {
        Box::pin(self.find_message(board, caller, id)).await
    }

    async fn find_message(&self, board: &str, caller: &AccessContext, id: &str) -> Result<Option<MessageAnchor>> {
        let homes = self.message_homes(board).await?;
        let Some((seq, event)) = self.posted_message(board, &homes, id).await? else {
            return Ok(None);
        };
        let channel = event.channel.parse()?;
        let state = self.store.board_state(board).await?;
        if !state.resolve(caller, &channel).permissions.contains(&Permission::Read) {
            return Ok(None);
        }
        Ok(Some(MessageAnchor {
            thread: event.thread_id,
            cursor: Cursor::at(board, seq),
            channel,
        }))
    }

    pub(crate) async fn message_homes(&self, board: &str) -> Result<std::collections::BTreeSet<String>> {
        let mut homes = std::collections::BTreeSet::from([board.to_owned()]);
        homes.extend(self.store.incoming_transfers(board).await?.into_iter().map(|t| t.home));
        for home in &homes {
            self.catch_up(home).await?;
        }
        Ok(homes)
    }

    pub(crate) async fn posted_message(
        &self,
        board: &str,
        homes: &std::collections::BTreeSet<String>,
        id: &str,
    ) -> Result<Option<(u64, ThreadEvent)>> {
        for home in homes {
            let Some(value) = self.buckets.messages.get(format!("{home}.{}", component(id))).await? else {
                continue;
            };
            let seq = sequence(&value)?;
            let event = self.thread_event(home, seq).await?;
            if self.store.logical_issue_board(home, &event.thread_id).await?.as_deref() == Some(board) {
                ensure!(
                    event.message.id == id && posted(&event),
                    "message index points to the wrong event"
                );
                return Ok(Some((seq, event)));
            }
        }
        Ok(None)
    }

    pub async fn channels(&self, board: &str, caller: &AccessContext, candidates: usize) -> Result<Vec<ChannelPath>> {
        self.catch_up(board).await?;
        let state = self.store.board_state(board).await?;
        let mut channels = Vec::new();
        for (encoded, seq) in rows(&self.buckets.channels, &format!("v2.{board}"), candidates).await? {
            let record = self.store.stream().get_raw_message(seq).await?;
            ensure!(
                record.subject.as_str() == format!("board.v1.events.{board}.board.{board}"),
                "channel index points outside this board"
            );
            let kind = record
                .headers
                .get(TROGON_EVENT_TYPE)
                .context("channel event type missing")?;
            let Some(BoardEvent::ChannelCreated { path }) =
                BoardEvent::decode(EventData::new(kind.as_str(), &record.payload))?.into_decoded()
            else {
                anyhow::bail!("channel index points to the wrong event")
            };
            ensure!(
                dimension(path.as_str()) == encoded,
                "channel index points to the wrong channel"
            );
            if state.channels().contains(&path) && state.resolve(caller, &path).permissions.contains(&Permission::Read)
            {
                channels.push(path);
            }
        }
        Ok(channels)
    }

    /// Rebuildable candidates for channels already checked by the caller.
    pub async fn thread_candidates(
        &self,
        board: &str,
        channels: &[&ChannelPath],
    ) -> Result<std::collections::BTreeSet<String>> {
        if channels.is_empty() {
            return Ok(std::collections::BTreeSet::new());
        }
        self.catch_up(board).await?;
        let mut ids = std::collections::BTreeSet::new();
        for channel in channels {
            ids.extend(
                rows(
                    &self.buckets.threads,
                    &format!("v2.{board}.{}", dimension(channel.as_str())),
                    usize::MAX,
                )
                .await?
                .into_iter()
                .map(|(id, _)| id),
            );
        }
        ids.extend(
            self.store
                .incoming_transfers(board)
                .await?
                .into_iter()
                .filter(|transfer| channels.contains(&&transfer.channel))
                .map(|transfer| transfer.receipt.destination.id),
        );
        Ok(ids)
    }

    pub async fn threads(
        &self,
        board: &str,
        caller: &AccessContext,
        channel: &ChannelPath,
        candidates: usize,
    ) -> Result<Vec<ThreadSummary>> {
        self.search_threads(board, caller, &ChannelPattern::Exact(channel.clone()), None, candidates)
            .await
    }

    pub async fn search_threads(
        &self,
        board: &str,
        caller: &AccessContext,
        scope: &ChannelPattern,
        text: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ThreadSummary>> {
        self.search_threads_with_labels(board, caller, scope, text, &[], limit)
            .await
    }

    pub async fn search_threads_with_labels(
        &self,
        board: &str,
        caller: &AccessContext,
        scope: &ChannelPattern,
        text: Option<&str>,
        labels: &[LabelFilter],
        limit: usize,
    ) -> Result<Vec<ThreadSummary>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.catch_up(board).await?;
        let state = self.store.board_state(board).await?;
        let channels: Vec<_> = match scope {
            ChannelPattern::Exact(channel) => vec![channel],
            _ => state.channels().iter().filter(|path| scope.matches(path)).collect(),
        };
        let text = text.filter(|text| !text.is_empty()).map(str::to_lowercase);
        let filtered = text.is_some() || !labels.is_empty();
        let now_ms = labels
            .iter()
            .any(LabelFilter::is_task)
            .then(|| u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0));
        let channels: Vec<_> = channels
            .into_iter()
            .filter(|channel| state.resolve(caller, channel).permissions.contains(&Permission::Read))
            .collect();
        if channels.is_empty() {
            return Ok(Vec::new());
        }
        let transfers = self.store.incoming_transfers(board).await?;
        let mut summaries = Vec::new();
        for channel in channels {
            let mut ids: std::collections::BTreeSet<_> = rows(
                &self.buckets.threads,
                &format!("v2.{board}.{}", dimension(channel.as_str())),
                if filtered { usize::MAX } else { limit - summaries.len() },
            )
            .await?
            .into_iter()
            .map(|(id, _)| id)
            .collect();
            ids.extend(
                transfers
                    .iter()
                    .filter(|t| &t.channel == channel)
                    .map(|t| t.receipt.destination.id.clone()),
            );
            for id in ids {
                let thread = self.store.thread_state(board, &id).await?;
                let task_state = now_ms
                    .zip(thread.task.as_ref())
                    .map(|(now, task)| task.queue_state_at(now));
                if thread.channel.as_deref() == Some(channel.as_str())
                    && let Some(root) = thread.root()
                    && (!filtered
                        || thread.messages.values().any(|message| {
                            message.content.as_ref().is_some_and(|content| {
                                text.as_ref()
                                    .is_none_or(|needle| content.markdown.to_lowercase().contains(needle))
                                    && labels
                                        .iter()
                                        .all(|label| label.matches_in_thread(root, message, task_state))
                            })
                        }))
                {
                    summaries.push(ThreadSummary {
                        thread: id,
                        channel: channel.clone(),
                        root: root.clone(),
                        message_count: thread.messages.len(),
                        root_reactions: thread.conversation.reactions.get(&root.id).cloned().unwrap_or_default(),
                    });
                    if summaries.len() == limit {
                        return Ok(summaries);
                    }
                }
            }
        }
        Ok(summaries)
    }

    pub async fn actors(
        &self,
        board: &str,
        caller: &AccessContext,
        handle: Option<&str>,
        candidates: usize,
    ) -> Result<Vec<String>> {
        Ok(self
            .actor_observations(board, caller, handle, candidates)
            .await?
            .into_iter()
            .map(|actor| actor.id)
            .collect())
    }

    pub async fn actor_observations(
        &self,
        board: &str,
        caller: &AccessContext,
        handle: Option<&str>,
        candidates: usize,
    ) -> Result<Vec<ActorObservation>> {
        Box::pin(self.actor_observations_in(board, caller, handle, candidates, |_| true)).await
    }

    pub async fn actor_observations_in(
        &self,
        board: &str,
        caller: &AccessContext,
        handle: Option<&str>,
        candidates: usize,
        includes: impl Fn(&ChannelPath) -> bool,
    ) -> Result<Vec<ActorObservation>> {
        Box::pin(self.actor_observations_for_in(board, caller, handle.as_slice(), candidates, includes)).await
    }

    pub async fn actor_observations_for_in(
        &self,
        board: &str,
        caller: &AccessContext,
        handles: &[&str],
        candidates: usize,
        includes: impl Fn(&ChannelPath) -> bool,
    ) -> Result<Vec<ActorObservation>> {
        let state = self.store.board_state(board).await?;
        let mut actors = std::collections::BTreeMap::new();
        let dimensions: Vec<_> = handles.iter().map(|name| dimension(name)).collect();
        for home in self.message_homes(board).await? {
            let base = format!("v3.{home}");
            let prefixes = if dimensions.is_empty() {
                vec![base]
            } else {
                dimensions.iter().map(|name| format!("{base}.{name}")).collect()
            };
            for prefix in prefixes {
                for (key, seq) in rows(&self.buckets.actors, &prefix, candidates).await? {
                    let event = self.thread_event(&home, seq).await?;
                    ensure!(
                        format!("{prefix}.{key}")
                            == format!(
                                "v3.{home}.{}.{}.{}",
                                dimension(&event.actor),
                                dimension(&event.channel),
                                event.thread_id
                            ),
                        "actor index points to the wrong event"
                    );
                    let channel = event.channel.parse()?;
                    if includes(&channel)
                        && self
                            .store
                            .logical_issue_board(&home, &event.thread_id)
                            .await?
                            .as_deref()
                            == Some(board)
                        && state.resolve(caller, &channel).permissions.contains(&Permission::Read)
                    {
                        let rank = (event.actor_profile.is_some(), event.actor_is_workload.is_some(), seq);
                        let existing = actors.entry(event.actor).or_insert((Default::default(), None, None));
                        if rank > existing.0 {
                            *existing = (rank, event.actor_is_workload, event.actor_profile);
                        }
                    }
                }
            }
        }
        Ok(actors
            .into_iter()
            .take(candidates)
            .map(|(id, ((_, _, position), is_workload, profile))| ActorObservation {
                id,
                position,
                is_workload,
                profile,
            })
            .collect())
    }
}

async fn rows(bucket: &kv::Store, prefix: &str, limit: usize) -> Result<Vec<(String, u64)>> {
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
