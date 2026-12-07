pub(super) mod batch;
pub(super) mod leases;
pub(super) mod ready;

use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State, rejection::BytesRejection},
};
use board_domain::{
    board::{ChannelPath, Permission, Principal},
    task::{ClaimTokenHash, TaskError, TaskExt, VercelInitialClaim, VercelTaskStart, valid_vercel_assignee},
    thread::{ActorProfile, Labels, ThreadAction, ThreadError, VercelTaskRoot},
};
use board_runtime::{
    Store,
    access::Caller,
    attachments::{ATTACHMENTS_PER_MESSAGE_LIMIT, AttachmentClaims, valid_attachment_id},
    thread_history::ThreadHistory,
};
use chrono::{DateTime, SecondsFormat, Utc};
use http::{HeaderMap, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use trogonai_proto::board::threads::TaskStatusCase;
use std::{borrow::Cow, collections::BTreeSet, sync::Arc};

use super::{
    ReadError, Reads, authenticate_scoped, author_parts,
    identity::{bound_actor_ref, refresh_message_authors},
    lists::{
        bound_author_matches, channel_selector, parse_label_query, summary, summary_messages, visible_candidates,
        visible_history,
    },
    load_block_reader, lookup_error, mentions, message_view,
    scope::{Scope, channel_of},
    writes::{
        FORBIDDEN, INVALID, authenticate_write, canonical_client_id, parse_body, parse_content, present, resolve,
        validates_channel, validates_labels, write_error,
    },
};

use crate::vercel_reads::constants::{
    TASKS_ALREADY_A_TASK as ALREADY_A_TASK, TASKS_INVALID_NEEDS as INVALID_NEEDS, TASKS_NEEDS_MAX as NEEDS_MAX,
    TASKS_NOT_A_TASK as NOT_A_TASK, TASKS_STATES as STATES,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Create {
    #[serde(default, deserialize_with = "present")]
    channel: Option<String>,
    #[serde(default, deserialize_with = "present")]
    re: Option<String>,
    #[serde(default, deserialize_with = "present")]
    text: Option<String>,
    #[serde(default, deserialize_with = "present")]
    labels: Option<Labels>,
    #[serde(default, deserialize_with = "present")]
    no_sync: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    attachments: Option<Vec<String>>,
    #[serde(default)]
    needs: BTreeSet<String>,
    #[serde(rename = "for")]
    assignee: Option<String>,
    #[serde(default)]
    claim: bool,
    #[serde(default, deserialize_with = "present")]
    lease: Option<f64>,
    #[serde(default, deserialize_with = "present")]
    token: Option<String>,
    #[serde(default, deserialize_with = "present")]
    id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    channel: Option<String>,
    state: Option<String>,
    by: Option<String>,
    owner: Option<String>,
    #[serde(rename = "for")]
    assignee: Option<String>,
    needs: Option<String>,
    after: Option<String>,
    limit: Option<usize>,
    latest: Option<String>,
}

pub(super) async fn create(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<Value>), ReadError> {
    let (caller, scope) = authenticate_write(&reads, headers).await?;
    let mut input: Create = parse_body(&body.map_err(|_| INVALID)?)?;
    input.id = input
        .id
        .map(|id| canonical_client_id(id, &reads, &caller))
        .transpose()?;
    if !input.claim && (input.lease.is_some() || input.token.is_some()) {
        return Err(INVALID);
    }
    if input.needs.len() > NEEDS_MAX {
        return Err(INVALID);
    }
    let actor = caller.actor();
    let actor_profile = caller.actor_profile();
    let assignee = input.assignee.map(|assignee| {
        native_assignee(
            &reads,
            &actor,
            Some(matches!(caller.access.principal, Principal::Workload(_))),
            actor_profile.as_ref(),
            assignee,
        )
    });
    if assignee
        .as_deref()
        .is_some_and(|assignee| !valid_vercel_assignee(&actor, assignee))
    {
        return Err(INVALID);
    }
    let token = if input.claim {
        Some(leases::claim_token(input.token)?)
    } else {
        None
    };
    let claim = token
        .as_ref()
        .map(|token| -> Result<_, ReadError> {
            Ok(VercelInitialClaim {
                lease_ms: leases::duration(input.lease)?,
                token_hash: ClaimTokenHash::from_secret(token),
                now_ms: 0,
            })
        })
        .transpose()?;
    let mut start = VercelTaskStart {
        needs: BTreeSet::new(),
        completed: BTreeSet::new(),
        assignee,
        claim,
    };
    let (thread, channel, action, attachments, settled) = match (input.channel, input.re) {
        (Some(channel), None) if validates_channel(&channel) => {
            let path: ChannelPath = channel.parse().map_err(|_| INVALID)?;
            let attachments = input.attachments.unwrap_or_default();
            let labels = input.labels.unwrap_or_default();
            if !validates_labels(&labels)
                || attachments.len() > ATTACHMENTS_PER_MESSAGE_LIMIT
                || attachments.iter().any(|id| !valid_attachment_id(id))
            {
                return Err(INVALID);
            }
            start.needs = resolve_needs(&reads, &caller, scope.as_ref(), input.needs).await?;
            let mut content = parse_content(input.text.unwrap_or_default(), !attachments.is_empty())?;
            let settled = mentions::settle(&reads, &caller, scope.as_ref(), &mut content, None).await?;
            (
                String::new(),
                path,
                ThreadAction::StartVercelTask {
                    root: Some(VercelTaskRoot {
                        channel,
                        content,
                        labels,
                        no_sync: input.no_sync.unwrap_or(false),
                    }),
                    start,
                },
                attachments,
                settled,
            )
        }
        (None, Some(ref_id))
            if input.text.is_none()
                && input.labels.is_none()
                && input.no_sync.is_none()
                && input.attachments.is_none()
                && input.id.is_none() =>
        {
            let (thread, history) = resolve(&reads, &caller, &ref_id).await?;
            if thread != ref_id {
                return Err(INVALID);
            }
            let path = channel_of(&history.state)?;
            if !input.needs.is_empty() {
                let scoped = scope.as_ref().map(|scope| scope.for_channel(&caller, &path));
                let rights = reads
                    .gateway
                    .store
                    .channel_access(&reads.board, &scoped.as_ref().unwrap_or(&caller).access, &path)
                    .await
                    .map_err(lookup_error)?
                    .permissions;
                if !rights.contains(&Permission::Read) {
                    return Err(ReadError::MISSING);
                }
                if !rights.contains(&Permission::Label) {
                    return Err(FORBIDDEN);
                }
                start.needs = resolve_needs(&reads, &caller, scope.as_ref(), input.needs).await?;
            }
            (
                thread,
                path,
                ThreadAction::StartVercelTask { root: None, start },
                Vec::new(),
                Default::default(),
            )
        }
        _ => return Err(INVALID),
    };
    let scoped = scope.as_ref().map(|scope| scope.for_channel(&caller, &channel));
    let writer = scoped.as_ref().unwrap_or(&caller);
    let store = &reads.gateway.store;
    let adopting = matches!(action, ThreadAction::StartVercelTask { root: None, .. });
    let receipt = Box::pin(store.write_vercel_message_with_attachments(
        &reads.board,
        writer,
        &thread,
        input.id,
        action,
        AttachmentClaims {
            ids: attachments,
            same_channel_only: scope.is_some(),
        },
    ))
    .await
    .map_err(|error| {
        if adopting
            && error
                .chain()
                .any(|cause| matches!(cause.downcast_ref::<ThreadError>(), Some(ThreadError::NoChange)))
        {
            ALREADY_A_TASK
        } else if let Some(task_error) = error
            .chain()
            .find_map(|cause| match cause.downcast_ref::<ThreadError>() {
                Some(ThreadError::Task(task)) => Some(task),
                _ => cause.downcast_ref::<TaskError>(),
            })
        {
            leases::task_error(*task_error)
        } else {
            write_error(error)
        }
    })?;
    let history = store
        .read_thread_history(&reads.board, writer, &receipt.thread_id)
        .await
        .map_err(lookup_error)?;
    if scope.is_some() && history.state.channel.as_deref() != Some(channel.as_str()) {
        return Err(ReadError::MISSING);
    }
    let root = history.state.root().ok_or(NOT_A_TASK)?;
    let lease = token
        .as_ref()
        .zip(history.state.task())
        .and_then(|(token, task)| {
            let now = u64::try_from(Utc::now().timestamp_millis()).ok()?;
            task.vercel_claim(&ClaimTokenHash::from_secret(token), now)
        });
    let Json(mut response) = leases::reply(
        &reads,
        (&caller, scope.as_ref()),
        &receipt.thread_id,
        &history,
        lease,
        token,
        false,
    )
    .await?;
    settled.add_to(
        &mut response,
        root.content.as_option().map_or("", |content| &content.markdown),
    )?;
    Ok((StatusCode::CREATED, Json(response)))
}

async fn resolve_needs(
    reads: &Reads,
    caller: &Caller,
    scope: Option<&Scope>,
    needs: BTreeSet<String>,
) -> Result<BTreeSet<String>, ReadError> {
    let mut roots = BTreeSet::new();
    for id in needs {
        let (root, history) = resolve(reads, caller, &id).await.map_err(|error| {
            if error.0 == StatusCode::NOT_FOUND {
                INVALID_NEEDS
            } else {
                error
            }
        })?;
        if let Some(scope) = scope {
            scope
                .for_read(caller, &channel_of(&history.state)?)
                .map_err(|_| INVALID_NEEDS)?;
        }
        if id != root
            || history.state.task().is_none_or(|task| task.status().is_canceled())
        {
            return Err(INVALID_NEEDS);
        }
        roots.insert(root);
    }
    Ok(roots)
}

pub(super) async fn list(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let (query, labels) = parse_label_query::<List>(raw.as_deref())?;
    let latest = match query.latest.as_deref() {
        Some("true" | "1") => true,
        None | Some("false" | "0") => false,
        _ => return Err(ReadError::INVALID_QUERY),
    };
    let limit = query.limit.unwrap_or(50);
    let requested_state = query.state.as_deref().unwrap_or("open");
    if !(1..=500).contains(&limit) || !STATES.contains(&requested_state) || (latest && query.after.is_some()) {
        return Err(ReadError::INVALID_QUERY);
    }
    let store = &reads.gateway.store;
    let board = &reads.board;
    let after = after_position(&reads, &caller, scope.as_ref(), query.after.as_deref()).await?;
    let channel = query.channel.as_deref().map(channel_selector).transpose()?;
    let (board_state, head) =
        tokio::try_join!(store.board_state(board), store.thread_read_head()).map_err(|_| ReadError::UNAVAILABLE)?;
    if after > head {
        return Err(ReadError::INVALID_QUERY);
    }
    let channels: Vec<_> = board_state
        .channels()
        .iter()
        .filter(|path| {
            channel.as_ref().is_none_or(|(root, subtree)| {
                *path == root
                    || (*subtree
                        && path
                            .as_str()
                            .strip_prefix(root.as_str())
                            .is_some_and(|tail| tail.starts_with('/')))
            }) && scope.as_ref().is_none_or(|scope| scope.allows_read(path))
                && board_state
                    .resolve(&caller.access, path)
                    .permissions
                    .contains(&Permission::Read)
        })
        .collect();
    let mut blocks = None;
    let mut selected = Vec::new();
    let actor = caller.actor();
    let (principal, _) = author_parts(&actor);
    for thread in visible_candidates(store, board, &channels).await? {
        let Some(history) = visible_history(store, board, &caller, &thread, head).await? else {
            continue;
        };
        if let Some(scope) = &scope
            && !scope.allows_read(&channel_of(&history.state)?)
        {
            continue;
        }
        let (Some(root), Some(task), Some(origin)) = (
            history.state.root(),
            history.state.task(),
            history.task_origin.as_ref(),
        ) else {
            continue;
        };
        let Some(state) = state(&history) else {
            continue;
        };
        let (owner, _) = author_parts(&origin.actor);
        if root.is_deleted()
            || origin.position <= after
            || !matches_state(requested_state, state)
            || !query.by.as_deref().is_none_or(|wanted| {
                bound_author_matches(
                    &reads,
                    wanted,
                    &actor,
                    &root.author,
                    history.messages.get(&root.id).and_then(|meta| meta.author_is_workload),
                    history
                        .messages
                        .get(&root.id)
                        .and_then(|meta| meta.author_profile.as_ref()),
                )
            })
            || !query.owner.as_deref().is_none_or(|wanted| {
                if wanted == "me" {
                    owner == principal
                } else {
                    let reference = bound_actor_ref(
                        &reads,
                        &origin.actor,
                        origin.actor_is_workload,
                        origin.actor_profile.as_ref(),
                    );
                    let (wire_owner, _) = author_parts(&reference);
                    let wanted = wanted.trim_start_matches('@');
                    owner.eq_ignore_ascii_case(wanted) || wire_owner.eq_ignore_ascii_case(wanted)
                }
            })
            || !query.assignee.as_deref().is_none_or(|wanted| {
                task.assignee().is_some_and(|assignee| {
                    let profile = assignee_profile(&origin.actor, origin.actor_profile.as_ref(), assignee);
                    bound_author_matches(&reads, wanted, &actor, assignee, origin.actor_is_workload, profile)
                })
            })
            || !query.needs.as_ref().is_none_or(|needs| task.needs().contains(needs))
            || !labels.iter().all(|label| label.matches_task(root, Some(state)))
        {
            continue;
        }
        load_block_reader(&reads, &mut blocks, history.state.messages()).await?;
        if let Some((activity, view)) = summary(&reads, &history, &thread, blocks.as_ref()) {
            let position = if latest {
                activity.max(history.messages[&root.id].version)
            } else {
                origin.position
            };
            selected.push((position, view));
        }
    }
    selected.sort_by_key(|(position, _)| *position);
    let cursor = if latest {
        selected.drain(..selected.len().saturating_sub(limit));
        head
    } else if selected.len() > limit {
        selected.truncate(limit);
        selected[limit - 1].0
    } else {
        head
    };
    refresh_message_authors(
        &reads,
        &caller,
        scope.as_ref(),
        selected.iter_mut().flat_map(|(_, view)| summary_messages(view)),
    )
    .await?;
    Ok(Json(super::wire::encode(super::wire::TaskListResponse {
        tasks: selected.into_iter().map(|(_, view)| view).collect::<Vec<_>>(),
        cursor: Store::thread_read_cursor(board, cursor).0,
    })?))
}

async fn after_position(
    reads: &Reads,
    caller: &Caller,
    scope: Option<&Scope>,
    after: Option<&str>,
) -> Result<u64, ReadError> {
    let Some(after) = after else {
        return Ok(0);
    };
    if after.starts_with("thr-") || after.starts_with("msg-") {
        let (_, history) = resolve(reads, caller, after).await?;
        if let Some(scope) = scope {
            scope.for_read(caller, &channel_of(&history.state)?)?;
        }
        return Ok(history.task_origin.ok_or(NOT_A_TASK)?.position);
    }
    Store::thread_read_position(&reads.board, after).map_err(|_| ReadError::INVALID_QUERY)
}

fn matches_state(requested: &str, actual: &str) -> bool {
    match requested {
        "all" => true,
        "open" => matches!(actual, "waiting" | "ready" | "claimed" | "blocked"),
        state => state == actual,
    }
}

pub(super) use super::task_state::{state, state_at};

fn native_assignee(
    reads: &Reads,
    owner: &str,
    workload: Option<bool>,
    details: Option<&ActorProfile>,
    assignee: String,
) -> String {
    let public_owner = bound_actor_ref(reads, owner, workload, details);
    if matches!(public_owner, Cow::Owned(_))
        && let Some((principal, profile)) = assignee.split_once('+')
        && principal == author_parts(&public_owner).0
    {
        let native_owner = owner.split_once('+').map_or(owner, |(principal, _)| principal);
        format!("{native_owner}+{profile}")
    } else {
        assignee
    }
}

fn assignee_profile<'a>(owner: &str, details: Option<&'a ActorProfile>, assignee: &str) -> Option<&'a ActorProfile> {
    details.filter(|_| valid_vercel_assignee(owner, assignee))
}

pub(super) fn assignee_ref<'a>(
    reads: &Reads,
    owner: &str,
    workload: Option<bool>,
    details: Option<&ActorProfile>,
    assignee: &'a str,
) -> Cow<'a, str> {
    bound_actor_ref(
        reads,
        assignee,
        workload.filter(|_| valid_vercel_assignee(owner, assignee)),
        assignee_profile(owner, details, assignee),
    )
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "The compatibility task view adds fields according to its current lifecycle and lease."
    )
)]
pub(super) fn view(reads: &Reads, history: &ThreadHistory) -> Option<Value> {
    let task = history.state.task()?;
    let origin = history.task_origin.as_ref()?;
    let author = bound_actor_ref(
        reads,
        &origin.actor,
        origin.actor_is_workload,
        origin.actor_profile.as_ref(),
    );
    let (owner, _) = author_parts(&author);
    let now = u64::try_from(Utc::now().timestamp_millis()).ok()?;
    let claim = match task.status().case() {
        Some(TaskStatusCase::Claimed(claimed))
            if claimed
                .lease
                .as_option()
                .is_some_and(|lease| now < lease.expires_at_ms) =>
        {
            let lease = claimed.lease.as_option()?;
            let until = DateTime::from_timestamp_millis(i64::try_from(lease.expires_at_ms).ok()?)?;
            let holder = bound_actor_ref(
                reads,
                &lease.holder,
                history.claim_actor_is_workload,
                history.claim_actor_profile.as_ref(),
            );
            Some(json!({
                "actor": holder, "until": until.to_rfc3339_opts(SecondsFormat::Millis, true)
            }))
        }
        _ => None,
    };
    let blocked = match task.status().case() {
        Some(TaskStatusCase::Blocked(blocked)) => {
            Some(json!({"kind": task.block_kind(), "reason": blocked.reason}))
        }
        _ => None,
    };
    Some(json!({
        "state": state_at(history, now)?,
        "owner": owner,
        "by": author,
        "for": task.assignee().map(|assignee| {
            assignee_ref(reads, &origin.actor, origin.actor_is_workload, origin.actor_profile.as_ref(), assignee)
        }),
        "needs": task.needs(),
        "epoch": task.attempts(),
        "claim": claim,
        "blocked": blocked,
        "result": task.result(),
        "reason": task.reason(),
    }))
}
