use std::collections::HashMap;

use serde::de::DeserializeOwned;
use validator::Validate;

use crate::protocol::{
    CancelAckData, CancelGetData, CancelReconcileData, CancelRequestData, CompensationBeginData,
    CompensationGetData, CompensationOpenInterventionData, CompensationReportActionData,
    CompensationResolveData, ObjectCommitData, ObjectGetData, PromiseCreateData, PromiseGetData,
    PromiseGetRequest, PromiseRegisterCallbackData, PromiseRegisterListenerData, PromiseSearchData,
    PromiseSettleData, RawRequest, RequestHead, ScheduleCreateData, ScheduleDeleteData,
    ScheduleGetData, ScheduleSearchData, ScheduleTimeoutData, SignalBindData, SignalCloseData,
    SignalReceiptData, SignalReceiveData, SignalSendData, TaskAcquireData, TaskContinueData,
    TaskCreateData, TaskFenceData, TaskFulfillData, TaskGetData, TaskHaltData, TaskHeartbeatData,
    TaskReleaseData, TaskSearchData, TaskSuspendData, TaskTimeoutData, WorkerAnnounceData,
};
use crate::store::OriginState;

// ---- Decode helpers ----

/// Validates and deserializes a request data body, then runs cross-field checks.
fn decode<T>(raw: &serde_json::value::RawValue, _head: &RequestHead) -> Result<T, anyhow::Error>
where
    T: DeserializeOwned + Validate,
{
    let data: T = serde_json::from_str(raw.get())?;
    data.validate()?;
    Ok(data)
}

/// Decodes `TaskCreateData` and populates `parsed_action` from the nested action.
pub fn decode_task_create(
    raw: &serde_json::value::RawValue,
    head: &RequestHead,
) -> Result<TaskCreateData, anyhow::Error> {
    let mut data: TaskCreateData = serde_json::from_str(raw.get())?;
    data.validate()?;

    let action_req: RawRequest = serde_json::from_str(data.action.get())?;
    if action_req.kind != "promise.create" {
        anyhow::bail!("task.create action must be promise.create");
    }
    let action_data = decode::<PromiseCreateData>(&action_req.data, &action_req.head)?;
    if let Err(error) = crate::protocol::validate_function_version_tag(&action_data.tags) {
        return Err(anyhow::Error::new(error));
    }
    // Cross-field: origin check, the action's workflow:origin tag, if set, must match the request origin.
    if !head.origin.is_empty()
        && !action_data
            .tags
            .get(crate::protocol::TAG_ORIGIN)
            .cloned()
            .unwrap_or_default()
            .is_empty()
        && head.origin != action_data.tags[crate::protocol::TAG_ORIGIN]
    {
        anyhow::bail!("workflow:origin tag does not match request origin");
    }
    data.parsed_action = Some(action_data);
    Ok(data)
}

/// Decodes `TaskSuspendData` and populates `parsed_actions` from the nested actions.
pub fn decode_task_suspend(
    raw: &serde_json::value::RawValue,
    _head: &RequestHead,
) -> Result<TaskSuspendData, anyhow::Error> {
    let mut data: TaskSuspendData = serde_json::from_str(raw.get())?;
    data.validate()?;

    let mut parsed: Vec<PromiseRegisterCallbackData> = Vec::with_capacity(data.actions.len());
    for raw_action in &data.actions {
        let action_req: RawRequest = serde_json::from_str(raw_action.get())?;
        if action_req.kind != "promise.register_callback" {
            anyhow::bail!("task.suspend action must be promise.register_callback");
        }
        let action_data =
            decode::<PromiseRegisterCallbackData>(&action_req.data, &action_req.head)?;
        // awaited == awaiter is rejected by the cross-field rule on PromiseRegisterCallbackData.
        if action_data.awaited == action_data.awaiter {
            anyhow::bail!("awaited and awaiter must differ");
        }
        if action_data.awaiter != data.id {
            anyhow::bail!("action awaiter must be the suspending task");
        }
        if action_data.awaited == data.id {
            anyhow::bail!("action awaited must not be the suspending task");
        }
        if parsed.iter().any(|p| p.awaited == action_data.awaited) {
            anyhow::bail!("awaited promise ids must be distinct");
        }
        parsed.push(action_data);
    }
    data.parsed_actions = parsed;
    Ok(data)
}

/// Decodes `TaskFulfillData` and populates `parsed_action`.
pub fn decode_task_fulfill(
    raw: &serde_json::value::RawValue,
    _head: &RequestHead,
) -> Result<TaskFulfillData, anyhow::Error> {
    let mut data: TaskFulfillData = serde_json::from_str(raw.get())?;
    data.validate()?;

    let action_req: RawRequest = serde_json::from_str(data.action.get())?;
    if action_req.kind != "promise.settle" {
        anyhow::bail!("task.fulfill action must be promise.settle");
    }
    let action_data = decode::<PromiseSettleData>(&action_req.data, &action_req.head)?;
    if action_data.id != data.id {
        anyhow::bail!("action promise ID must match task ID");
    }
    data.parsed_action = Some(action_data);
    Ok(data)
}

/// Decodes `TaskFenceData` and populates `parsed_action_req`, `parsed_create_action`,
/// or `parsed_settle_action` depending on the action kind.
pub fn decode_task_fence(
    raw: &serde_json::value::RawValue,
    _head: &RequestHead,
) -> Result<TaskFenceData, anyhow::Error> {
    let mut data: TaskFenceData = serde_json::from_str(raw.get())?;
    data.validate()?;

    let action_req: RawRequest = serde_json::from_str(data.action.get())?;
    match action_req.kind.as_str() {
        "promise.create" => {
            let action_data = decode::<PromiseCreateData>(&action_req.data, &action_req.head)?;
            if let Err(error) = crate::protocol::validate_function_version_tag(&action_data.tags) {
                return Err(anyhow::Error::new(error));
            }
            if action_data.id == data.id {
                anyhow::bail!("action promise ID must differ from task ID");
            }
            data.parsed_create_action = Some(action_data);
        }
        "promise.settle" => {
            let action_data = decode::<PromiseSettleData>(&action_req.data, &action_req.head)?;
            if action_data.id == data.id {
                anyhow::bail!("action promise ID must differ from task ID");
            }
            data.parsed_settle_action = Some(action_data);
        }
        _ => anyhow::bail!("unsupported action kind"),
    }
    data.parsed_action_req = Some(Box::new(action_req));
    Ok(data)
}

// ---- Dispatch ----

/// Applies pre-dispatch timeout expiry, then routes the request to the
/// appropriate handler and returns the serialized response.
///
/// `js` and `kv` are required only for debug.* kinds.
/// When `debug` is false, debug.* kinds return 501.
pub fn dispatch(
    state: &mut OriginState,
    req: &RawRequest,
    _headers: Option<HashMap<String, String>>,
    _js: Option<&async_nats::jetstream::Context>,
    now: i64,
    _debug: bool,
) -> Option<Vec<u8>> {
    dispatch_with_schedule_limit(state, req, _headers, _js, now, _debug, usize::MAX)
}

pub(crate) fn dispatch_with_schedule_limit(
    state: &mut OriginState,
    req: &RawRequest,
    _headers: Option<HashMap<String, String>>,
    _js: Option<&async_nats::jetstream::Context>,
    now: i64,
    _debug: bool,
    schedule_limit: usize,
) -> Option<Vec<u8>> {
    crate::promises::apply_timeouts(state, now);
    crate::signals::refresh_inboxes(state, now);
    let kind = req.kind.as_str();
    let corr_id = req.head.corr_id.as_str();

    match crate::archive::serve(state, req) {
        Some(crate::archive::Served::Reply(reply)) => return Some(reply),
        Some(crate::archive::Served::From(mut view)) => {
            return dispatch_with_schedule_limit(
                &mut view,
                req,
                _headers,
                _js,
                now,
                _debug,
                schedule_limit,
            );
        }
        Some(crate::archive::Served::Repeat(mut view, run)) => {
            let before = serde_json::to_value(&view).ok();
            let reply = dispatch_with_schedule_limit(
                &mut view,
                req,
                _headers,
                _js,
                now,
                _debug,
                schedule_limit,
            );
            if before.is_some() && before == serde_json::to_value(&view).ok() {
                return reply;
            }
            return Some(crate::archive::run_archived_response(kind, corr_id, &run));
        }
        None => {}
    }

    Some(match kind {
        "promise.get" => match decode::<PromiseGetRequest>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => {
                crate::promises::get_with_journal(state, &req.head, &data.get, data.journal_limit)
            }
        },
        "promise.create" => {
            let data_result = {
                let d: PromiseCreateData = match serde_json::from_str(req.data.get()) {
                    Err(_) => {
                        return Some(crate::protocol::response(kind, corr_id, 400, "bad request"))
                    }
                    Ok(d) => d,
                };
                if let Err(error) = crate::protocol::validate_function_version_tag(&d.tags) {
                    return Some(crate::protocol::invalid_function_version_response(
                        kind, corr_id, &error,
                    ));
                }
                if d.validate().is_err() {
                    return Some(crate::protocol::response(kind, corr_id, 400, "bad request"));
                }
                // cross-field: origin check
                if !req.head.origin.is_empty() {
                    let tag_origin = d
                        .tags
                        .get(crate::protocol::TAG_ORIGIN)
                        .cloned()
                        .unwrap_or_default();
                    if !tag_origin.is_empty() && req.head.origin != tag_origin {
                        return Some(crate::protocol::response(kind, corr_id, 400, "bad request"));
                    }
                }
                d
            };
            crate::promises::handle_promise_create(state, &req.head, &data_result, now)
        }
        "promise.settle" => match decode::<PromiseSettleData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::promises::handle_promise_settle(state, &req.head, &data, now),
        },
        "promise.register_callback" => {
            match decode::<PromiseRegisterCallbackData>(&req.data, &req.head) {
                Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
                Ok(data) => {
                    if data.awaited == data.awaiter {
                        crate::protocol::response(kind, corr_id, 400, "bad request")
                    } else {
                        crate::promises::handle_promise_register_callback(
                            state, &req.head, &data, now,
                        )
                    }
                }
            }
        }
        "promise.register_listener" => {
            match decode::<PromiseRegisterListenerData>(&req.data, &req.head) {
                Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
                Ok(data) => {
                    crate::promises::handle_promise_register_listener(state, &req.head, &data, now)
                }
            }
        }
        "task.get" => match decode::<TaskGetData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::tasks::handle_task_get(state, &req.head, &data, now),
        },
        "task.create" => match decode_task_create(&req.data, &req.head) {
            Err(error) => match error.downcast_ref::<crate::protocol::InvalidFunctionVersion>() {
                Some(version_error) => {
                    crate::protocol::invalid_function_version_response(kind, corr_id, version_error)
                }
                None => crate::protocol::response(kind, corr_id, 400, "bad request"),
            },
            Ok(data) => crate::tasks::handle_task_create(state, &req.head, &data, now),
        },
        "task.acquire" => match decode::<TaskAcquireData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => {
                if let Err(message) = crate::tasks::validate_worker_declaration(&data.declaration) {
                    crate::protocol::response(
                        kind,
                        corr_id,
                        400,
                        serde_json::json!({
                            "code": "invalid_worker_declaration",
                            "message": message,
                        }),
                    )
                } else {
                    crate::tasks::handle_task_acquire(state, &req.head, &data, now)
                }
            }
        },
        "task.release" => match decode::<TaskReleaseData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::tasks::handle_task_release(state, &req.head, &data, now),
        },
        "task.suspend" => match decode_task_suspend(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::tasks::handle_task_suspend(state, &req.head, &data, now),
        },
        "task.halt" => match decode::<TaskHaltData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::tasks::handle_task_halt(state, &req.head, &data, now),
        },
        "task.continue" => match decode::<TaskContinueData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::tasks::handle_task_continue(state, &req.head, &data, now),
        },
        "task.fulfill" => match decode_task_fulfill(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::tasks::handle_task_fulfill(state, &req.head, &data, now),
        },
        "task.fence" => match decode_task_fence(&req.data, &req.head) {
            Err(error) => match error.downcast_ref::<crate::protocol::InvalidFunctionVersion>() {
                Some(version_error) => {
                    crate::protocol::invalid_function_version_response(kind, corr_id, version_error)
                }
                None => crate::protocol::response(kind, corr_id, 400, "bad request"),
            },
            Ok(data) => crate::tasks::handle_task_fence(state, &req.head, &data, now),
        },
        "task.heartbeat" => match decode::<TaskHeartbeatData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::tasks::handle_task_heartbeat(state, &req.head, &data, now),
        },
        "task.timeout" => {
            // Broker-scheduled; bad input is dropped.
            let data: TaskTimeoutData = match serde_json::from_str(req.data.get()) {
                Err(_) => return None,
                Ok(d) => d,
            };
            return crate::tasks::handle_task_timeout(state, &req.head, &data, now);
        }
        "schedule.get" => match decode::<ScheduleGetData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::schedules::handle_schedule_get(state, &req.head, &data, now),
        },
        "schedule.create" => match decode::<ScheduleCreateData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => {
                if let Err(error) =
                    crate::protocol::validate_function_version_tag(&data.promise_tags)
                {
                    crate::protocol::invalid_function_version_response(kind, corr_id, &error)
                } else {
                    crate::schedules::handle_schedule_create(state, &req.head, &data, now)
                }
            }
        },
        "worker.announce" => match decode::<WorkerAnnounceData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => {
                if let Err(message) = crate::tasks::validate_worker_declaration(&data.declaration) {
                    crate::protocol::response(
                        kind,
                        corr_id,
                        400,
                        serde_json::json!({
                            "code": "invalid_worker_declaration",
                            "message": message,
                        }),
                    )
                } else {
                    crate::tasks::handle_worker_announce(state, &req.head, &data, now)
                }
            }
        },
        "schedule.delete" => match decode::<ScheduleDeleteData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::schedules::handle_schedule_delete(state, &req.head, &data, now),
        },
        "schedule.timeout" => {
            // Broker-scheduled; bad input is dropped.
            let data: ScheduleTimeoutData = match serde_json::from_str(req.data.get()) {
                Err(_) => return None,
                Ok(d) => d,
            };
            return crate::schedules::handle_schedule_timeout_bounded(
                state,
                &req.head,
                &data,
                now,
                schedule_limit,
            );
        }
        "promise.timeout" => {
            // applyTimeouts already handled a due expiry. A delivery ahead of
            // the deadline re-arms the timeout so the promise is not left
            // without one.
            let data: crate::protocol::PromiseTimeoutData =
                match serde_json::from_str(req.data.get()) {
                    Err(_) => return None,
                    Ok(d) => d,
                };
            if let Some(promise) = state.promises.get(&data.id) {
                if promise.is_pending()
                    && promise.timeout_at == data.timeout_at
                    && data.timeout_at > now
                {
                    crate::promises::append_promise_timeout(state, &data.id);
                }
            }
            return None;
        }
        "promise.search" => match decode::<PromiseSearchData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => match crate::archive::archived_run(req) {
                Some(_) if !state.archives.is_view() => {
                    crate::protocol::response(kind, corr_id, 404, "run archive not found")
                }
                _ => crate::promises::handle_promise_search(state, &req.head, &data, now),
            },
        },
        crate::archive::ARCHIVE_CREATE_KIND => {
            match decode::<crate::archive::ArchiveCreateData>(&req.data, &req.head) {
                Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
                Ok(data) => crate::archive::handle_archive_create(state, &req.head, &data, now),
            }
        }
        crate::archive::ARCHIVE_GET_KIND => {
            match decode::<crate::archive::ArchiveGetData>(&req.data, &req.head) {
                Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
                Ok(data) => crate::archive::handle_archive_get(state, &req.head, &data),
            }
        }
        crate::archive::ARCHIVE_DELETE_KIND => {
            match decode::<crate::archive::ArchiveDeleteData>(&req.data, &req.head) {
                Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
                Ok(data) => crate::archive::handle_archive_delete(state, &req.head, &data, now),
            }
        }
        "task.search" => match decode::<TaskSearchData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::tasks::handle_task_search(state, &req.head, &data, now),
        },
        "run.inspect" => match decode::<PromiseGetData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => match crate::journal::inspect_state(state, &data.id, now) {
                Some(inspection) => crate::protocol::response(kind, corr_id, 200, inspection),
                None => crate::protocol::response(kind, corr_id, 404, "not found"),
            },
        },
        "schedule.search" => match decode::<ScheduleSearchData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::schedules::handle_schedule_search(state, &req.head, &data, now),
        },
        "object.invoke" => crate::invocations::handle(state, corr_id, &req.data, now),
        "object.get" => match decode::<ObjectGetData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::objects::get(state, corr_id, &data),
        },
        "object.turn" => match decode::<crate::protocol::ObjectTurnData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::objects::turn(state, corr_id, data, now),
        },
        "object.commit" | "object.turn.commit" => {
            match decode::<ObjectCommitData>(&req.data, &req.head) {
                Ok(data) if data.turn_token.is_some() == (kind == "object.turn.commit") => {
                    crate::objects::commit(state, kind, corr_id, data, now)
                }
                _ => crate::protocol::response(kind, corr_id, 400, "bad request"),
            }
        }
        "signal.send" => match decode::<SignalSendData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::signals::handle_signal_send(state, &req.head, &data, now),
        },
        "signal.receive" => match decode::<SignalReceiveData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::signals::handle_signal_receive(state, &req.head, &data, now),
        },
        "signal.receipt" => match decode::<SignalReceiptData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::signals::handle_signal_receipt(state, &req.head, &data, now),
        },
        "signal.close" => match decode::<SignalCloseData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::signals::handle_signal_close(state, &req.head, &data, now),
        },
        "signal.bind" => match decode::<SignalBindData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::signals::handle_signal_bind(state, &req.head, &data, now),
        },
        "cancel.request" => match decode::<CancelRequestData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::cancellation::handle_cancel_request(state, &req.head, &data, now),
        },
        "cancel.get" => match decode::<CancelGetData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::cancellation::handle_cancel_get(state, &req.head, &data, now),
        },
        "cancel.ack" => match decode::<CancelAckData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::cancellation::handle_cancel_ack(state, &req.head, &data, now),
        },
        "cancel.reconcile" => match decode::<CancelReconcileData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::cancellation::handle_cancel_reconcile(state, &req.head, &data, now),
        },
        "compensation.begin" => match decode::<CompensationBeginData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => {
                crate::compensation::handle_compensation_begin(state, &req.head, &data, now)
            }
        },
        "compensation.action_report" => {
            match decode::<CompensationReportActionData>(&req.data, &req.head) {
                Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
                Ok(data) => crate::compensation::handle_compensation_report_action(
                    state, &req.head, &data, now,
                ),
            }
        }
        "compensation.intervention_open" => {
            match decode::<CompensationOpenInterventionData>(&req.data, &req.head) {
                Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
                Ok(data) => crate::compensation::handle_compensation_open_intervention(
                    state, &req.head, &data, now,
                ),
            }
        }
        "compensation.resolve" => match decode::<CompensationResolveData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => {
                crate::compensation::handle_compensation_resolve(state, &req.head, &data, now)
            }
        },
        "compensation.get" => match decode::<CompensationGetData>(&req.data, &req.head) {
            Err(_) => crate::protocol::response(kind, corr_id, 400, "bad request"),
            Ok(data) => crate::compensation::handle_compensation_get(state, &req.head, &data, now),
        },
        "debug.start" => crate::protocol::response(kind, corr_id, 501, "not implemented"),
        "debug.stop" | "debug.reset" | "debug.tick" | "debug.snap" => {
            crate::protocol::response(kind, corr_id, 501, "not implemented")
        }
        _ => crate::protocol::response(kind, corr_id, 400, "bad request"),
    })
}

/// Synchronous dispatch used inside debug.tick (no async handlers needed there).
pub fn dispatch_debug(
    state: &mut OriginState,
    req: &RawRequest,
    headers: Option<HashMap<String, String>>,
    _kv: &async_nats::jetstream::kv::Store,
    now: i64,
    debug: bool,
) {
    let _ = dispatch(state, req, headers, None, now, debug);
}
