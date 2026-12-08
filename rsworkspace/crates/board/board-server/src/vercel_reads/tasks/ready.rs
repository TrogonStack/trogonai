use std::{sync::Arc, time::Duration};

use axum::{
    Json,
    body::Bytes,
    extract::{State, rejection::BytesRejection},
};
use board_domain::{
    board::{ChannelPath, ChannelPattern, Permission, Principal},
    task::{ClaimTokenHash, TaskError, VercelTaskCommand},
    thread::{Labels, ThreadAction, ThreadError},
};
use board_runtime::{
    Store,
    access::{AccessError, Caller},
};
use http::{HeaderMap, StatusCode};
use serde::Deserialize;
use serde_json::Value;
use tokio::time::Instant;

use super::{
    ReadError, Reads, author_parts, channel_of, channel_selector,
    leases::{claim_token, duration, reply},
    lookup_error, state, visible_candidates, visible_history,
};
use crate::vercel_reads::{
    identity::bound_actor_ref,
    scope::Scope,
    writes::{
        FORBIDDEN, INVALID, authenticate_write, labels, parse_body, validates_channel, validates_labels, write_error,
    },
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    channel: String,
    #[serde(default, deserialize_with = "labels")]
    label: Labels,
    #[serde(default)]
    from: Vec<String>,
    lease: Option<f64>,
    wait: Option<f64>,
    token: Option<String>,
}

struct Queue {
    channels: ChannelPattern,
    labels: Labels,
    owners: Vec<String>,
    lease_ms: u64,
    token: String,
    token_hash: ClaimTokenHash,
}

struct Candidate {
    thread: String,
    channel: ChannelPath,
    revision: u64,
    position: u64,
    assigned: bool,
}

enum Scan {
    Claimed(Json<Value>),
    Empty,
    Changed,
}

pub(in crate::vercel_reads) async fn claim(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<Value>, ReadError> {
    let request: Request = parse_body(&body.map_err(|_| INVALID)?)?;
    let (channel, subtree) = channel_selector(&request.channel).map_err(|_| INVALID)?;
    let wait = request.wait.unwrap_or(0.0);
    if !validates_channel(channel.as_str())
        || !validates_labels(&request.label)
        || !(0.0..=300.0).contains(&wait)
        || request.from.len() > 32
    {
        return Err(INVALID);
    }
    if request.from.iter().any(|owner| {
        owner.encode_utf16().count() > 256
            || owner.chars().any(|ch| ch.is_whitespace() || ch.is_control())
            || !owner
                .split_once(':')
                .is_some_and(|(source, id)| !source.is_empty() && !id.is_empty())
    }) {
        return Err(ReadError(
            StatusCode::BAD_REQUEST,
            "invalid_from",
            "name each owner by principal ID",
        ));
    }
    let token = claim_token(request.token)?;
    let queue = Queue {
        channels: if subtree {
            ChannelPattern::Subtree(channel)
        } else {
            ChannelPattern::Exact(channel)
        },
        labels: request.label,
        owners: request.from,
        lease_ms: duration(request.lease)?,
        token_hash: ClaimTokenHash::from_secret(&token),
        token,
    };
    let deadline = Instant::now() + Duration::from_secs_f64(wait);
    let mut pause = Duration::from_millis(100);
    let mut revisits = 0;
    loop {
        let (caller, scope) = authenticate_write(&reads, headers.clone()).await?;
        match queue.scan(&reads, &caller, scope.as_ref()).await? {
            Scan::Claimed(claimed) => return Ok(claimed),
            Scan::Changed if revisits < 4 => {
                revisits += 1;
                continue;
            }
            Scan::Changed | Scan::Empty => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Ok(Json(super::super::wire::encode(super::super::wire::TaskResponse {
                        task: Option::<Value>::None,
                    })?));
                }
                tokio::time::sleep(pause.min(remaining)).await;
                pause = (pause * 2).min(Duration::from_secs(1));
                revisits = 0;
            }
        }
    }
}

impl Queue {
    async fn scan(&self, reads: &Reads, caller: &Caller, scope: Option<&Scope>) -> Result<Scan, ReadError> {
        let store = &reads.gateway.store;
        let board = &reads.board;
        let (policy, head) =
            tokio::try_join!(store.board_state(board), store.thread_read_head()).map_err(|_| ReadError::UNAVAILABLE)?;
        let rights_at = |path: &ChannelPath| {
            let mut rights = policy.resolve(&caller.access, path).permissions;
            if let Some(scope) = scope {
                let cap = scope.permissions_for_channel(path);
                rights.retain(|right| cap.contains(right));
            }
            rights
        };
        let may_label = |path: &ChannelPath| {
            let rights = rights_at(path);
            rights.contains(&Permission::Read) && rights.contains(&Permission::Label)
        };
        if let ChannelPattern::Exact(channel) = &self.channels {
            if !may_label(channel) {
                return Err(FORBIDDEN);
            }
        } else {
            let summary = policy.access_summary(&caller.access);
            let can_label = match scope {
                Some(scope) => scope
                    .summary(summary)?
                    .values()
                    .any(|rights| rights.contains(&Permission::Read) && rights.contains(&Permission::Label)),
                None => summary
                    .values()
                    .any(|rights| rights.contains(&Permission::Read) && rights.contains(&Permission::Label)),
            };
            if !can_label {
                return Err(FORBIDDEN);
            }
        }
        let channels: Vec<_> = policy
            .channels()
            .iter()
            .filter(|path| self.channels.matches(path) && may_label(path))
            .collect();
        let actor = caller.actor();
        let (principal, _) = author_parts(&actor);
        let mut candidates = Vec::new();
        for thread in visible_candidates(store, board, &channels).await? {
            let Some(history) = visible_history(store, board, caller, &thread, head).await? else {
                continue;
            };
            let (Some(root), Some(task), Some(origin)) =
                (history.state.root(), history.state.task(), history.task_origin.as_ref())
            else {
                continue;
            };
            if history.state.task_quarantine.is_set()
                || root.is_deleted()
                || state(&history) != Some("ready")
                || task.workload_only() && !matches!(caller.access.principal, Principal::Workload(_))
            {
                continue;
            }
            let channel = channel_of(&history.state)?;
            if !self.channels.matches(&channel)
                || !may_label(&channel)
                || history.state.conversation.locked && !rights_at(&channel).contains(&Permission::Manage)
                || !self.labels.iter().all(|(key, value)| {
                    if key == "board.task" {
                        value == "ready"
                    } else {
                        root.labels.get(key) == Some(value)
                    }
                })
            {
                continue;
            }
            let (owner, _) = author_parts(&origin.actor);
            let assigned = task.assignee() == Some(actor.as_str()) && owner == principal;
            let public_actor = bound_actor_ref(
                reads,
                &origin.actor,
                origin.actor_is_workload,
                origin.actor_profile.as_ref(),
            );
            let (public_owner, _) = author_parts(&public_actor);
            if assigned
                || (task.assignee().is_none()
                    && (owner == principal
                        || self
                            .owners
                            .iter()
                            .any(|allowed| allowed == &owner || allowed == &public_owner)))
            {
                candidates.push(Candidate {
                    thread,
                    channel,
                    revision: root.revision,
                    position: origin.position,
                    assigned,
                });
            }
        }
        candidates.sort_unstable_by_key(|candidate| (!candidate.assigned, candidate.position));
        for candidate in candidates {
            let writer = scope.map_or_else(|| caller.clone(), |scope| scope.for_channel(caller, &candidate.channel));
            let action = ThreadAction::VercelTask {
                command: VercelTaskCommand::Claim {
                    lease_ms: self.lease_ms,
                    token_hash: self.token_hash.clone(),
                    if_revision: Some(candidate.revision),
                },
                now_ms: 0,
            };
            let receipt =
                match Box::pin(store.write_vercel_message(board, &writer, &candidate.thread, None, action)).await {
                    Ok(receipt) => receipt,
                    Err(error) => {
                        if error
                            .chain()
                            .any(|cause| matches!(cause.downcast_ref::<AccessError>(), Some(AccessError::Denied)))
                        {
                            continue;
                        }
                        if error.chain().any(|cause| {
                            matches!(
                                cause.downcast_ref::<ThreadError>(),
                                Some(
                                    ThreadError::RevisionConflict
                                        | ThreadError::HistoricalRootConflict { .. }
                                        | ThreadError::Locked
                                        | ThreadError::Deleted
                                        | ThreadError::NoThread
                                        | ThreadError::NoMessage
                                        | ThreadError::NoTask
                                        | ThreadError::Task(
                                            TaskError::ClaimHeld
                                                | TaskError::ClaimAssigned
                                                | TaskError::ClaimWaiting
                                                | TaskError::ClaimBlocked
                                                | TaskError::ClaimFinished
                                        )
                                )
                            )
                        }) {
                            return Ok(Scan::Changed);
                        }
                        return Err(write_error(error));
                    }
                };
            let position = Store::thread_read_position(board, &receipt.cursor.0).map_err(|_| ReadError::UNAVAILABLE)?;
            let history = store
                .read_thread_history_through(board, &writer, &candidate.thread, position)
                .await
                .map_err(lookup_error)?;
            return reply(
                reads,
                (caller, scope),
                &candidate.thread,
                &history,
                receipt.lease.as_ref(),
                Some(self.token.clone()),
                false,
            )
            .await
            .map(Scan::Claimed);
        }
        Ok(Scan::Empty)
    }
}
