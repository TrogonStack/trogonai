use serde::{Deserialize, Serialize};

use crate::store::OriginState;

pub(crate) const BATCH_SIZE: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeoutNamespace {
    Legacy { after: Option<TimerKey> },
    Scoped,
}

impl Default for TimeoutNamespace {
    fn default() -> Self {
        Self::Legacy { after: None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TimerKind {
    Promise,
    Task,
    Schedule,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TimerKey {
    kind: TimerKind,
    id: String,
}

pub(crate) fn pending(state: &OriginState) -> bool {
    matches!(state.timeout_namespace, TimeoutNamespace::Legacy { .. })
}

/// The cursor and its reconstructed registrations commit in the same CAS.
/// New requests already use scoped subjects, so inserts behind the cursor do
/// not need to be revisited. Shared legacy subjects are never purged.
pub(crate) fn migrate_batch(state: &mut OriginState, limit: usize) -> bool {
    let TimeoutNamespace::Legacy { after } = &state.timeout_namespace else {
        return false;
    };
    let after = after.clone();
    if state
        .timeouts
        .iter()
        .any(|t| t.source == crate::protocol::TimeoutSource::Migration)
    {
        return false;
    }
    state.timeouts.retain(|t| !is_legacy_subject(&t.subject));

    let mut keys = Vec::new();
    for (id, promise) in &state.promises {
        if promise.is_pending() {
            keys.push(TimerKey {
                kind: TimerKind::Promise,
                id: id.clone(),
            });
        }
    }
    for (id, task) in &state.tasks {
        if matches!(task.state.as_str(), "pending" | "acquired")
            && task.timeout_at.is_some()
            && state.promises.get(id).is_some_and(|p| p.is_pending())
        {
            keys.push(TimerKey {
                kind: TimerKind::Task,
                id: id.clone(),
            });
        }
    }
    for id in state.schedules.keys() {
        keys.push(TimerKey {
            kind: TimerKind::Schedule,
            id: id.clone(),
        });
    }
    keys.sort();
    if let Some(after) = after {
        keys.retain(|key| key > &after);
    }
    for key in keys.iter().take(limit) {
        let subject = match key.kind {
            TimerKind::Promise => crate::stream::promise_timeout_subject(&state.origin, &key.id),
            TimerKind::Task => crate::stream::task_timeout_subject(&state.origin, &key.id),
            TimerKind::Schedule => crate::stream::schedule_timeout_subject(&state.origin, &key.id),
        };
        if state.timeouts.iter().any(|t| t.subject == subject) {
            continue;
        }
        let subject = match key.kind {
            TimerKind::Promise => {
                crate::promises::append_promise_timeout(state, &key.id);
                crate::stream::promise_timeout_subject(&state.origin, &key.id)
            }
            TimerKind::Task => {
                let kind = if state.tasks[&key.id].state == "acquired" {
                    crate::protocol::TASK_TIMEOUT_TYPE_LEASE
                } else {
                    crate::protocol::TASK_TIMEOUT_TYPE_RETRY
                };
                crate::tasks::append_task_timeout(state, &key.id, kind);
                crate::stream::task_timeout_subject(&state.origin, &key.id)
            }
            TimerKind::Schedule => {
                crate::schedules::append_schedule_timeout(state, &key.id);
                crate::stream::schedule_timeout_subject(&state.origin, &key.id)
            }
        };
        if let Some(timeout) = state
            .timeouts
            .iter_mut()
            .rev()
            .find(|t| t.subject == subject && t.lease.is_none())
        {
            timeout.source = crate::protocol::TimeoutSource::Migration;
        }
    }
    state.timeout_namespace = if keys.len() <= limit {
        TimeoutNamespace::Scoped
    } else {
        TimeoutNamespace::Legacy {
            after: keys.get(limit - 1).cloned(),
        }
    };
    true
}

fn is_legacy_subject(subject: &str) -> bool {
    let tokens: Vec<_> = subject.split('.').collect();
    tokens.len() == 4
        && tokens[0] == "workflow"
        && tokens[1] == "timeouts"
        && matches!(tokens[2], "promise" | "task" | "schedule")
}
