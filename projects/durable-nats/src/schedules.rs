use std::collections::HashMap;

use crate::events::{self, OperationalEvent, TimerKind};
use crate::protocol::{
    new_corr_id, OutgoingMessage, OutgoingTimeout, PromiseCreateData, RequestHead,
    ScheduleCreateData, ScheduleDeleteData, ScheduleGetData, ScheduleSearchData,
    ScheduleSearchResponseData, ScheduleTimeoutData, Tags, VERSION,
};
use crate::store::{OriginState, StoredSchedule};
use crate::stream::{publish_address, publish_subject, schedule_timeout_subject};
use crate::tasks::upsert_timeout;

pub(crate) const CATCH_UP_BATCH_SIZE: usize = 16;

/// Substitutes `{{.id}}` and `{{.timestamp}}` in the template string.
/// These are the two placeholders used by a schedule's `promiseId` field.
/// Any other template syntax is passed through unchanged.
pub fn eval_promise_id(tmpl: &str, schedule_id: &str, timestamp: i64) -> String {
    tmpl.replace("{{.id}}", schedule_id)
        .replace("{{.timestamp}}", &timestamp.to_string())
}

/// Registers a JetStream cron schedule for the schedule's cron expression.
pub fn append_schedule_timeout(state: &mut OriginState, schedule_id: &str) {
    let (cron, token, origin) = {
        let ss = match state.schedules.get(schedule_id) {
            Some(ss) => ss,
            None => return,
        };
        (ss.cron.clone(), ss.token.clone(), state.origin.clone())
    };

    let subject = schedule_timeout_subject(&origin, schedule_id);
    let target = publish_subject(&origin);

    #[derive(serde::Serialize)]
    struct ScheduleTimeoutMsg<'a> {
        kind: &'a str,
        head: crate::protocol::RequestHead,
        data: ScheduleTimeoutData,
    }

    let msg = ScheduleTimeoutMsg {
        kind: "schedule.timeout",
        head: crate::protocol::RequestHead {
            corr_id: new_corr_id(),
            version: VERSION.to_owned(),
            origin: origin.clone(),
            debug_time: None,
        },
        data: ScheduleTimeoutData {
            id: schedule_id.to_owned(),
            token,
        },
    };
    let Some(raw) = crate::protocol::to_raw_value(&msg) else {
        return;
    };

    let mut headers = HashMap::new();
    headers.insert(
        "Workflow-Reply-To".to_owned(),
        "workflow.internal.noreply".to_owned(),
    );

    upsert_timeout(
        state,
        OutgoingTimeout {
            source: crate::protocol::TimeoutSource::Request,
            lease: None,
            op: "publish".to_owned(),
            subject,
            schedule_at: crate::cron::nats_cron(&cron),
            target,
            headers: Some(headers),
            message: Some(raw),
        },
    );
}

/// Cancels any pending schedule cron registration.
pub fn purge_schedule_timeout(state: &mut OriginState, schedule_id: &str) {
    upsert_timeout(
        state,
        OutgoingTimeout {
            source: crate::protocol::TimeoutSource::Request,
            lease: None,
            op: "purge".to_owned(),
            subject: schedule_timeout_subject(&state.origin, schedule_id),
            schedule_at: String::new(),
            target: String::new(),
            headers: None,
            message: None,
        },
    );
}

// ---- Handlers ----

pub fn handle_schedule_get(
    state: &OriginState,
    head: &RequestHead,
    data: &ScheduleGetData,
    _now: i64,
) -> Vec<u8> {
    match state.schedules.get(&data.id) {
        None => crate::protocol::response("schedule.get", &head.corr_id, 404, "not found"),
        Some(ss) => {
            let s = ss.to_schedule();
            crate::protocol::response(
                "schedule.get",
                &head.corr_id,
                200,
                serde_json::json!({"schedule": s}),
            )
        }
    }
}

pub fn handle_schedule_search(
    state: &OriginState,
    head: &RequestHead,
    data: &ScheduleSearchData,
    _now: i64,
) -> Vec<u8> {
    let limit = data
        .limit
        .unwrap_or(crate::protocol::SEARCH_LIMIT_DEFAULT)
        .min(crate::protocol::SEARCH_LIMIT_MAX) as usize;

    let mut ids: Vec<&String> = state.schedules.keys().collect();
    ids.sort();

    let start = match &data.cursor {
        None => 0,
        Some(cursor) => ids.partition_point(|id| id.as_str() <= cursor.as_str()),
    };
    let remaining = &ids[start..];
    let page: Vec<&String> = remaining.iter().take(limit).copied().collect();
    let next_cursor = if page.len() < remaining.len() {
        page.last().map(|id| (*id).clone())
    } else {
        None
    };

    let schedules: Vec<crate::protocol::Schedule> = page
        .iter()
        .map(|id| state.schedules[*id].to_schedule())
        .collect();

    crate::protocol::response(
        "schedule.search",
        &head.corr_id,
        200,
        ScheduleSearchResponseData {
            schedules,
            cursor: next_cursor,
        },
    )
}

pub fn handle_schedule_create(
    state: &mut OriginState,
    head: &RequestHead,
    data: &ScheduleCreateData,
    now: i64,
) -> Vec<u8> {
    if let Err(error) = crate::protocol::validate_function_version_tag(&data.promise_tags) {
        return crate::protocol::invalid_function_version_response(
            "schedule.create",
            &head.corr_id,
            &error,
        );
    }
    if crate::protocol::tags_timer_targeted(&data.promise_tags) {
        return crate::protocol::response("schedule.create", &head.corr_id, 400, "bad request");
    }

    if let Some(existing) = state.schedules.get(&data.id) {
        let s = existing.to_schedule();
        return crate::protocol::response(
            "schedule.create",
            &head.corr_id,
            200,
            serde_json::json!({"schedule": s}),
        );
    }

    let sched = match crate::cron::parse_cron(&data.cron) {
        Ok(s) => s,
        Err(_) => {
            return crate::protocol::response(
                "schedule.create",
                &head.corr_id,
                400,
                "invalid cron expression",
            )
        }
    };

    let now_dt = crate::protocol::timestamp_ms_to_datetime(now);
    let next_run_at = match sched.find_next_occurrence(&now_dt, false) {
        Ok(dt) => dt.timestamp_millis(),
        Err(_) => {
            return crate::protocol::response(
                "schedule.create",
                &head.corr_id,
                400,
                "cron expression has no future occurrence",
            )
        }
    };

    let ss = StoredSchedule {
        id: data.id.clone(),
        cron: data.cron.clone(),
        promise_id: data.promise_id.clone(),
        promise_timeout: data.promise_timeout.unwrap_or(0),
        promise_param: data.promise_param.clone(),
        promise_tags: data.promise_tags.0.clone(),
        created_at: now,
        next_run_at,
        last_run_at: None,
        catch_up_until: None,
        token: new_corr_id(),
    };
    state.schedules.insert(data.id.clone(), ss);
    append_schedule_timeout(state, &data.id);
    let s = state.schedules[&data.id].to_schedule();
    crate::protocol::response(
        "schedule.create",
        &head.corr_id,
        200,
        serde_json::json!({"schedule": s}),
    )
}

pub fn handle_schedule_delete(
    state: &mut OriginState,
    head: &RequestHead,
    data: &ScheduleDeleteData,
    _now: i64,
) -> Vec<u8> {
    if !state.schedules.contains_key(&data.id) {
        return crate::protocol::response("schedule.delete", &head.corr_id, 404, "not found");
    }
    state.schedules.remove(&data.id);
    purge_schedule_timeout(state, &data.id);
    crate::protocol::response("schedule.delete", &head.corr_id, 200, serde_json::json!({}))
}

pub fn handle_schedule_timeout(
    state: &mut OriginState,
    _head: &RequestHead,
    data: &ScheduleTimeoutData,
    now: i64,
) -> Option<Vec<u8>> {
    handle_schedule_timeout_bounded(state, _head, data, now, usize::MAX)
}

pub(crate) fn handle_schedule_timeout_bounded(
    state: &mut OriginState,
    _head: &RequestHead,
    data: &ScheduleTimeoutData,
    now: i64,
    limit: usize,
) -> Option<Vec<u8>> {
    let ss = state.schedules.get(&data.id)?;
    if ss.token != data.token {
        return None;
    }
    let sched = match crate::cron::parse_cron(&ss.cron) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(err = %e, id = %data.id, "handleScheduleTimeout: parse cron");
            return None;
        }
    };
    let until = ss.catch_up_until.map_or(now, |until| until.max(now));
    if limit != usize::MAX && !state.messages.is_empty() {
        let schedule = state.schedules.get_mut(&data.id).unwrap();
        if schedule.next_run_at <= until {
            schedule.catch_up_until = Some(until);
        }
        return None;
    }

    // Catch-up per the spec: fire every occurrence whose time has passed,
    // each backdated to its cron instant, until the schedule points at the
    // future. A redelivered fire finds nothing due and is a natural no-op.
    let mut fired = 0;
    while fired < limit
        && state
            .schedules
            .get(&data.id)
            .map(|ss| ss.next_run_at <= until)
            .unwrap_or(false)
    {
        let fired_at = state.schedules[&data.id].next_run_at;
        let fired_dt = crate::protocol::timestamp_ms_to_datetime(fired_at);
        // A cron that cannot produce a strictly later occurrence would loop
        // forever; stop without firing so a redelivery can retry.
        let next_run_at_ms = match sched.find_next_occurrence(&fired_dt, false) {
            Ok(dt) if dt.timestamp_millis() > fired_at => dt.timestamp_millis(),
            _ => break,
        };
        let lateness_ms = u64::try_from(now.saturating_sub(fired_at)).unwrap_or(u64::MAX);
        if lateness_ms > 0 {
            events::emit(OperationalEvent::TimerFiredLate {
                timer: TimerKind::Schedule,
                lateness_ms,
            });
        }
        fire_occurrence(state, &data.id, fired_at);
        let ss = state.schedules.get_mut(&data.id).unwrap();
        ss.last_run_at = Some(fired_at);
        ss.next_run_at = next_run_at_ms;
        fired += 1;
    }
    let schedule = state.schedules.get_mut(&data.id).unwrap();
    schedule.catch_up_until = (schedule.next_run_at <= until).then_some(until);
    None
}

pub(crate) fn has_pending_catch_up(state: &OriginState) -> bool {
    state
        .schedules
        .values()
        .any(|schedule| schedule.catch_up_until.is_some())
}

pub(crate) fn resume_catch_up(
    state: &mut OriginState,
    limit: usize,
) -> Result<(bool, Vec<OperationalEvent>), crate::store::StoreError> {
    if !state.messages.is_empty() {
        return Ok((false, Vec::new()));
    }
    let pending = state
        .schedules
        .values()
        .filter_map(|schedule| {
            schedule.catch_up_until.map(|until| {
                (
                    schedule.next_run_at,
                    schedule.id.clone(),
                    schedule.token.clone(),
                    until,
                )
            })
        })
        .min();
    let Some((before, id, token, until)) = pending else {
        return Ok((false, Vec::new()));
    };
    events::begin_capture();
    handle_schedule_timeout_bounded(
        state,
        &RequestHead::default(),
        &ScheduleTimeoutData {
            id: id.clone(),
            token,
        },
        until,
        limit,
    );
    let events = events::end_capture();
    let schedule = &state.schedules[&id];
    if schedule.next_run_at == before && schedule.catch_up_until.is_some() {
        return Err(crate::store::StoreError::Kv(
            "schedule catch-up made no progress".into(),
        ));
    }
    Ok((true, events))
}

/// Enqueues the templated promise.create for one occurrence of a schedule,
/// backdated to its cron instant via debug_time so the receiving dispatch
/// preserves the logical fire time. The occurrence's deadline stays anchored
/// there; a timeout sweep prevents an expired run from acquiring a task lease.
fn fire_occurrence(state: &mut OriginState, schedule_id: &str, fired_at: i64) {
    let ss = match state.schedules.get(schedule_id) {
        Some(ss) => ss,
        None => return,
    };
    let promise_id = eval_promise_id(&ss.promise_id, &ss.id, fired_at);
    let timeout_at = fired_at
        .saturating_add(ss.promise_timeout)
        .min(crate::protocol::MAX_TIMESTAMP_MS);
    let promise_param = ss.promise_param.clone();

    // Build tags for the schedule-fired promise.
    let mut tags = ss.promise_tags.clone();
    tags.insert(crate::protocol::TAG_ORIGIN.to_owned(), state.origin.clone());
    tags.insert(crate::protocol::TAG_BRANCH.to_owned(), promise_id.clone());
    tags.insert(crate::protocol::TAG_PARENT.to_owned(), promise_id.clone());
    tags.insert(crate::protocol::TAG_PREFIX.to_owned(), promise_id.clone());
    tags.insert(
        crate::protocol::TAG_SCHEDULE.to_owned(),
        schedule_id.to_owned(),
    );

    let req_data = PromiseCreateData {
        id: promise_id.clone(),
        timeout_at: Some(timeout_at),
        param: promise_param,
        tags: Tags(tags),
    };
    let Some(req_data_raw) = crate::protocol::to_raw_value(&req_data) else {
        return;
    };

    let req = crate::protocol::RawRequest {
        kind: "promise.create".to_owned(),
        head: RequestHead {
            corr_id: new_corr_id(),
            version: VERSION.to_owned(),
            origin: state.origin.clone(),
            debug_time: Some(fired_at),
        },
        data: req_data_raw,
    };
    let Some(req_raw) = crate::protocol::to_raw_value(&req) else {
        return;
    };

    let addr = publish_address(&state.origin);
    let mut headers = HashMap::new();
    headers.insert(
        "Workflow-Reply-To".to_owned(),
        "workflow.internal.noreply".to_owned(),
    );
    state.messages.push(OutgoingMessage {
        lease: None,
        key: format!("schedule.timeout:{}:{}", schedule_id, fired_at),
        address: addr,
        headers: Some(headers),
        message: req_raw,
        confirm: true,
    });
}
