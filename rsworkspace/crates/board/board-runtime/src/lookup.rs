//! Rebuildable lookup keys. Rows contain coordinates into the log, never message content.

pub mod comments;
pub(crate) mod reply;

use anyhow::{Context, Result, ensure};
use board_domain::{
    board::{AccessContext, BoardEvent, BoardEventCase, ChannelPath, ChannelPattern, Permission},
    filter::LabelFilter,
    thread::Message,
};
use serde::{Deserialize, Serialize};
use trogon_decider::{EventData, EventDecode};
use trogon_decider_nats::TROGON_EVENT_TYPE;

use crate::{Store, feed::Cursor};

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
    pub connector: Option<board_domain::thread::ConnectorActor>,
}

pub(crate) use crate::lookup_index::LookupBuckets;
pub use crate::lookup_index::Lookups;
use crate::lookup_index::{dimension, rows};

impl Store {
    pub async fn resolve_thread_id(&self, board: &str, caller: &AccessContext, id: &str) -> Result<String> {
        if !crate::valid_reply_id(id) {
            crate::thread_id(id)?;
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

    pub async fn channels(&self, board: &str, caller: &AccessContext, candidates: usize) -> Result<Vec<ChannelPath>> {
        self.catch_up(board).await?;
        let state = self.store.board_state(board).await?;
        let mut channels = Vec::new();
        for (encoded, seq) in rows(&self.buckets.channels, &format!("v2.{board}"), candidates).await? {
            let record = self.store.stream().get_raw_message(seq).await?;
            ensure!(
                record.subject.as_str() == format!("trogonai.board.v1.events.{board}.board.{board}"),
                "channel index points outside this board"
            );
            let kind = record
                .headers
                .get(TROGON_EVENT_TYPE)
                .context("channel event type missing")?;
            let Some(event) = BoardEvent::decode(EventData::new(kind.as_str(), &record.payload))?.into_decoded() else {
                anyhow::bail!("channel index points to the wrong event")
            };
            let Some(BoardEventCase::ChannelCreated(event)) = event.event else {
                anyhow::bail!("channel index points to the wrong event")
            };
            let path = ChannelPath::try_from(event.path.as_option().context("channel event missing path")?)?;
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
                .map(|transfer| crate::issues::discussion_id(&transfer.receipt.destination.id))
                .collect::<Result<Vec<_>>>()?,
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
                    .map(|t| crate::issues::discussion_id(&t.receipt.destination.id))
                    .collect::<Result<Vec<_>>>()?,
            );
            for id in ids {
                let thread = self.store.thread_state(board, &id).await?;
                let task_state = now_ms.zip(thread.task()).map(|(now, task)| task.queue_state_at(now));
                if thread.channel.as_deref() == Some(channel.as_str())
                    && let Some(root) = thread.root()
                    && (!filtered
                        || thread.messages().any(|message| {
                            message.content.as_option().is_some_and(|content| {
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
                        root_reactions: thread
                            .conversation()
                            .reactions
                            .iter()
                            .find(|saved| saved.message_id == root.id)
                            .map(|saved| {
                                saved
                                    .reactions
                                    .iter()
                                    .map(|entry| {
                                        (
                                            entry.content.clone(),
                                            entry
                                                .actors
                                                .as_option()
                                                .map(|actors| actors.values.iter().cloned().collect())
                                                .unwrap_or_default(),
                                        )
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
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
                    let row_key = format!("{prefix}.{key}");
                    let event_actor_key = |actor: &str| {
                        format!(
                            "v3.{home}.{}.{}.{}",
                            dimension(actor),
                            dimension(&event.channel),
                            event.thread_id
                        )
                    };
                    let message = event.message().context("thread event is missing its message")?;
                    let imported = message.sync_import.as_option();
                    let (actor_id, is_workload, profile, connector) = if row_key == event_actor_key(&event.actor) {
                        let connector = event.connector_actor().cloned().or_else(|| {
                            imported
                                .filter(|_| event.actor == message.author)
                                .and_then(|metadata| metadata.author.as_option())
                                .cloned()
                        });
                        (
                            event.actor.clone(),
                            event.actor_is_workload,
                            event.actor_profile().cloned(),
                            connector,
                        )
                    } else {
                        let (actor, details) = message
                            .mentioned_profiles()
                            .into_iter()
                            .find(|(actor, _)| row_key == event_actor_key(actor))
                            .context("actor index points to the wrong event")?;
                        (
                            actor.clone(),
                            Some(true),
                            Some(details.profile().clone()),
                            Some(details.clone()),
                        )
                    };
                    let channel = event.channel.parse()?;
                    if includes(&channel)
                        && self
                            .store
                            .logical_content_board(&home, &event.thread_id)
                            .await?
                            .as_deref()
                            == Some(board)
                        && state.resolve(caller, &channel).permissions.contains(&Permission::Read)
                    {
                        let rank = (profile.is_some(), is_workload.is_some(), seq);
                        let existing = actors.entry(actor_id).or_insert((Default::default(), None, None, None));
                        if rank > existing.0 {
                            *existing = (rank, is_workload, profile, connector);
                        }
                    }
                }
            }
        }
        Ok(actors
            .into_iter()
            .take(candidates)
            .map(
                |(id, ((_, _, position), is_workload, profile, connector))| ActorObservation {
                    id,
                    position,
                    is_workload,
                    profile,
                    connector,
                },
            )
            .collect())
    }
}
