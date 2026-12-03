use anyhow::{Context, Result};
use board_domain::{
    board::{ChannelPath, Permission},
    conversation::ConversationAction,
    task::{TaskEvent, TaskStatus},
    thread::{ActorProfile, ThreadChange, ThreadError, ThreadEvent, ThreadState},
};
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;
use trogon_decider::Evolve;
use trogon_decider_runtime::{EventDecodeOutcome, ReadFrom, ReadStreamRequest, StreamRead};

use crate::{
    Family, ResolveError, Store,
    access::{AccessError, Caller},
    aggregate::ReadError,
    feed::Cursor,
};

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
    pub actor_profile: Option<ActorProfile>,
    pub position: u64,
}

type ReactionProfiles = BTreeMap<String, BTreeMap<String, BTreeMap<String, ActorProfile>>>;

pub struct ThreadHistory {
    pub task_origin: Option<TaskOrigin>,
    pub claim_actor_profile: Option<ActorProfile>,
    pub state: ThreadState,
    pub messages: BTreeMap<String, MessageHistory>,
    reaction_profiles: ReactionProfiles,
    pub cursor: Cursor,
}

impl ThreadHistory {
    pub fn reaction_profile(&self, message: &str, emoji: &str, actor: &str) -> Option<&ActorProfile> {
        self.reaction_profiles.get(message)?.get(emoji)?.get(actor)
    }
}

fn track_reaction_profiles(profiles: &mut ReactionProfiles, event: &ThreadEvent) {
    match &event.change {
        ThreadChange::Collaboration(ConversationAction::AddReaction { message, content }) => {
            if let Some(profile) = &event.actor_profile
                && profile.workflow_repository_id.is_some()
            {
                profiles
                    .entry(message.clone())
                    .or_default()
                    .entry(content.clone())
                    .or_default()
                    .insert(event.actor.clone(), profile.clone());
            }
        }
        ThreadChange::Collaboration(ConversationAction::RemoveReaction { message, content }) => {
            if let Some(emojis) = profiles.get_mut(message) {
                if let Some(actors) = emojis.get_mut(content) {
                    actors.remove(&event.actor);
                    if actors.is_empty() {
                        emojis.remove(content);
                    }
                }
                if emojis.is_empty() {
                    profiles.remove(message);
                }
            }
        }
        ThreadChange::Deleted => {
            profiles.remove(&event.message.id);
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
                ReadError::Resolve(ResolveError::Displaced) => ThreadError::NoThread.into(),
                other => anyhow::Error::from(other),
            })?;
        let mut state = ThreadState::default();
        let mut messages = BTreeMap::new();
        let mut reaction_profiles = BTreeMap::new();
        let mut cursor = 0;
        let mut task_origin = None;
        let mut claim_actor_profile = None;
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
            track_reaction_profiles(&mut reaction_profiles, &event);
            if let ThreadChange::Task(TaskEvent::Claimed { lease }) = &event.change {
                claim_actor_profile = event
                    .actor_profile
                    .as_ref()
                    .filter(|profile| lease.holder == event.actor && profile.workflow_repository_id.is_some())
                    .cloned();
            } else if !matches!(
                state.task.as_ref().map(|task| task.status()),
                Some(TaskStatus::Claimed { .. })
            ) {
                claim_actor_profile = None;
            }
            if matches!(event.change, ThreadChange::TaskCreated | ThreadChange::TaskAttached) {
                task_origin = Some(TaskOrigin {
                    actor: event.actor.clone(),
                    actor_profile: event.actor_profile.clone(),
                    position: version,
                });
            }
            let message = messages.entry(event.message.id).or_insert(MessageHistory {
                schedule: record
                    .event
                    .headers
                    .get_str("schedule")
                    .map(serde_json::from_str)
                    .transpose()?,
                author_is_workload: event.actor_is_workload,
                author_profile: event.actor_profile,
                created_position: version,
                created_at: record.recorded_at,
                edited_at: None,
                version,
                revision: version,
            });
            message.version = version;
            match event.change {
                ThreadChange::Edited => {
                    message.edited_at = Some(record.recorded_at);
                    message.revision = version;
                }
                ThreadChange::Deleted => message.revision = version,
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
        Ok(ThreadHistory {
            task_origin,
            claim_actor_profile,
            state,
            messages,
            reaction_profiles,
            cursor: Cursor::at(board, cursor),
        })
    }
}
