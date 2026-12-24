//! Engine-generated cross-SDK conformance fixtures.
//!
//! `check_conformance_fixtures` regenerates in memory and deep-compares the
//! committed JSON files. If a committed file is missing, it fails with a clear
//! message.
//!
//! `regenerate_conformance_fixtures` is `#[ignore]`d and must be run explicitly
//! to overwrite the committed files after an intentional contract change.
//!
//! Run regeneration:
//!
//!   cargo test --test conformance_fixtures_test regenerate_conformance_fixtures -- --ignored
//!
//! Run verification:
//!
//!   cargo test --test conformance_fixtures_test check_conformance_fixtures

use durable_nats::connectrpc::proto::durable_nats::v1::{
    Promise as ProtoPromise, PromiseServiceCreateResponse, PromiseServiceRegisterCallbackResponse,
    Schedule as ProtoSchedule, ScheduleServiceCreateResponse, ScheduleServiceGetResponse,
    Task as ProtoTask, TaskServiceAcquireResponse, TaskServiceCreateResponse,
    TaskServiceFenceResponse, TaskServiceFulfillResponse, TaskServiceSuspendResponse,
    Value as ProtoValue,
};
use durable_nats::handler::dispatch;
use durable_nats::protocol::{RawRequest, RequestHead, VERSION};
use durable_nats::store::OriginState;
use serde_json::{json, Value as JsonValue};

// ---- Constants ----

const NOW_BASE: i64 = 1_700_000_000_000;
const PROMISE_TIMEOUT: i64 = 1_700_000_000_000 + 86_400_000;
const ORIGIN: &str = "test-origin";

// ---- Helpers ----

fn make_head(corr_id: &str) -> RequestHead {
    RequestHead {
        corr_id: corr_id.to_owned(),
        version: VERSION.to_owned(),
        origin: ORIGIN.to_owned(),
        debug_time: None,
    }
}

fn make_raw(kind: &str, head: RequestHead, data: JsonValue) -> RawRequest {
    let data_str = serde_json::to_string(&data).unwrap();
    RawRequest {
        kind: kind.to_owned(),
        head,
        data: serde_json::value::RawValue::from_string(data_str).unwrap(),
    }
}

fn dispatch_and_parse(state: &mut OriginState, req: RawRequest) -> JsonValue {
    let raw = dispatch(state, &req, None, None, NOW_BASE, false)
        .expect("dispatch returned None for a non-timeout kind");
    serde_json::from_slice(&raw).expect("dispatch produced invalid JSON")
}

// ---- Wire scenario generator ----

fn wire_scenario_steps() -> Vec<JsonValue> {
    let mut state = OriginState::new(ORIGIN);
    let mut steps: Vec<JsonValue> = Vec::new();

    // Step 1: promise.create (bare, no tags)
    let req = make_raw(
        "promise.create",
        make_head("c01"),
        json!({
            "id": "promise-bare",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": {}
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 1,
        "description": "promise.create bare (no tags, no task)",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // promise.create with workflow:external: the awaited promise for the
    // suspend/wake chain below; suspend awaiteds must be external.
    let req = make_raw(
        "promise.create",
        make_head("c01b"),
        json!({
            "id": "promise-ext",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": { "workflow:external": "true" }
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 2,
        "description": "promise.create promise-ext (workflow:external, no task)",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 2: promise.create with workflow:target (creates pending task)
    let req = make_raw(
        "promise.create",
        make_head("c02"),
        json!({
            "id": "task-main",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": {
                "workflow:target": "nats://workers/main"
            }
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 3,
        "description": "promise.create with workflow:target (creates pending task at version 0)",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 3: promise.get
    let req = make_raw(
        "promise.get",
        make_head("c03"),
        json!({ "id": "task-main" }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 4,
        "description": "promise.get for task-main",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 4: task.create (re-acquire the pending task)
    let action_envelope = json!({
        "kind": "promise.create",
        "head": {
            "corrId": "c04-action",
            "version": VERSION,
            "workflow:origin": ORIGIN,
        },
        "data": {
            "id": "task-main",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": {
                "workflow:target": "nats://workers/main"
            }
        }
    });
    let req = make_raw(
        "task.create",
        make_head("c04"),
        json!({
            "pid": "pid-worker-1",
            "ttl": 30000,
            "action": action_envelope,
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    // task-main is now acquired at version=1
    steps.push(json!({
        "step": 5,
        "description": "task.create re-acquires pending task-main -> version 1, state acquired",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 5: task.heartbeat
    let req = make_raw(
        "task.heartbeat",
        make_head("c05"),
        json!({
            "pid": "pid-worker-1",
            "tasks": [{"id": "task-main", "version": 1}]
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 6,
        "description": "task.heartbeat for task-main at version 1",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // task.suspend awaiting the non-external promise-bare -> 422; suspend
    // awaiteds must be external, the same guard register_callback and
    // register_listener carry.
    let bad_action = json!({
        "kind": "promise.register_callback",
        "head": {
            "corrId": "c06a-action",
            "version": VERSION,
        },
        "data": {
            "awaiter": "task-main",
            "awaited": "promise-bare"
        }
    });
    let req = make_raw(
        "task.suspend",
        make_head("c06a"),
        json!({
            "id": "task-main",
            "version": 1,
            "actions": [bad_action]
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 7,
        "description": "task.suspend task-main awaiting non-external promise-bare -> 422",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // task.suspend with a duplicated awaited id -> 400 at decode.
    let dup_action_a = json!({
        "kind": "promise.register_callback",
        "head": {
            "corrId": "c06b-action1",
            "version": VERSION,
        },
        "data": {
            "awaiter": "task-main",
            "awaited": "promise-ext"
        }
    });
    let dup_action_b = json!({
        "kind": "promise.register_callback",
        "head": {
            "corrId": "c06b-action2",
            "version": VERSION,
        },
        "data": {
            "awaiter": "task-main",
            "awaited": "promise-ext"
        }
    });
    let req = make_raw(
        "task.suspend",
        make_head("c06b"),
        json!({
            "id": "task-main",
            "version": 1,
            "actions": [dup_action_a, dup_action_b]
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 8,
        "description": "task.suspend task-main with a duplicated awaited id -> 400 bad request",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 6: task.suspend (registering callback on pending promise-ext)
    // actions elements must be JSON objects (full RawRequest envelopes),
    // NOT JSON strings. The decoder does from_str(raw_action.get()) expecting an object.
    let callback_action = json!({
        "kind": "promise.register_callback",
        "head": {
            "corrId": "c06-action",
            "version": VERSION,
        },
        "data": {
            "awaiter": "task-main",
            "awaited": "promise-ext"
        }
    });
    let req = make_raw(
        "task.suspend",
        make_head("c06"),
        json!({
            "id": "task-main",
            "version": 1,
            "actions": [callback_action]
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    // task-main is now suspended; callback registered on promise-ext
    steps.push(json!({
        "step": 9,
        "description": "task.suspend task-main (version 1) awaiting promise-ext; returns 200 (suspended)",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 7: promise.settle promise-ext -> wakes task-main (task goes pending, version still 1)
    let req = make_raw(
        "promise.settle",
        make_head("c07"),
        json!({
            "id": "promise-ext",
            "state": "resolved",
            "value": {}
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 10,
        "description": "promise.settle promise-ext as resolved; wakes suspended task-main",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 8: task.acquire after wake (task-main is pending at version=1)
    let req = make_raw(
        "task.acquire",
        make_head("c08"),
        json!({
            "id": "task-main",
            "version": 1,
            "pid": "pid-worker-1",
            "ttl": 30000
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    // task-main is now acquired at version=2
    steps.push(json!({
        "step": 11,
        "description": "task.acquire task-main at version 1 -> version 2, state acquired",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 9: task.fulfill task-main (version=2), settles task-main promise as resolved
    let fulfill_action = json!({
        "kind": "promise.settle",
        "head": {
            "corrId": "c09-action",
            "version": VERSION,
            "workflow:origin": ORIGIN,
        },
        "data": {
            "id": "task-main",
            "state": "resolved",
            "value": {}
        }
    });
    let req = make_raw(
        "task.fulfill",
        make_head("c09"),
        json!({
            "id": "task-main",
            "version": 2,
            "action": fulfill_action,
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 12,
        "description": "task.fulfill task-main at version 2, settles promise as resolved",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 10: promise.get of the settled promise-ext
    let req = make_raw(
        "promise.get",
        make_head("c10"),
        json!({ "id": "promise-ext" }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 13,
        "description": "promise.get promise-ext (now settled/resolved)",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 11: promise.register_listener on settled promise-ext -> 200 with
    // the settled record, no registration (the settled else-branch).
    let req = make_raw(
        "promise.register_listener",
        make_head("c11"),
        json!({
            "awaited": "promise-ext",
            "address": "_INBOX.conf-test"
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 14,
        "description": "promise.register_listener on settled promise-ext with address _INBOX.conf-test -> 200, settled record, no registration",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // promise.register_listener on the pending non-external promise-bare -> 422.
    let req = make_raw(
        "promise.register_listener",
        make_head("c11b"),
        json!({
            "awaited": "promise-bare",
            "address": "_INBOX.conf-test"
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 15,
        "description": "promise.register_listener on non-external promise-bare -> 422",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 12: schedule.create
    let req = make_raw(
        "schedule.create",
        make_head("c12"),
        json!({
            "id": "sched-1",
            "cron": "0 * * * *",
            "promiseId": "sched-p-{{.id}}",
            "promiseTimeout": 60000,
            "promiseParam": {},
            "promiseTags": {}
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 16,
        "description": "schedule.create sched-1 with cron=0 * * * * (every hour at minute 0)",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 13: schedule.get
    let req = make_raw("schedule.get", make_head("c13"), json!({ "id": "sched-1" }));
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 17,
        "description": "schedule.get sched-1",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 14: schedule.delete
    let req = make_raw(
        "schedule.delete",
        make_head("c14"),
        json!({ "id": "sched-1" }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 18,
        "description": "schedule.delete sched-1",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 15: promise.get 404 (non-existent promise)
    let req = make_raw(
        "promise.get",
        make_head("c15"),
        json!({ "id": "no-such-promise" }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 19,
        "description": "promise.get no-such-promise -> 404",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 16: task.acquire 409 conflict (task-main is fulfilled)
    let req = make_raw(
        "task.acquire",
        make_head("c16"),
        json!({
            "id": "task-main",
            "version": 2,
            "pid": "pid-worker-2",
            "ttl": 30000
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 20,
        "description": "task.acquire task-main (now fulfilled) -> 409 conflict",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 17: schedule.create 400 (invalid cron expression)
    let req = make_raw(
        "schedule.create",
        make_head("c17"),
        json!({
            "id": "sched-bad",
            "cron": "not-a-cron",
            "promiseId": "p-{{.id}}",
            "promiseTimeout": 60000,
            "promiseParam": {},
            "promiseTags": {}
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 21,
        "description": "schedule.create with invalid cron -> 400 bad request",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 18: task.create with a targetless nested action (no workflow:target
    // tag) on a fresh promise id -> 400. Upstream's spec re-added the
    // requirement that a task.create action must carry a non-empty
    // workflow:target tag, so this now rejects before creating anything.
    let action_envelope = json!({
        "kind": "promise.create",
        "head": {
            "corrId": "c18-action",
            "version": VERSION,
            "workflow:origin": ORIGIN,
        },
        "data": {
            "id": "task-targetless",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": {}
        }
    });
    let req = make_raw(
        "task.create",
        make_head("c18"),
        json!({
            "pid": "pid-worker-3",
            "ttl": 30000,
            "action": action_envelope,
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 22,
        "description": "task.create with a targetless nested action (no workflow:target tag) -> 400 bad request, nothing created",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 19: promise.create with workflow:target on a fresh id, standing in
    // for the old targetless-create scenario so promise.settle/task.get
    // coverage below still exercises a real promise+task pair.
    let req = make_raw(
        "promise.create",
        make_head("c19a"),
        json!({
            "id": "task-aux",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": { "workflow:target": "nats://workers/aux" }
        }),
    );
    let _resp = dispatch_and_parse(&mut state, req.clone());

    // promise.settle on task-aux -> 200.
    let req = make_raw(
        "promise.settle",
        make_head("c19"),
        json!({
            "id": "task-aux",
            "state": "resolved",
            "value": {}
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 23,
        "description": "promise.settle task-aux as resolved",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 20: task.get on the now-settled task-aux -> 200, task observed as
    // fulfilled (resumes cleared, ttl/pid dropped) because its backing
    // promise is no longer live, even though the stored task is still
    // internally "acquired".
    let req = make_raw("task.get", make_head("c20"), json!({ "id": "task-aux" }));
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 24,
        "description": "task.get task-aux -> 200, observed fulfilled since its backing promise settled",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // promise.create bare (no tags) on a fresh id, setup for the next step.
    let req = make_raw(
        "promise.create",
        make_head("c21"),
        json!({
            "id": "promise-existing-bare",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": {}
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 25,
        "description": "promise.create bare promise-existing-bare (setup for the next step's 400 case)",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // task.create whose nested action is targetless and targets an
    // existing targetless promise -> 400. The action's own workflow:target
    // check runs before the existing-promise-has-no-target 422 check, so a
    // targetless action 400s regardless of what the pre-existing promise
    // looks like.
    let action_envelope = json!({
        "kind": "promise.create",
        "head": {
            "corrId": "c22-action",
            "version": VERSION,
            "workflow:origin": ORIGIN,
        },
        "data": {
            "id": "promise-existing-bare",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": {}
        }
    });
    let req = make_raw(
        "task.create",
        make_head("c22"),
        json!({
            "pid": "pid-worker-3",
            "ttl": 30000,
            "action": action_envelope,
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 26,
        "description": "task.create with a targetless action targeting existing targetless promise-existing-bare -> 400 bad request",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    // Step 23: promise.register_callback where the awaited promise
    // (task-aux, settled in step 19) is already settled -> 200, returning the
    // settled record. The awaiter (task-main, fulfilled since step 9) is a
    // valid targeted promise so the 422 guards pass; the already-fulfilled
    // awaiter is skipped by enqueue_resume (no wake, no buffered resume),
    // diverging from the spec's "report and do nothing" by attempting the
    // resume regardless, converging on the same observable response.
    let req = make_raw(
        "promise.register_callback",
        make_head("c23"),
        json!({
            "awaiter": "task-main",
            "awaited": "task-aux"
        }),
    );
    let resp = dispatch_and_parse(&mut state, req.clone());
    steps.push(json!({
        "step": 27,
        "description": "promise.register_callback awaiter=task-main (fulfilled) awaited=task-aux (already settled, external via target) -> 200 returning the settled record",
        "request": serde_json::to_value(&req).unwrap(),
        "response": resp,
    }));

    steps
}

fn wire_scenario() -> JsonValue {
    json!({
        "version": VERSION,
        "origin": ORIGIN,
        "nowBase": NOW_BASE,
        "steps": wire_scenario_steps(),
    })
}

// ---- Proto body helpers ----

fn proto_promise(
    id: &str,
    state_str: &str,
    timeout_at: i64,
    created_at: i64,
    settled_at: Option<i64>,
    settlement_seq: Option<u64>,
    tags: serde_json::Map<String, JsonValue>,
) -> ProtoPromise {
    ProtoPromise {
        id: id.to_owned(),
        state: state_str.to_owned(),
        param: buffa::MessageField::some(ProtoValue::default()),
        value: buffa::MessageField::some(ProtoValue::default()),
        tags: tags
            .into_iter()
            .map(|(k, v)| (k, v.as_str().unwrap_or("").to_owned()))
            .collect(),
        timeout_at,
        created_at,
        settled_at,
        settlement_seq,
        ..Default::default()
    }
}

fn proto_task(
    id: &str,
    state_str: &str,
    version: i32,
    pid: Option<&str>,
    ttl: Option<i64>,
    attempt: Option<u64>,
) -> ProtoTask {
    ProtoTask {
        id: id.to_owned(),
        state: state_str.to_owned(),
        version,
        resumes: vec![],
        ttl,
        pid: pid.map(str::to_owned),
        attempt,
        ..Default::default()
    }
}

fn proto_schedule(
    id: &str,
    cron: &str,
    promise_id: &str,
    promise_timeout: i64,
    created_at: i64,
    next_run_at: i64,
) -> ProtoSchedule {
    ProtoSchedule {
        id: id.to_owned(),
        cron: cron.to_owned(),
        promise_id: promise_id.to_owned(),
        promise_timeout,
        promise_param: buffa::MessageField::some(ProtoValue::default()),
        promise_tags: Default::default(),
        created_at,
        next_run_at,
        last_run_at: None,
        ..Default::default()
    }
}

// ---- HTTP translation generator ----

fn http_translation() -> JsonValue {
    // Each `responses` case documents:
    //   body: the Connect-RPC HTTP response body (proto3 JSON, produced by serde-serializing
    //         a real proto response struct).
    //   engineResponse: the NATS wire envelope an SDK must reconstruct from (httpStatus, body).
    // Each `requests` case documents:
    //   envelope: the full NATS wire request envelope.
    //   expected: the HTTP endpoint (service+method) and the JSON body the SDK must POST.

    let mut state = OriginState::new(ORIGIN);

    // Pre-populate state so the engine can produce realistic responses.

    // 1. promise.create bare (no tags, no task)
    let r = make_raw(
        "promise.create",
        make_head("ht-c01"),
        json!({
            "id": "ht-promise-bare",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": {}
        }),
    );
    let bare_resp = dispatch_and_parse(&mut state, r);

    // 1b. promise.create with workflow:external: the awaited promise for the
    // suspend/wake chain below; suspend awaiteds must be external.
    let r = make_raw(
        "promise.create",
        make_head("ht-c01b"),
        json!({
            "id": "ht-promise-ext",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": { "workflow:external": "true" }
        }),
    );
    let _r = dispatch_and_parse(&mut state, r);

    // 2. promise.create with target -> pending task at version 0
    let r = make_raw(
        "promise.create",
        make_head("ht-c02"),
        json!({
            "id": "ht-task-1",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": { "workflow:target": "nats://workers/main" }
        }),
    );
    let _r = dispatch_and_parse(&mut state, r);

    // 3. task.create re-acquires the pending task -> version 1, acquired
    let action = json!({
        "kind": "promise.create",
        "head": { "corrId": "ht-c03-action", "version": VERSION, "workflow:origin": ORIGIN },
        "data": {
            "id": "ht-task-1",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": { "workflow:target": "nats://workers/main" }
        }
    });
    let r = make_raw(
        "task.create",
        make_head("ht-c03"),
        json!({
            "pid": "pid-ht-1",
            "ttl": 30000,
            "action": action,
        }),
    );
    let task_create_resp = dispatch_and_parse(&mut state, r);

    // 4. task.suspend (registers callback on ht-promise-ext, still pending)
    // actions elements must be inline JSON objects (full RawRequest envelopes), not JSON strings.
    let cb = json!({
        "kind": "promise.register_callback",
        "head": { "corrId": "ht-c04a", "version": VERSION },
        "data": { "awaiter": "ht-task-1", "awaited": "ht-promise-ext" }
    });
    let r = make_raw(
        "task.suspend",
        make_head("ht-c04"),
        json!({
            "id": "ht-task-1",
            "version": 1,
            "actions": [cb]
        }),
    );
    let task_suspend_resp = dispatch_and_parse(&mut state, r);

    // 5. promise.settle wakes the suspended task
    let r = make_raw(
        "promise.settle",
        make_head("ht-c05"),
        json!({
            "id": "ht-promise-ext",
            "state": "resolved",
            "value": {}
        }),
    );
    let _r = dispatch_and_parse(&mut state, r);

    // 6. task.acquire after wake -> version 2, acquired
    let r = make_raw(
        "task.acquire",
        make_head("ht-c06"),
        json!({
            "id": "ht-task-1",
            "version": 1,
            "pid": "pid-ht-1",
            "ttl": 30000
        }),
    );
    let task_acquire_resp = dispatch_and_parse(&mut state, r);

    // 7. task.fulfill at version 2
    let fa = json!({
        "kind": "promise.settle",
        "head": { "corrId": "ht-c07a", "version": VERSION, "workflow:origin": ORIGIN },
        "data": { "id": "ht-task-1", "state": "resolved", "value": {} }
    });
    let r = make_raw(
        "task.fulfill",
        make_head("ht-c07"),
        json!({
            "id": "ht-task-1",
            "version": 2,
            "action": fa,
        }),
    );
    let task_fulfill_resp = dispatch_and_parse(&mut state, r);

    // 8. promise.register_callback on a settled, externally-targeted promise
    // (immediate). ht-promise-bare cannot be used here since it carries no
    // target/timer/workflow:external tag and is therefore not external.
    let r = make_raw(
        "promise.create",
        make_head("ht-c08a"),
        json!({
            "id": "ht-task-2",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": { "workflow:target": "nats://workers/main" }
        }),
    );
    let _r = dispatch_and_parse(&mut state, r);
    let r = make_raw(
        "promise.create",
        make_head("ht-c08b"),
        json!({
            "id": "ht-promise-external-settled",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": { "workflow:target": "nats://workers/other" }
        }),
    );
    let _r = dispatch_and_parse(&mut state, r);
    let r = make_raw(
        "promise.settle",
        make_head("ht-c08c"),
        json!({
            "id": "ht-promise-external-settled",
            "state": "resolved",
            "value": {}
        }),
    );
    let _r = dispatch_and_parse(&mut state, r);
    let r = make_raw(
        "promise.register_callback",
        make_head("ht-c08"),
        json!({
            "awaiter": "ht-task-2",
            "awaited": "ht-promise-external-settled"
        }),
    );
    let callback_resp = dispatch_and_parse(&mut state, r);

    // 9. schedule.create
    let r = make_raw(
        "schedule.create",
        make_head("ht-c09"),
        json!({
            "id": "ht-sched-1",
            "cron": "0 * * * *",
            "promiseId": "ht-sched-p-{{.id}}",
            "promiseTimeout": 60000,
            "promiseParam": {},
            "promiseTags": {}
        }),
    );
    let schedule_create_resp = dispatch_and_parse(&mut state, r);
    let schedule_next_run_at = schedule_create_resp["data"]["schedule"]["nextRunAt"]
        .as_i64()
        .expect("schedule nextRunAt must be an integer");

    // 10. schedule.get
    let r = make_raw(
        "schedule.get",
        make_head("ht-c10"),
        json!({ "id": "ht-sched-1" }),
    );
    let schedule_get_resp = dispatch_and_parse(&mut state, r);

    // 11. promise.get 404
    let r = make_raw(
        "promise.get",
        make_head("ht-c11"),
        json!({ "id": "not-found" }),
    );
    let not_found_resp = dispatch_and_parse(&mut state, r);

    // 11b. task.create targeting an existing targetless promise -> 400
    let r = make_raw(
        "promise.create",
        make_head("ht-c11ba"),
        json!({
            "id": "ht-promise-existing-bare",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": {}
        }),
    );
    let _r = dispatch_and_parse(&mut state, r);
    let action = json!({
        "kind": "promise.create",
        "head": { "corrId": "ht-c11bb", "version": VERSION, "workflow:origin": ORIGIN },
        "data": {
            "id": "ht-promise-existing-bare",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": {}
        }
    });
    let r = make_raw(
        "task.create",
        make_head("ht-c11b"),
        json!({
            "pid": "pid-ht-3",
            "ttl": 30000,
            "action": action,
        }),
    );
    let bad_request_resp = dispatch_and_parse(&mut state, r);

    // 12+13. task.fence (create + settle actions)
    let r = make_raw(
        "promise.create",
        make_head("ht-c12a"),
        json!({
            "id": "ht-task-fence",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": { "workflow:target": "nats://workers/fence" }
        }),
    );
    let _r = dispatch_and_parse(&mut state, r);
    let fence_action_env = json!({
        "kind": "promise.create",
        "head": { "corrId": "ht-c12a2", "version": VERSION, "workflow:origin": ORIGIN },
        "data": {
            "id": "ht-task-fence",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": { "workflow:target": "nats://workers/fence" }
        }
    });
    let r = make_raw(
        "task.create",
        make_head("ht-c12"),
        json!({
            "pid": "pid-ht-2",
            "ttl": 30000,
            "action": fence_action_env,
        }),
    );
    let _r = dispatch_and_parse(&mut state, r);

    let fence_create_action = json!({
        "kind": "promise.create",
        "head": { "corrId": "ht-c13a", "version": VERSION, "workflow:origin": ORIGIN },
        "data": {
            "id": "child-promise-1",
            "timeoutAt": PROMISE_TIMEOUT,
            "param": {},
            "tags": {}
        }
    });
    let r = make_raw(
        "task.fence",
        make_head("ht-c13"),
        json!({
            "id": "ht-task-fence",
            "version": 1,
            "action": fence_create_action,
        }),
    );
    let task_fence_create_resp = dispatch_and_parse(&mut state, r);

    let fence_settle_action = json!({
        "kind": "promise.settle",
        "head": { "corrId": "ht-c14a", "version": VERSION, "workflow:origin": ORIGIN },
        "data": { "id": "child-promise-1", "state": "resolved", "value": {} }
    });
    let r = make_raw(
        "task.fence",
        make_head("ht-c14"),
        json!({
            "id": "ht-task-fence",
            "version": 1,
            "action": fence_settle_action,
        }),
    );
    let task_fence_settle_resp = dispatch_and_parse(&mut state, r);

    // 14. promise.register_listener on settled promise
    let r = make_raw(
        "promise.register_listener",
        make_head("ht-c15"),
        json!({
            "awaited": "ht-promise-bare",
            "address": "_INBOX.ht-test"
        }),
    );
    let register_listener_resp = dispatch_and_parse(&mut state, r);

    // ---- Build proto HTTP bodies ----
    // These are what the Connect-RPC HTTP server returns. int64 fields serialize
    // as quoted strings; int32 fields as numbers; empty maps/messages are omitted.

    let pending_promise_proto = proto_promise(
        "ht-promise-bare",
        "pending",
        PROMISE_TIMEOUT,
        NOW_BASE,
        None,
        None,
        serde_json::Map::new(),
    );
    let promise_create_body = serde_json::to_value(PromiseServiceCreateResponse {
        promise: buffa::MessageField::from(Some(pending_promise_proto.clone())),
        status: 200,
        ..Default::default()
    })
    .unwrap();

    let task_1_proto = proto_task(
        "ht-task-1",
        "acquired",
        1,
        Some("pid-ht-1"),
        Some(30000),
        Some(1),
    );
    let task_1_promise_proto = proto_promise(
        "ht-task-1",
        "pending",
        PROMISE_TIMEOUT,
        NOW_BASE,
        None,
        None,
        [(
            "workflow:target".to_owned(),
            serde_json::Value::String("nats://workers/main".to_owned()),
        )]
        .into_iter()
        .collect(),
    );
    let task_create_body = serde_json::to_value(TaskServiceCreateResponse {
        task: buffa::MessageField::from(Some(task_1_proto.clone())),
        status: 200,
        promise: buffa::MessageField::from(Some(task_1_promise_proto.clone())),
        preload: vec![],
        ..Default::default()
    })
    .unwrap();

    let task_1_acquired_v2 = proto_task(
        "ht-task-1",
        "acquired",
        2,
        Some("pid-ht-1"),
        Some(30000),
        Some(1),
    );
    let task_acquire_body = serde_json::to_value(TaskServiceAcquireResponse {
        task: buffa::MessageField::from(Some(task_1_acquired_v2)),
        status: 200,
        promise: buffa::MessageField::from(Some(task_1_promise_proto.clone())),
        preload: vec![],
        ..Default::default()
    })
    .unwrap();

    let task_suspend_body = serde_json::to_value(TaskServiceSuspendResponse {
        status: 200,
        preload: vec![],
        ..Default::default()
    })
    .unwrap();

    let resolved_promise_proto = proto_promise(
        "ht-task-1",
        "resolved",
        PROMISE_TIMEOUT,
        NOW_BASE,
        Some(NOW_BASE),
        Some(2),
        [(
            "workflow:target".to_owned(),
            serde_json::Value::String("nats://workers/main".to_owned()),
        )]
        .into_iter()
        .collect(),
    );
    let task_fulfill_body = serde_json::to_value(TaskServiceFulfillResponse {
        status: 200,
        promise: buffa::MessageField::from(Some(resolved_promise_proto)),
        ..Default::default()
    })
    .unwrap();

    let settled_external_proto = proto_promise(
        "ht-promise-external-settled",
        "resolved",
        PROMISE_TIMEOUT,
        NOW_BASE,
        Some(NOW_BASE),
        Some(3),
        [(
            "workflow:target".to_owned(),
            serde_json::Value::String("nats://workers/other".to_owned()),
        )]
        .into_iter()
        .collect(),
    );
    let callback_body = serde_json::to_value(PromiseServiceRegisterCallbackResponse {
        status: 200,
        promise: buffa::MessageField::from(Some(settled_external_proto.clone())),
        ..Default::default()
    })
    .unwrap();

    let sched_proto = proto_schedule(
        "ht-sched-1",
        "0 * * * *",
        "ht-sched-p-{{.id}}",
        60000,
        NOW_BASE,
        schedule_next_run_at,
    );
    let schedule_create_body = serde_json::to_value(ScheduleServiceCreateResponse {
        schedule: buffa::MessageField::from(Some(sched_proto.clone())),
        status: 200,
        ..Default::default()
    })
    .unwrap();
    let schedule_get_body = serde_json::to_value(ScheduleServiceGetResponse {
        schedule: buffa::MessageField::from(Some(sched_proto)),
        ..Default::default()
    })
    .unwrap();

    let not_found_body = json!({ "code": "not_found", "message": "not found" });
    let bad_request_body = json!({ "code": "invalid_argument", "message": "bad request" });
    let not_external_body =
        json!({ "code": "failed_precondition", "message": "awaited promise is not external" });

    let child_promise_proto = proto_promise(
        "child-promise-1",
        "pending",
        PROMISE_TIMEOUT,
        NOW_BASE,
        None,
        None,
        serde_json::Map::new(),
    );
    let task_fence_create_body = serde_json::to_value(TaskServiceFenceResponse {
        status: 200,
        action_status: 200,
        action_promise: buffa::MessageField::from(Some(child_promise_proto.clone())),
        preload: vec![],
        ..Default::default()
    })
    .unwrap();

    let child_promise_resolved_proto = proto_promise(
        "child-promise-1",
        "resolved",
        PROMISE_TIMEOUT,
        NOW_BASE,
        Some(NOW_BASE),
        Some(4),
        serde_json::Map::new(),
    );
    let task_fence_settle_body = serde_json::to_value(TaskServiceFenceResponse {
        status: 200,
        action_status: 200,
        action_promise: buffa::MessageField::from(Some(child_promise_resolved_proto)),
        preload: vec![],
        ..Default::default()
    })
    .unwrap();

    // ---- Request mapping cases ----
    // envelope: full NATS wire request; expected: HTTP endpoint + body the SDK must POST.

    let requests = json!([
        {
            "case": "promise.get",
            "envelope": serde_json::to_value(make_raw("promise.get", make_head("req-c01"), json!({ "id": "some-promise" }))).unwrap(),
            "expected": {
                "service": "PromiseService",
                "method": "Get",
                "body": { "origin": ORIGIN, "id": "some-promise" }
            }
        },
        {
            "case": "promise.create",
            "envelope": serde_json::to_value(make_raw("promise.create", make_head("req-c02"), json!({
                "id": "p-1",
                "timeoutAt": PROMISE_TIMEOUT,
                "param": {},
                "tags": {}
            }))).unwrap(),
            "expected": {
                "service": "PromiseService",
                "method": "Create",
                "body": { "origin": ORIGIN, "id": "p-1", "timeoutAt": PROMISE_TIMEOUT, "param": {}, "tags": {} }
            }
        },
        {
            "case": "promise.settle",
            "envelope": serde_json::to_value(make_raw("promise.settle", make_head("req-c03"), json!({
                "id": "p-1",
                "state": "resolved",
                "value": {}
            }))).unwrap(),
            "expected": {
                "service": "PromiseService",
                "method": "Settle",
                "body": { "origin": ORIGIN, "id": "p-1", "state": "resolved", "value": {} }
            }
        },
        {
            "case": "promise.register_callback",
            "envelope": serde_json::to_value(make_raw("promise.register_callback", make_head("req-c04"), json!({
                "awaiter": "task-a",
                "awaited": "promise-b"
            }))).unwrap(),
            "expected": {
                "service": "PromiseService",
                "method": "RegisterCallback",
                "body": { "origin": ORIGIN, "awaiter": "task-a", "awaited": "promise-b" }
            }
        },
        {
            "case": "promise.register_listener",
            "envelope": serde_json::to_value(make_raw("promise.register_listener", make_head("req-c05"), json!({
                "awaited": "promise-b",
                "address": "_INBOX.abc"
            }))).unwrap(),
            "expected": {
                "service": "PromiseService",
                "method": "RegisterListener",
                "body": { "origin": ORIGIN, "awaited": "promise-b", "address": "_INBOX.abc" }
            }
        },
        {
            "case": "task.get",
            "envelope": serde_json::to_value(make_raw("task.get", make_head("req-c06"), json!({ "id": "task-x" }))).unwrap(),
            "expected": {
                "service": "TaskService",
                "method": "Get",
                "body": { "origin": ORIGIN, "id": "task-x" }
            }
        },
        {
            "case": "task.create",
            "envelope": serde_json::to_value(make_raw("task.create", make_head("req-c07"), json!({
                "pid": "pid-1",
                "ttl": 30000,
                "action": {
                    "kind": "promise.create",
                    "head": { "corrId": "req-c07a", "version": VERSION, "workflow:origin": ORIGIN },
                    "data": {
                        "id": "task-x",
                        "timeoutAt": PROMISE_TIMEOUT,
                        "param": {},
                        "tags": { "workflow:target": "nats://w" }
                    }
                }
            }))).unwrap(),
            "expected": {
                "service": "TaskService",
                "method": "Create",
                "body": {
                    "origin": ORIGIN,
                    "pid": "pid-1",
                    "ttl": 30000,
                    "action": {
                        "promiseId": "task-x",
                        "promiseTimeoutAt": PROMISE_TIMEOUT,
                        "promiseParam": {},
                        "promiseTags": { "workflow:target": "nats://w" }
                    }
                }
            }
        },
        {
            "case": "task.acquire",
            "envelope": serde_json::to_value(make_raw("task.acquire", make_head("req-c08"), json!({
                "id": "task-x",
                "version": 0,
                "pid": "pid-1",
                "ttl": 30000
            }))).unwrap(),
            "expected": {
                "service": "TaskService",
                "method": "Acquire",
                "body": { "origin": ORIGIN, "id": "task-x", "version": 0, "pid": "pid-1", "ttl": 30000 }
            }
        },
        {
            "case": "task.release",
            "envelope": serde_json::to_value(make_raw("task.release", make_head("req-c09"), json!({
                "id": "task-x",
                "version": 1
            }))).unwrap(),
            "expected": {
                "service": "TaskService",
                "method": "Release",
                "body": { "origin": ORIGIN, "id": "task-x", "version": 1 }
            }
        },
        {
            "case": "task.heartbeat",
            "envelope": serde_json::to_value(make_raw("task.heartbeat", make_head("req-c10"), json!({
                "pid": "pid-1",
                "tasks": [{ "id": "task-x", "version": 1 }, { "id": "task-y", "version": 2 }]
            }))).unwrap(),
            "expected": {
                "service": "TaskService",
                "method": "Heartbeat",
                "body": {
                    "origin": ORIGIN,
                    "pid": "pid-1",
                    "tasks": [{ "id": "task-x", "version": 1 }, { "id": "task-y", "version": 2 }]
                }
            }
        },
        {
            "case": "task.fulfill",
            "envelope": serde_json::to_value(make_raw("task.fulfill", make_head("req-c11"), json!({
                "id": "task-x",
                "version": 2,
                "action": {
                    "kind": "promise.settle",
                    "head": { "corrId": "req-c11a", "version": VERSION },
                    "data": { "id": "task-x", "state": "resolved", "value": {} }
                }
            }))).unwrap(),
            "expected": {
                "service": "TaskService",
                "method": "Fulfill",
                "body": {
                    "origin": ORIGIN,
                    "id": "task-x",
                    "version": 2,
                    "action": { "promiseState": "resolved", "promiseValue": {} }
                }
            }
        },
        {
            "case": "task.suspend",
            "envelope": serde_json::to_value(make_raw("task.suspend", make_head("req-c12"), json!({
                "id": "task-x",
                "version": 2,
                "actions": [
                    {
                        "kind": "promise.register_callback",
                        "head": { "corrId": "req-c12a", "version": VERSION },
                        "data": { "awaiter": "task-x", "awaited": "p-child" }
                    }
                ]
            }))).unwrap(),
            "expected": {
                "service": "TaskService",
                "method": "Suspend",
                "body": {
                    "origin": ORIGIN,
                    "id": "task-x",
                    "version": 2,
                    "callbacks": [{ "awaiter": "task-x", "awaited": "p-child" }]
                }
            }
        },
        {
            "case": "task.fence (promise.create)",
            "envelope": serde_json::to_value(make_raw("task.fence", make_head("req-c13"), json!({
                "id": "task-x",
                "version": 2,
                "action": {
                    "kind": "promise.create",
                    "head": { "corrId": "req-c13a", "version": VERSION },
                    "data": { "id": "fence-p", "timeoutAt": PROMISE_TIMEOUT, "param": {}, "tags": {} }
                }
            }))).unwrap(),
            "expected": {
                "service": "TaskService",
                "method": "Fence",
                "body": {
                    "origin": ORIGIN,
                    "id": "task-x",
                    "version": 2,
                    "action": {
                        "kind": "TASK_FENCE_KIND_PROMISE_CREATE",
                        "promiseId": "fence-p",
                        "promiseTimeoutAt": PROMISE_TIMEOUT,
                        "promiseParam": {},
                        "promiseTags": {}
                    }
                }
            }
        },
        {
            "case": "task.fence (promise.settle)",
            "envelope": serde_json::to_value(make_raw("task.fence", make_head("req-c14"), json!({
                "id": "task-x",
                "version": 2,
                "action": {
                    "kind": "promise.settle",
                    "head": { "corrId": "req-c14a", "version": VERSION },
                    "data": { "id": "fence-p", "state": "resolved", "value": {} }
                }
            }))).unwrap(),
            "expected": {
                "service": "TaskService",
                "method": "Fence",
                "body": {
                    "origin": ORIGIN,
                    "id": "task-x",
                    "version": 2,
                    "action": {
                        "kind": "TASK_FENCE_KIND_PROMISE_SETTLE",
                        "promiseId": "fence-p",
                        "promiseState": "resolved",
                        "promiseValue": {}
                    }
                }
            }
        },
        {
            "case": "task.halt",
            "envelope": serde_json::to_value(make_raw("task.halt", make_head("req-c15"), json!({ "id": "task-x" }))).unwrap(),
            "expected": {
                "service": "TaskService",
                "method": "Halt",
                "body": { "origin": ORIGIN, "id": "task-x" }
            }
        },
        {
            "case": "task.continue",
            "envelope": serde_json::to_value(make_raw("task.continue", make_head("req-c16"), json!({ "id": "task-x" }))).unwrap(),
            "expected": {
                "service": "TaskService",
                "method": "Continue",
                "body": { "origin": ORIGIN, "id": "task-x" }
            }
        },
        {
            "case": "schedule.get",
            "envelope": serde_json::to_value(make_raw("schedule.get", make_head("req-c17"), json!({ "id": "sched-1" }))).unwrap(),
            "expected": {
                "service": "ScheduleService",
                "method": "Get",
                "body": { "origin": ORIGIN, "id": "sched-1" }
            }
        },
        {
            "case": "schedule.create",
            "envelope": serde_json::to_value(make_raw("schedule.create", make_head("req-c18"), json!({
                "id": "sched-1",
                "cron": "0 * * * *",
                "promiseId": "sched-p-{{.id}}",
                "promiseTimeout": 60000,
                "promiseParam": {},
                "promiseTags": {}
            }))).unwrap(),
            "expected": {
                "service": "ScheduleService",
                "method": "Create",
                "body": {
                    "origin": ORIGIN,
                    "id": "sched-1",
                    "cron": "0 * * * *",
                    "promiseId": "sched-p-{{.id}}",
                    "promiseTimeout": 60000,
                    "promiseParam": {},
                    "promiseTags": {}
                }
            }
        },
        {
            "case": "schedule.delete",
            "envelope": serde_json::to_value(make_raw("schedule.delete", make_head("req-c19"), json!({ "id": "sched-1" }))).unwrap(),
            "expected": {
                "service": "ScheduleService",
                "method": "Delete",
                "body": { "origin": ORIGIN, "id": "sched-1" }
            }
        }
    ]);

    json!({
        "version": VERSION,
        "description": "HTTP translation cases for the Connect-RPC layer. responses: (httpStatus, body) -> engineResponse contract. requests: NATS envelope -> HTTP endpoint + body.",
        "responses": [
            {
                "case": "promise.create success",
                "kind": "promise.create",
                "corrId": "ht-c01",
                "httpStatus": 200,
                "body": promise_create_body,
                "engineResponse": bare_resp,
                "note": "proto3 JSON: int64 as quoted strings; empty tags map omitted; status 200 included (non-zero int32)"
            },
            {
                "case": "task.create success (re-acquire pending)",
                "kind": "task.create",
                "corrId": "ht-c03",
                "httpStatus": 200,
                "body": task_create_body,
                "engineResponse": task_create_resp,
                "note": "task.create response includes task + promise + empty preload array"
            },
            {
                "case": "task.acquire success",
                "kind": "task.acquire",
                "corrId": "ht-c06",
                "httpStatus": 200,
                "body": task_acquire_body,
                "engineResponse": task_acquire_resp,
                "note": "task.acquire returns task at version 2 + promise + empty preload"
            },
            {
                "case": "task.suspend status 200 (registered callback)",
                "kind": "task.suspend",
                "corrId": "ht-c04",
                "httpStatus": 200,
                "body": task_suspend_body,
                "engineResponse": task_suspend_resp,
                "note": "task.suspend 200: status field included; empty preload array omitted by proto3"
            },
            {
                "case": "task.fulfill success",
                "kind": "task.fulfill",
                "corrId": "ht-c07",
                "httpStatus": 200,
                "body": task_fulfill_body,
                "engineResponse": task_fulfill_resp,
                "note": "task.fulfill returns settled promise with settledAt as quoted string"
            },
            {
                "case": "promise.register_callback on settled promise",
                "kind": "promise.register_callback",
                "corrId": "ht-c08",
                "httpStatus": 200,
                "body": callback_body,
                "engineResponse": callback_resp,
                "note": "register_callback on already-settled promise returns the settled promise immediately"
            },
            {
                "case": "schedule.create success",
                "kind": "schedule.create",
                "corrId": "ht-c09",
                "httpStatus": 200,
                "body": schedule_create_body,
                "engineResponse": schedule_create_resp,
                "note": "schedule.create: all int64 fields as quoted strings; empty promiseTags map omitted"
            },
            {
                "case": "schedule.get success",
                "kind": "schedule.get",
                "corrId": "ht-c10",
                "httpStatus": 200,
                "body": schedule_get_body,
                "engineResponse": schedule_get_resp,
                "note": "schedule.get returns same shape as schedule.create"
            },
            {
                "case": "promise.get 404 not found",
                "kind": "promise.get",
                "corrId": "ht-c11",
                "httpStatus": 404,
                "body": not_found_body,
                "engineResponse": not_found_resp,
                "note": "Connect error body {code, message}; SDK maps code:not_found -> status 404; data is the message string"
            },
            {
                "case": "task.create 400 bad request (targetless action targeting existing targetless promise)",
                "kind": "task.create",
                "corrId": "ht-c11b",
                "httpStatus": 400,
                "body": bad_request_body,
                "engineResponse": bad_request_resp,
                "note": "Connect error body {code, message}; SDK maps code:invalid_argument -> status 400; data is the message string"
            },
            {
                "case": "task.fence promise.create action",
                "kind": "task.fence",
                "corrId": "ht-c13",
                "httpStatus": 200,
                "body": task_fence_create_body,
                "engineResponse": task_fence_create_resp,
                "note": "task.fence response: actionStatus and actionPromise are camelCase; preload empty and omitted"
            },
            {
                "case": "task.fence promise.settle action",
                "kind": "task.fence",
                "corrId": "ht-c14",
                "httpStatus": 200,
                "body": task_fence_settle_body,
                "engineResponse": task_fence_settle_resp,
                "note": "task.fence settle: actionPromise is the settled child promise"
            },
            {
                "case": "promise.register_listener on non-external settled promise",
                "kind": "promise.register_listener",
                "corrId": "ht-c15",
                "httpStatus": 422,
                "body": not_external_body,
                "engineResponse": register_listener_resp,
                "note": "Connect error body {code, message}; SDK maps code:failed_precondition -> status 422; data is the message string"
            }
        ],
        "requests": requests
    })
}

// ---- Fixture file paths ----

fn conformance_dir() -> std::path::PathBuf {
    // The test runs from the crate root; conformance/ is a sibling of Cargo.toml.
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_owned());
    std::path::PathBuf::from(manifest).join("conformance")
}

fn wire_scenario_path() -> std::path::PathBuf {
    conformance_dir().join("wire_scenario.json")
}

fn http_translation_path() -> std::path::PathBuf {
    conformance_dir().join("http_translation.json")
}

// ---- Tests ----

/// check reads the fixture files while regenerate rewrites them; under
/// --include-ignored both run in parallel threads of this binary, so they
/// must serialize on the files.
static FIXTURE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn check_conformance_fixtures() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let generated_wire = wire_scenario();
    let generated_http = http_translation();

    // Verify wire_scenario.json
    let wire_path = wire_scenario_path();
    assert!(
        wire_path.exists(),
        "conformance/wire_scenario.json does not exist; run: cargo test --test conformance_fixtures_test regenerate_conformance_fixtures -- --ignored"
    );
    let committed_wire: JsonValue =
        serde_json::from_str(&std::fs::read_to_string(&wire_path).unwrap())
            .expect("conformance/wire_scenario.json is not valid JSON");
    assert_eq!(
        generated_wire,
        committed_wire,
        "conformance/wire_scenario.json does not match generated output. Run regeneration if the change is intentional."
    );

    // Verify http_translation.json
    let http_path = http_translation_path();
    assert!(
        http_path.exists(),
        "conformance/http_translation.json does not exist; run: cargo test --test conformance_fixtures_test regenerate_conformance_fixtures -- --ignored"
    );
    let committed_http: JsonValue =
        serde_json::from_str(&std::fs::read_to_string(&http_path).unwrap())
            .expect("conformance/http_translation.json is not valid JSON");
    assert_eq!(
        generated_http,
        committed_http,
        "conformance/http_translation.json does not match generated output. Run regeneration if the change is intentional."
    );
}

#[test]
#[ignore = "regenerates committed fixture files; run explicitly after intentional contract change"]
fn regenerate_conformance_fixtures() {
    let _guard = FIXTURE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = conformance_dir();
    std::fs::create_dir_all(&dir).expect("create conformance/ directory");

    let wire = wire_scenario();
    let wire_json = serde_json::to_string_pretty(&wire).unwrap();
    std::fs::write(wire_scenario_path(), wire_json).expect("write wire_scenario.json");
    println!("Wrote {}", wire_scenario_path().display());

    let http = http_translation();
    let http_json = serde_json::to_string_pretty(&http).unwrap();
    std::fs::write(http_translation_path(), http_json).expect("write http_translation.json");
    println!("Wrote {}", http_translation_path().display());
}
