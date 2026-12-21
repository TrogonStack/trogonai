use axum::{
    Json,
    body::Bytes,
    extract::{
        Path, Query, State,
        rejection::{BytesRejection, PathRejection, QueryRejection},
    },
};
use board_domain::{
    board::{ChannelPath, Principal},
    schedule::{ScheduleCancellationReason, ScheduleError, ScheduleSpec, ScheduleStatus, ScheduleTarget, ScheduleView},
    thread::Labels,
};
use board_runtime::{
    access::{Caller, actor_id},
    attachments::{ATTACHMENTS_PER_MESSAGE_LIMIT, valid_attachment_id},
    schedules::{Schedules, VercelScheduleOptions},
};
use chrono::{DateTime, SecondsFormat, Utc};
use http::{HeaderMap, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    num::{NonZeroU32, NonZeroU64},
    sync::Arc,
};
use ulid::Ulid;

use super::{
    ReadError, Reads, authenticate_scoped,
    identity::{actor_view, author_ref, bound_actor_ref, configured_actor, repository_actor_ref},
    lists::bound_author_matches,
    mentions,
    scope::channel_of,
    writes::{
        INVALID, labels, parse_body, parse_content, present, resolve, validates_channel, validates_labels, write_error,
    },
};

use crate::vercel_reads::constants::{
    SCHEDULES_MAX_AHEAD as MAX_AHEAD, SCHEDULES_MIN_INTERVAL as MIN_INTERVAL, SCHEDULES_MISSING as MISSING,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Create {
    #[serde(default, deserialize_with = "present")]
    channel: Option<String>,
    #[serde(default, deserialize_with = "present")]
    re: Option<String>,
    #[serde(default)]
    text: String,
    #[serde(default, deserialize_with = "labels")]
    labels: Labels,
    #[serde(default)]
    no_sync: bool,
    #[serde(default)]
    attachments: Vec<String>,
    #[serde(default, rename = "in", deserialize_with = "present")]
    delay: Option<String>,
    #[serde(default, deserialize_with = "present")]
    at: Option<String>,
    #[serde(default, deserialize_with = "present")]
    every: Option<String>,
    #[serde(default, deserialize_with = "present")]
    until: Option<String>,
    #[serde(default, rename = "for", deserialize_with = "present")]
    for_duration: Option<String>,
    #[serde(default, deserialize_with = "present")]
    times: Option<NonZeroU32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct List {
    re: Option<String>,
    channel: Option<String>,
    by: Option<String>,
    all: Option<String>,
}

pub(super) async fn create(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let input: Create = parse_body(&body.map_err(|_| INVALID)?)?;
    if !validates_labels(&input.labels)
        || input.attachments.len() > ATTACHMENTS_PER_MESSAGE_LIMIT
        || input.attachments.iter().any(|id| !valid_attachment_id(id))
    {
        return Err(INVALID);
    }
    let now = u64::try_from(Utc::now().timestamp_millis()).map_err(|_| ReadError::UNAVAILABLE)?;
    let time = timing(&input, now)?;
    let mut content = parse_content(input.text, !input.attachments.is_empty())?;
    let (target, history) = match (input.channel, input.re) {
        (Some(channel), None) if validates_channel(&channel) => (
            ScheduleTarget::Post {
                channel: channel.parse().map_err(|_| INVALID)?,
            },
            None,
        ),
        (None, Some(id)) => {
            let (thread, history) = Box::pin(resolve(&reads, &caller, &id)).await?;
            if let Some(scope) = &scope {
                scope.for_read(&caller, &channel_of(&history.state)?)?;
            }
            if history.state.message(&id).is_none_or(|message| message.is_deleted())
                || history.state.root().is_none_or(|root| root.is_deleted())
            {
                return Err(ReadError::MISSING);
            }
            (ScheduleTarget::Reply { thread }, Some(history))
        }
        _ => return Err(INVALID),
    };
    let settled = Box::pin(mentions::settle(
        &reads,
        &caller,
        scope.as_ref(),
        &mut content,
        history.as_ref(),
    ))
    .await?;
    let scheduler = Box::pin(Schedules::open(&reads.gateway.store))
        .await
        .map_err(|_| ReadError::UNAVAILABLE)?;
    let id = format!("sch_{}", Ulid::generate().to_string().to_ascii_lowercase());
    let result = scheduler
        .create_vercel(
            &reads.board,
            &id,
            &caller,
            ScheduleSpec {
                first_at_ms: time.first,
                every_ms: time.every,
                times: input.times,
                until_ms: time.until,
                target,
                content,
                labels: input.labels,
            },
            VercelScheduleOptions {
                no_sync: input.no_sync,
                scope: scope.as_ref().map(super::scope::Scope::grant_scope),
                attachment_ids: input.attachments,
            },
        )
        .await
        .map_err(schedule_error)?;
    let mut response = super::wire::encode(super::wire::ScheduleResponse {
        schedule: view(&reads, &result).await?,
    })?;
    settled.add_to(&mut response, &result.spec.content.markdown)?;
    Ok(Json(response))
}

pub(super) async fn list(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    query: Result<Query<List>, QueryRejection>,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let Query(query) = query.map_err(|_| ReadError::INVALID_QUERY)?;
    let all = match query.all.as_deref() {
        Some("1" | "true") => true,
        None | Some("0" | "false") => false,
        _ => return Err(ReadError::INVALID_QUERY),
    };
    let thread = match query.re {
        Some(id) => {
            let (thread, history) = Box::pin(resolve(&reads, &caller, &id)).await?;
            if let Some(scope) = &scope {
                scope.for_read(&caller, &channel_of(&history.state)?)?;
            }
            Some(thread)
        }
        None => None,
    };
    let channel = query
        .channel
        .map(|channel| channel.parse::<ChannelPath>())
        .transpose()
        .map_err(|_| ReadError::INVALID_QUERY)?;
    let own = caller.actor();
    let candidates = Schedules::list_vercel(&reads.gateway.store, &reads.board, &caller, thread.as_deref(), all)
        .await
        .map_err(schedule_error)?;
    let mut schedules = Vec::new();
    for schedule in candidates {
        if channel.as_ref().is_some_and(|channel| channel != &schedule.channel)
            || scope
                .as_ref()
                .is_some_and(|scope| !scope.allows_read(&schedule.channel))
        {
            continue;
        }
        if let Some(wanted) = query.by.as_deref() {
            let actor = actor_id(&schedule.owner.principal, schedule.owner.profile.as_deref());
            let wanted = if wanted == "me" {
                own.as_str()
            } else {
                wanted.trim_start_matches('@')
            };
            let details = schedule_profile(&schedule);
            let workload = matches!(schedule.owner.principal, Principal::Workload(_));
            let shown = configured_actor(&reads, &actor, Some(workload), details.as_ref())
                .map(|(_, view)| view)
                .or_else(|| actor_view(&actor, Some(workload), details.as_ref()));
            let matches_handle = shown
                .and_then(|view| {
                    view["handle"]
                        .as_str()
                        .map(|handle| handle.eq_ignore_ascii_case(wanted))
                })
                .unwrap_or(false);
            if !bound_author_matches(&reads, wanted, &own, &actor, Some(workload), details.as_ref()) && !matches_handle
            {
                continue;
            }
        }
        schedules.push(view(&reads, &schedule).await?);
    }
    Ok(Json(crate::vercel_reads::wire::encode(
        crate::vercel_reads::wire::SchedulesResponse { schedules },
    )?))
}

pub(super) async fn cancel(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let Path(id) = path.map_err(|_| MISSING)?;
    let suffix = id
        .strip_prefix("sch_")
        .or_else(|| id.strip_prefix("sch-"))
        .ok_or(MISSING)?;
    let native = Ulid::from_string(suffix).map_err(|_| MISSING)?;
    let suffix = native.to_string().to_ascii_lowercase();
    let current = format!("sch_{suffix}");
    let legacy = format!("sch-{suffix}");
    let (current_record, legacy_record) = tokio::join!(
        Box::pin(Schedules::created_at(&reads.gateway.store, &reads.board, &current)),
        Box::pin(Schedules::created_at(&reads.gateway.store, &reads.board, &legacy)),
    );
    let id = cancellation_id(current_record.map(|_| current), legacy_record.map(|_| legacy))?;
    let scheduler = Box::pin(Schedules::open(&reads.gateway.store))
        .await
        .map_err(|_| ReadError::UNAVAILABLE)?;
    let (schedule, canceled) = scheduler
        .cancel_vercel(&reads.board, &id, &caller, |channel| {
            scope.as_ref().map(|scope| scope.permissions_for_channel(channel))
        })
        .await
        .map_err(schedule_error)?;
    Ok(Json(super::wire::encode(super::wire::CancelledScheduleResponse {
        schedule: view(&reads, &schedule).await?,
        canceled,
    })?))
}

// Both native formats have the same Vercel wire ID. Never cancel an ambiguous target.
fn cancellation_id(current: anyhow::Result<String>, legacy: anyhow::Result<String>) -> Result<String, ReadError> {
    fn present(record: anyhow::Result<String>) -> Result<Option<String>, ReadError> {
        match record {
            Ok(id) => Ok(Some(id)),
            Err(error) if matches!(error.downcast_ref::<ScheduleError>(), Some(ScheduleError::Missing)) => Ok(None),
            Err(error) => Err(schedule_error(error)),
        }
    }
    present(current)?.xor(present(legacy)?).ok_or(MISSING)
}

pub(super) async fn pending_for_thread(
    reads: &Reads,
    caller: &Caller,
    thread: &str,
    channel: &str,
) -> Result<Vec<Value>, ReadError> {
    let entries = Schedules::list_vercel(&reads.gateway.store, &reads.board, caller, Some(thread), false)
        .await
        .map_err(schedule_error)?;
    let mut shown = Vec::new();
    for schedule in entries.iter().filter(|schedule| schedule.channel.as_str() == channel) {
        shown.push(view(reads, schedule).await?);
    }
    Ok(shown)
}

pub(super) fn wire_id(id: &str) -> String {
    id.replacen("sch-", "sch_", 1)
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Scheduled message views include optional delivery metadata and actor variants."
    )
)]
async fn view(reads: &Reads, schedule: &ScheduleView) -> Result<Value, ReadError> {
    let created = Schedules::created_at(&reads.gateway.store, &reads.board, &schedule.id)
        .await
        .map_err(schedule_error)?;
    let actor = actor_id(&schedule.owner.principal, schedule.owner.profile.as_deref());
    let details = schedule_profile(schedule);
    let details = details.as_ref();
    let (state, next) = match schedule.status {
        ScheduleStatus::Pending { due_at_ms } | ScheduleStatus::Delivering { due_at_ms } => {
            ("pending", Some(iso(due_at_ms)?))
        }
        ScheduleStatus::Finished => ("done", None),
        ScheduleStatus::Canceled | ScheduleStatus::AccessRevoked => ("canceled", None),
    };
    let canceled = match &schedule.cancellation {
        Some(cancellation) => {
            let repository_id = cancellation.workflow_repository_id.as_deref().or_else(|| {
                details
                    .filter(|_| cancellation.actor == actor)
                    .and_then(|details| details.workflow_repository_id.as_deref())
            });
            let canceller = repository_actor_ref(&cancellation.actor, repository_id);
            let workload = cancellation
                .principal
                .as_ref()
                .map(|principal| matches!(principal, Principal::Workload(_)));
            let canceller = if repository_id.is_none() {
                bound_actor_ref(reads, &canceller, workload, None)
            } else {
                canceller
            };
            Some(json!({
                "by": author_ref(&canceller, None),
                "reason": match cancellation.reason {
                    ScheduleCancellationReason::Canceled => "canceled",
                    ScheduleCancellationReason::ThreadDeleted => "thread_deleted",
                },
            }))
        }
        None if schedule.status == ScheduleStatus::AccessRevoked => Some(json!({
            "by": author_ref("board.scheduler", None), "reason": "revoked",
        })),
        None => None,
    };
    let workload = Some(matches!(schedule.owner.principal, Principal::Workload(_)));
    let projected = configured_actor(reads, &actor, workload, details);
    let by = bound_actor_ref(reads, &actor, workload, details);
    let author = projected
        .map(|(_, view)| view)
        .or_else(|| actor_view(&actor, workload, details));
    Ok(json!({
        "id": wire_id(&schedule.id),
        "channel": schedule.channel,
        "re": match &schedule.spec.target {
            ScheduleTarget::Post { .. } => None,
            ScheduleTarget::Reply { thread } => Some(thread),
        },
        "text": schedule.spec.content.markdown,
        "labels": super::labels_json(Some(&schedule.spec.labels)),
        "noSync": schedule.vercel.as_ref().is_none_or(|metadata| metadata.no_sync),
        "attachments": schedule
            .spec
            .content
            .attachments
            .iter()
            .map(super::attachment_view)
            .collect::<Vec<_>>(),
        "first": iso(schedule.spec.first_at_ms)?,
        "every": schedule.spec.every_ms,
        "until": schedule.spec.until_ms.map(iso).transpose()?,
        "times": schedule.spec.times,
        "sent": schedule.delivered,
        "next": next,
        "last": schedule.last_message,
        "state": state,
        "canceled": canceled,
        "by": author_ref(&by, details),
        "author": author,
        "createdAt": created.to_rfc3339_opts(SecondsFormat::Millis, true),
    }))
}

fn schedule_profile(schedule: &ScheduleView) -> Option<board_domain::thread::ActorProfile> {
    let profile = schedule
        .vercel
        .as_ref()
        .and_then(|metadata| metadata.author_profile.as_ref());
    match &schedule.owner.github {
        Some(github) => Some(board_domain::thread::ActorProfile::with_workflow(
            profile,
            &github.repository,
            &github.repository_id,
        )),
        None => profile.cloned(),
    }
}

fn iso(millis: u64) -> Result<String, ReadError> {
    let millis = i64::try_from(millis).map_err(|_| ReadError::UNAVAILABLE)?;
    DateTime::from_timestamp_millis(millis)
        .map(|value| value.to_rfc3339_opts(SecondsFormat::Millis, true))
        .ok_or(ReadError::UNAVAILABLE)
}

struct Timing {
    first: u64,
    every: Option<NonZeroU64>,
    until: Option<u64>,
}

fn timing(input: &Create, now: u64) -> Result<Timing, ReadError> {
    let delay = input.delay.as_deref().map(duration).transpose()?;
    let at = input.at.as_deref().map(instant).transpose()?;
    let every = input.every.as_deref().map(duration).transpose()?;
    let until = input.until.as_deref().map(instant).transpose()?;
    let for_duration = input.for_duration.as_deref().map(duration).transpose()?;
    let stops = [until.is_some(), for_duration.is_some(), input.times.is_some()];
    let stop_count = stops.into_iter().filter(|stop| *stop).count();
    if (delay.is_some() && at.is_some())
        || (stop_count > 1 || (stop_count == 1 && every.is_none()))
        || every.is_some_and(|interval| !(MIN_INTERVAL..=MAX_AHEAD).contains(&interval))
    {
        return Err(INVALID);
    }
    let first = at
        .or_else(|| delay.or(every).and_then(|delay| now.checked_add(delay)))
        .ok_or(INVALID)?;
    let until = match for_duration {
        Some(duration) => Some(first.checked_add(duration).ok_or(INVALID)?),
        None => until,
    };
    let end = now.checked_add(MAX_AHEAD).ok_or(INVALID)?;
    if first < now.saturating_sub(60_000) || first > end || until.is_some_and(|stop| stop < first || stop > end) {
        return Err(INVALID);
    }
    Ok(Timing {
        first,
        every: every.and_then(NonZeroU64::new),
        until,
    })
}

fn duration(value: &str) -> Result<u64, ReadError> {
    let unit = match value.as_bytes().last() {
        Some(b's') => 1_000.0,
        Some(b'm') => 60_000.0,
        Some(b'h') => 3_600_000.0,
        Some(b'd') => 86_400_000.0,
        _ => return Err(INVALID),
    };
    let number = &value[..value.len() - 1];
    let is_digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if !number.split_once('.').map_or_else(
        || is_digits(number),
        |(whole, fraction)| is_digits(whole) && is_digits(fraction),
    ) {
        return Err(INVALID);
    }
    let millis = number.parse::<f64>().map_err(|_| INVALID)? * unit;
    if !millis.is_finite() || millis > MAX_AHEAD as f64 {
        return Err(INVALID);
    }
    Ok(millis as u64)
}

fn instant(value: &str) -> Result<u64, ReadError> {
    let instant = DateTime::parse_from_rfc3339(value).map_err(|_| INVALID)?;
    u64::try_from(instant.timestamp_millis()).map_err(|_| INVALID)
}

fn schedule_error(error: anyhow::Error) -> ReadError {
    for cause in error.chain() {
        match cause.downcast_ref::<ScheduleError>() {
            Some(ScheduleError::Missing) => return MISSING,
            Some(ScheduleError::InFlight) => {
                return ReadError(
                    StatusCode::CONFLICT,
                    "schedule_delivering",
                    "schedule is being delivered",
                );
            }
            _ => {}
        }
    }
    write_error(error)
}

#[cfg(test)]
mod tests;
