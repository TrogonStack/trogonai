use anyhow::{Context, Result};
use board_domain::{
    board::{ChannelPath, Permission},
    thread::{ActorProfile, ThreadError, ThreadEvent, ThreadState},
};
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;
use trogon_decider::Evolve;
use trogon_decider_runtime::{EventDecodeOutcome, ReadFrom, ReadStreamRequest, StreamRead};
use trogonai_board_threads_proto::threads::{ConversationActionCase, TaskEventCase, ThreadChangeCase};

use crate::{
    Family, ResolveError, Store,
    access::{AccessError, Caller},
    aggregate::ReadError,
    feed::Cursor,
};

mod reaction_actor;
mod task_timeline;
use reaction_actor::ReactionActor;
pub use task_timeline::{TaskTimeline, TaskWorker};

pub struct MessageHistory {
    pub schedule: Option<crate::schedules::ScheduleOccurrence>,
    pub author_is_workload: Option<bool>,
    pub author_profile: Option<ActorProfile>,
    pub created_position: u64,
    pub created_at: DateTime<Utc>,
    pub edited_at: Option<DateTime<Utc>>,
    pub version: u64,
    pub revision: u64,
}

pub struct TaskOrigin {
    pub actor: String,
    pub actor_is_workload: Option<bool>,
    pub actor_profile: Option<ActorProfile>,
    pub position: u64,
}

type ReactionActors = BTreeMap<String, BTreeMap<String, BTreeMap<String, ReactionActor>>>;

fn recorded_at(record: &trogon_decider_runtime::StreamEvent) -> DateTime<Utc> {
    record
        .event
        .headers
        .get_str(crate::constants::ORIGINAL_RECORDED_AT)
        .and_then(|value| value.parse::<i64>().ok())
        .map(DateTime::from_timestamp_nanos)
        .unwrap_or(record.recorded_at)
}

pub struct ThreadHistory {
    pub task_origin: Option<TaskOrigin>,
    pub task_timeline: Option<TaskTimeline>,
    pub claim_actor_profile: Option<ActorProfile>,
    pub claim_actor_is_workload: Option<bool>,
    pub state: ThreadState,
    pub messages: BTreeMap<String, MessageHistory>,
    reaction_actors: ReactionActors,
    pub cursor: Cursor,
}

impl ThreadHistory {
    pub fn reaction_profile(&self, message: &str, emoji: &str, actor: &str) -> Option<&ActorProfile> {
        self.reaction_actors
            .get(message)?
            .get(emoji)?
            .get(actor)?
            .profile
            .as_ref()
    }

    pub fn reaction_actor_is_workload(&self, message: &str, emoji: &str, actor: &str) -> Option<bool> {
        self.reaction_actors.get(message)?.get(emoji)?.get(actor)?.is_workload
    }
}

fn track_reaction_actors(actors: &mut ReactionActors, event: &ThreadEvent) {
    match event.change().and_then(|change| change.case()) {
        Some(ThreadChangeCase::Collaboration(change)) => {
            match change.action.as_option().and_then(|action| action.action.as_ref()) {
                Some(ConversationActionCase::AddReaction(reaction)) => {
                    actors
                        .entry(reaction.message.clone())
                        .or_default()
                        .entry(reaction.content.clone())
                        .or_default()
                        .insert(
                            event.actor.clone(),
                            ReactionActor {
                                is_workload: event.actor_is_workload,
                                profile: event.actor_profile().cloned(),
                            },
                        );
                }
                Some(ConversationActionCase::RemoveReaction(reaction)) => {
                    if let Some(emojis) = actors.get_mut(&reaction.message) {
                        if let Some(actors) = emojis.get_mut(&reaction.content) {
                            actors.remove(&event.actor);
                            if actors.is_empty() {
                                emojis.remove(&reaction.content);
                            }
                        }
                        if emojis.is_empty() {
                            actors.remove(&reaction.message);
                        }
                    }
                }
                _ => {}
            }
        }
        Some(ThreadChangeCase::Deleted(_)) => {
            if let Some(message) = event.message() {
                actors.remove(&message.id);
            }
        }
        _ => {}
    }
}

impl Store {
    /// Read content and message version metadata at the same stream position.
    pub async fn read_thread_history(&self, board: &str, caller: &Caller, thread: &str) -> Result<ThreadHistory> {
        self.read_thread_history_through(board, caller, thread, u64::MAX).await
    }

    pub async fn thread_read_head(&self) -> Result<u64> {
        Ok(self.stream().get_info().await?.state.last_sequence)
    }

    pub fn thread_read_cursor(board: &str, position: u64) -> Cursor {
        Cursor::at(board, position)
    }

    pub fn thread_read_position(board: &str, value: &str) -> Result<u64> {
        if value == Cursor::at(board, 0).0 {
            return Ok(0);
        }
        Ok(Cursor(value.to_owned()).next_sequence(board)? - 1)
    }

    pub async fn read_thread_history_through(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
        through: u64,
    ) -> Result<ThreadHistory> {
        crate::thread_id(thread)?;
        let history = self
            .aggregate(board, Family::Thread)?
            .read_stream(ReadStreamRequest {
                stream_id: thread,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|err| match err {
                ReadError::Resolve(ResolveError::Displaced | ResolveError::Deleted) => ThreadError::NoThread.into(),
                other => anyhow::Error::from(other),
            })?;
        let mut state = ThreadState::default();
        let mut messages = BTreeMap::new();
        let mut reaction_actors = BTreeMap::new();
        let mut cursor = 0;
        let mut task_origin = None;
        let mut task_timeline: Option<TaskTimeline> = None;
        let mut profiles = BTreeMap::new();
        let mut claim_actor_profile = None;
        let mut claim_actor_is_workload = None;
        for record in history.events {
            let version = record.stream_position.as_u64();
            if version > through {
                break;
            }
            cursor = version;
            let EventDecodeOutcome::Decoded(event) = record.decode::<ThreadEvent>()? else {
                continue;
            };
            state = state.evolve(&event)?;
            track_reaction_actors(&mut reaction_actors, &event);
            if let Some(profile) = event.actor_profile() {
                profiles.insert(event.actor.clone(), profile.clone());
            }
            let task_event = event
                .change()
                .and_then(|change| change.task_event())
                .and_then(|event| event.case());
            if let Some(TaskEventCase::Claimed(claimed)) = task_event {
                let lease = claimed.lease.as_option();
                claim_actor_is_workload = lease
                    .is_some_and(|lease| lease.holder == event.actor)
                    .then_some(event.actor_is_workload)
                    .flatten();
                claim_actor_profile = event
                    .actor_profile()
                    .filter(|profile| {
                        lease.is_some_and(|lease| lease.holder == event.actor)
                            && profile.workflow_repository_id.is_some()
                    })
                    .cloned();
            } else if !state.task().is_some_and(|task| task.status().is_claimed()) {
                claim_actor_profile = None;
                claim_actor_is_workload = None;
            }
            if matches!(
                event.change().and_then(|change| change.case()),
                Some(ThreadChangeCase::TaskCreated(_) | ThreadChangeCase::TaskAttached(_))
            ) {
                task_origin = Some(TaskOrigin {
                    actor: event.actor.clone(),
                    actor_is_workload: event.actor_is_workload,
                    actor_profile: event.actor_profile().cloned(),
                    position: version,
                });
                task_timeline = state
                    .task()
                    .map(|task| TaskTimeline::created(task, recorded_at(&record)));
            } else if let Some((timeline, task)) = task_timeline.as_mut().zip(state.task()) {
                timeline.observe(&event, task, recorded_at(&record));
            }
            let Some(event_message) = event.message() else {
                continue;
            };
            let message = messages.entry(event_message.id.clone()).or_insert(MessageHistory {
                schedule: record
                    .event
                    .headers
                    .get_str("schedule")
                    .map(serde_json::from_str)
                    .transpose()?,
                author_is_workload: event.actor_is_workload,
                author_profile: event.actor_profile().cloned(),
                created_position: version,
                created_at: recorded_at(&record),
                edited_at: None,
                version,
                revision: version,
            });
            message.version = version;
            match event.change().and_then(|change| change.case()) {
                Some(ThreadChangeCase::Edited(_)) => {
                    message.edited_at = Some(recorded_at(&record));
                    message.revision = version;
                }
                Some(ThreadChangeCase::Deleted(_)) => message.revision = version,
                _ => {}
            }
        }
        let channel: ChannelPath = state.channel.as_deref().context(ThreadError::NoThread)?.parse()?;
        if !self
            .channel_access(board, &caller.access, &channel)
            .await?
            .permissions
            .contains(&Permission::Read)
        {
            return Err(AccessError::Denied.into());
        }
        if let Some(worker) = task_timeline.as_mut().and_then(|timeline| timeline.worker.as_mut()) {
            worker.profile = profiles.remove(&worker.id);
        }
        Ok(ThreadHistory {
            task_origin,
            task_timeline,
            claim_actor_profile,
            claim_actor_is_workload,
            state,
            messages,
            reaction_actors,
            cursor: Cursor::at(board, cursor),
        })
    }
}
