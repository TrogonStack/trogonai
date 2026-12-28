use std::collections::HashMap;

use durable_nats::handler::{decode_task_create, decode_task_fence, decode_task_fulfill, dispatch};
use durable_nats::promises::{
    apply_promise_create, apply_promise_settle, handle_promise_create, handle_promise_get,
    handle_promise_register_callback, handle_promise_register_listener, handle_promise_settle,
};
use durable_nats::protocol::{
    PromiseCreateData, PromiseGetData, PromiseRegisterCallbackData, PromiseRegisterListenerData,
    PromiseSettleData, RawRequest, RequestHead, ScheduleCreateData, ScheduleDeleteData,
    ScheduleGetData, Tags, TaskAcquireData, TaskContinueData, TaskFulfillData, TaskGetData,
    TaskHaltData, TaskHeartbeatData, TaskReleaseData, TaskSuspendData, Value, VERSION,
};
use durable_nats::schedules::{
    handle_schedule_create, handle_schedule_delete, handle_schedule_get,
};
use durable_nats::store::{OriginState, StoredPromise, StoredSchedule, StoredTask};
use durable_nats::tasks::{
    handle_task_acquire, handle_task_continue, handle_task_create, handle_task_fence,
    handle_task_fulfill, handle_task_get, handle_task_halt, handle_task_heartbeat,
    handle_task_release, handle_task_suspend,
};
use serde_json::{json, value::RawValue, Value as JsonValue};

const NOW: i64 = 1_000;
const SCHED_NOW: i64 = 0;

fn fresh_state() -> OriginState {
    OriginState::new("test-origin")
}

fn make_head(corr_id: &str) -> RequestHead {
    RequestHead {
        corr_id: corr_id.to_owned(),
        version: VERSION.to_owned(),
        origin: String::new(),
        debug_time: None,
    }
}

fn status_from_bytes(bytes: &[u8]) -> u16 {
    parse_response(bytes)["head"]["status"].as_u64().unwrap() as u16
}

fn status_from_fence_action(bytes: &[u8]) -> u16 {
    parse_response(bytes)["data"]["action"]["head"]["status"]
        .as_u64()
        .unwrap() as u16
}

fn parse_response(bytes: &[u8]) -> JsonValue {
    serde_json::from_slice(bytes).unwrap()
}

fn target_tags(target: &str) -> HashMap<String, String> {
    let mut tags = HashMap::new();
    tags.insert("workflow:target".to_owned(), target.to_owned());
    tags
}

fn external_tags() -> HashMap<String, String> {
    let mut tags = HashMap::new();
    tags.insert("workflow:external".to_owned(), "true".to_owned());
    tags
}

fn scope_tags(scope: &str) -> HashMap<String, String> {
    let mut tags = HashMap::new();
    tags.insert("workflow:scope".to_owned(), scope.to_owned());
    tags
}

fn create_data(id: &str, timeout_at: i64, tags: HashMap<String, String>) -> PromiseCreateData {
    PromiseCreateData {
        id: id.to_owned(),
        timeout_at: Some(timeout_at),
        param: Value::default(),
        tags: Tags(tags),
    }
}

fn dispatch_json(state: &mut OriginState, kind: &str, data: JsonValue, now: i64) -> u16 {
    let req = RawRequest {
        kind: kind.to_owned(),
        head: make_head("c1"),
        data: RawValue::from_string(data.to_string()).unwrap(),
    };
    status_from_bytes(&dispatch(state, &req, None, None, now, false).unwrap())
}

fn make_task_create_raw(
    task_id: &str,
    tags: &HashMap<String, String>,
    pid: &str,
    ttl: i64,
    timeout_at: i64,
) -> Box<RawValue> {
    let action_data = json!({
        "id": task_id,
        "timeoutAt": timeout_at,
        "param": {},
        "tags": tags
    });
    let action_req = json!({
        "kind": "promise.create",
        "head": {"corrId": "a", "version": VERSION},
        "data": action_data
    });
    let outer = json!({ "pid": pid, "ttl": ttl, "action": action_req });
    RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap()
}

fn make_fence_raw(task_id: &str, version: i32, child_id: &str) -> Box<RawValue> {
    let action_data = json!({
        "id": child_id,
        "timeoutAt": 10_000_i64,
        "param": {},
        "tags": {}
    });
    let action_req = json!({
        "kind": "promise.create",
        "head": {"corrId": "a", "version": VERSION},
        "data": action_data
    });
    let outer = json!({ "id": task_id, "version": version, "action": action_req });
    RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap()
}

fn make_fulfill_data(task_id: &str, version: i32) -> TaskFulfillData {
    let action_data = json!({"id": task_id, "state": "resolved", "value": {}});
    let action_req = json!({
        "kind": "promise.settle",
        "head": {"corrId": "a", "version": VERSION},
        "data": action_data
    });
    let outer = json!({ "id": task_id, "version": version, "action": action_req });
    let raw = RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap();
    decode_task_fulfill(&raw, &make_head("c")).unwrap()
}

fn make_suspend_data(task_id: &str, version: i32, awaited_ids: &[&str]) -> TaskSuspendData {
    let actions: Vec<_> = awaited_ids
        .iter()
        .map(|aw| {
            let action_data = json!({ "awaiter": task_id, "awaited": *aw });
            let action_req = json!({
                "kind": "promise.register_callback",
                "head": {"corrId": "a", "version": VERSION},
                "data": action_data
            });
            RawValue::from_string(serde_json::to_string(&action_req).unwrap()).unwrap()
        })
        .collect();
    TaskSuspendData {
        id: task_id.to_owned(),
        version: Some(version),
        actions,
        parsed_actions: awaited_ids
            .iter()
            .map(|aw| PromiseRegisterCallbackData {
                awaiter: task_id.to_owned(),
                awaited: aw.to_string(),
            })
            .collect(),
    }
}

fn insert_promise(
    state: &mut OriginState,
    id: &str,
    promise_state: &str,
    tags: HashMap<String, String>,
    timeout_at: i64,
) {
    state.promises.insert(
        id.to_owned(),
        StoredPromise {
            id: id.to_owned(),
            state: promise_state.to_owned(),
            param: Value::default(),
            value: Value::default(),
            tags,
            timeout_at,
            created_at: NOW,
            settled_at: if promise_state == "pending" {
                None
            } else {
                Some(timeout_at)
            },
            settlement_seq: None,
        },
    );
}

fn insert_acquired_task(state: &mut OriginState, id: &str, version: i32) {
    state.tasks.insert(
        id.to_owned(),
        StoredTask {
            id: id.to_owned(),
            state: "acquired".to_owned(),
            version,
            resumes: Vec::new(),
            ttl: Some(5_000),
            pid: Some("worker-1".to_owned()),
            timeout_at: Some(NOW + 5_000),
            attempt: None,
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        },
    );
}

fn insert_pending_task(state: &mut OriginState, id: &str, version: i32) {
    state.tasks.insert(
        id.to_owned(),
        StoredTask {
            id: id.to_owned(),
            state: "pending".to_owned(),
            version,
            resumes: Vec::new(),
            ttl: None,
            pid: None,
            timeout_at: Some(NOW + 5_000),
            attempt: None,
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        },
    );
}

fn create_promise_with_target(state: &mut OriginState, id: &str, target: &str, timeout_at: i64) {
    apply_promise_create(
        state,
        &create_data(id, timeout_at, target_tags(target)),
        NOW,
        NOW,
    );
}

macro_rules! handler_contracts {
    ($(fn $name:ident() $scenario:block)*) => {
        const _: () = assert!([$(stringify!($name)),*].len() >= 40);
        $(
            #[test]
            fn $name() $scenario
        )*
    };
}

handler_contracts! {
    fn get_missing_promise() {
        let state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_promise_get(
            &state,
            &head,
            &PromiseGetData {
                id: "missing".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 404);
    }

    fn get_existing_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("p-get", 10_000, HashMap::new()),
            NOW,
            NOW,
        );
        let status = status_from_bytes(&handle_promise_get(
            &state,
            &head,
            &PromiseGetData {
                id: "p-get".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn repeat_promise_creation() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("p-idem", 10_000, HashMap::new()),
            NOW,
            NOW,
        );
        let status = status_from_bytes(&handle_promise_create(
            &mut state,
            &head,
            &create_data("p-idem", 10_000, HashMap::new()),
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn create_promise_without_target() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_promise_create(
            &mut state,
            &head,
            &create_data("p-notgt", 10_000, HashMap::new()),
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn create_promise_with_worker() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_promise_create(
            &mut state,
            &head,
            &create_data("p-tgt", 10_000, target_tags("nats://w")),
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn create_expired_timer() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_promise_create(
            &mut state,
            &head,
            &create_data(
                "p-timer-exp",
                500,
                HashMap::from([("workflow:timer".to_owned(), "true".to_owned())]),
            ),
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn create_expired_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_promise_create(
            &mut state,
            &head,
            &create_data("p-exp", 500, HashMap::new()),
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn reject_timer_with_worker() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let mut tags = target_tags("nats://w");
        tags.insert("workflow:timer".to_owned(), "true".to_owned());
        let status = status_from_bytes(&handle_promise_create(
            &mut state,
            &head,
            &create_data("p-timer-tgt", 10_000, tags),
            NOW,
        ));
        assert_eq!(status, 400);
    }

    fn reject_unknown_settlement_state() {
        let mut state = fresh_state();
        let status = dispatch_json(
            &mut state,
            "promise.settle",
            json!({"id": "p-bad", "state": "bogus", "value": {}}),
            NOW,
        );
        assert_eq!(status, 400);
    }

    fn settle_missing_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_promise_settle(
            &mut state,
            &head,
            &PromiseSettleData {
                id: "missing".to_owned(),
                state: "resolved".to_owned(),
                value: Value::default(),
            },
            NOW,
        ));
        assert_eq!(status, 404);
    }

    fn settle_pending_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("p-set", 10_000, HashMap::new()),
            NOW,
            NOW,
        );
        let status = status_from_bytes(&handle_promise_settle(
            &mut state,
            &head,
            &PromiseSettleData {
                id: "p-set".to_owned(),
                state: "resolved".to_owned(),
                value: Value::default(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn repeat_settlement() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("p-idem-s", 10_000, HashMap::new()),
            NOW,
            NOW,
        );
        apply_promise_settle(
            &mut state,
            &PromiseSettleData {
                id: "p-idem-s".to_owned(),
                state: "resolved".to_owned(),
                value: Value::default(),
            },
            NOW,
        );
        let status = status_from_bytes(&handle_promise_settle(
            &mut state,
            &head,
            &PromiseSettleData {
                id: "p-idem-s".to_owned(),
                state: "resolved".to_owned(),
                value: Value::default(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn reject_self_callback() {
        let mut state = fresh_state();
        let status = dispatch_json(
            &mut state,
            "promise.register_callback",
            json!({"awaiter": "same", "awaited": "same"}),
            NOW,
        );
        assert_eq!(status, 400);
    }

    fn register_callback_with_missing_awaited() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_promise_register_callback(
            &mut state,
            &head,
            &PromiseRegisterCallbackData {
                awaiter: "a".to_owned(),
                awaited: "missing".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 404);
    }

    fn register_callback_with_missing_awaiter() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("awaited-1", 10_000, external_tags()),
            NOW,
            NOW,
        );
        let status = status_from_bytes(&handle_promise_register_callback(
            &mut state,
            &head,
            &PromiseRegisterCallbackData {
                awaiter: "missing".to_owned(),
                awaited: "awaited-1".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 422);
    }

    fn reject_callback_without_awaiter_target() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("awaited-2", 10_000, external_tags()),
            NOW,
            NOW,
        );
        apply_promise_create(
            &mut state,
            &create_data("awaiter-2", 10_000, HashMap::new()),
            NOW,
            NOW,
        );
        let status = status_from_bytes(&handle_promise_register_callback(
            &mut state,
            &head,
            &PromiseRegisterCallbackData {
                awaiter: "awaiter-2".to_owned(),
                awaited: "awaited-2".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 422);
    }

    fn reject_callback_on_internal_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("awaited-int", 10_000, HashMap::new()),
            NOW,
            NOW,
        );
        apply_promise_create(
            &mut state,
            &create_data("awaiter-3", 10_000, target_tags("nats://w")),
            NOW,
            NOW,
        );
        let status = status_from_bytes(&handle_promise_register_callback(
            &mut state,
            &head,
            &PromiseRegisterCallbackData {
                awaiter: "awaiter-3".to_owned(),
                awaited: "awaited-int".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 422);
    }

    fn register_callback_on_external_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("awaited-6", 10_000, external_tags()),
            NOW,
            NOW,
        );
        apply_promise_create(
            &mut state,
            &create_data("awaiter-6", 10_000, target_tags("nats://w")),
            NOW,
            NOW,
        );
        let status = status_from_bytes(&handle_promise_register_callback(
            &mut state,
            &head,
            &PromiseRegisterCallbackData {
                awaiter: "awaiter-6".to_owned(),
                awaited: "awaited-6".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn register_callback_with_settled_awaiter() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("awaited-7", 10_000, external_tags()),
            NOW,
            NOW,
        );
        apply_promise_create(
            &mut state,
            &create_data("awaiter-7", 10_000, target_tags("nats://w")),
            NOW,
            NOW,
        );
        apply_promise_settle(
            &mut state,
            &PromiseSettleData {
                id: "awaiter-7".to_owned(),
                state: "resolved".to_owned(),
                value: Value::default(),
            },
            NOW,
        );
        let status = status_from_bytes(&handle_promise_register_callback(
            &mut state,
            &head,
            &PromiseRegisterCallbackData {
                awaiter: "awaiter-7".to_owned(),
                awaited: "awaited-7".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn register_callback_on_expired_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("awaited-8", 500, external_tags()),
            NOW,
            NOW,
        );
        apply_promise_create(
            &mut state,
            &create_data("awaiter-8", 10_000, target_tags("nats://w")),
            NOW,
            NOW,
        );
        let status = status_from_bytes(&handle_promise_register_callback(
            &mut state,
            &head,
            &PromiseRegisterCallbackData {
                awaiter: "awaiter-8".to_owned(),
                awaited: "awaited-8".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn register_callback_in_global_scope() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("awaited-9", 10_000, scope_tags("global")),
            NOW,
            NOW,
        );
        apply_promise_create(
            &mut state,
            &create_data("awaiter-9", 10_000, target_tags("nats://w")),
            NOW,
            NOW,
        );
        let status = status_from_bytes(&handle_promise_register_callback(
            &mut state,
            &head,
            &PromiseRegisterCallbackData {
                awaiter: "awaiter-9".to_owned(),
                awaited: "awaited-9".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn reject_callback_outside_scope() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("awaited-10", 10_000, scope_tags("other")),
            NOW,
            NOW,
        );
        apply_promise_create(
            &mut state,
            &create_data("awaiter-10", 10_000, target_tags("nats://w")),
            NOW,
            NOW,
        );
        let status = status_from_bytes(&handle_promise_register_callback(
            &mut state,
            &head,
            &PromiseRegisterCallbackData {
                awaiter: "awaiter-10".to_owned(),
                awaited: "awaited-10".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 422);
    }

    fn register_listener_on_missing_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_promise_register_listener(
            &mut state,
            &head,
            &PromiseRegisterListenerData {
                awaited: "missing".to_owned(),
                address: "nats://listener".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 404);
    }

    fn reject_listener_on_internal_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("p-int-l", 10_000, HashMap::new()),
            NOW,
            NOW,
        );
        let status = status_from_bytes(&handle_promise_register_listener(
            &mut state,
            &head,
            &PromiseRegisterListenerData {
                awaited: "p-int-l".to_owned(),
                address: "nats://listener".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 422);
    }

    fn register_listener_on_external_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("p-ext-l", 10_000, external_tags()),
            NOW,
            NOW,
        );
        let status = status_from_bytes(&handle_promise_register_listener(
            &mut state,
            &head,
            &PromiseRegisterListenerData {
                awaited: "p-ext-l".to_owned(),
                address: "nats://listener".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn register_listener_on_expired_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("p-set-l", 500, external_tags()),
            NOW,
            NOW,
        );
        let status = status_from_bytes(&handle_promise_register_listener(
            &mut state,
            &head,
            &PromiseRegisterListenerData {
                awaited: "p-set-l".to_owned(),
                address: "nats://listener".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn register_listener_in_global_scope() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("p-scope-l", 10_000, scope_tags("global")),
            NOW,
            NOW,
        );
        let status = status_from_bytes(&handle_promise_register_listener(
            &mut state,
            &head,
            &PromiseRegisterListenerData {
                awaited: "p-scope-l".to_owned(),
                address: "nats://listener".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn reject_listener_outside_scope() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("p-scope-l2", 10_000, scope_tags("other")),
            NOW,
            NOW,
        );
        let status = status_from_bytes(&handle_promise_register_listener(
            &mut state,
            &head,
            &PromiseRegisterListenerData {
                awaited: "p-scope-l2".to_owned(),
                address: "nats://listener".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 422);
    }

    fn dispatch_immediately_when_delay_is_malformed() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let mut tags = target_tags("nats://w");
        tags.insert("workflow:delay".to_owned(), "not-a-number".to_owned());
        let status = status_from_bytes(&handle_promise_create(
            &mut state,
            &head,
            &create_data("p-bad-delay", 100_000, tags),
            NOW,
        ));
        assert_eq!(status, 200);
        assert!(
            state
                .messages
                .iter()
                .any(|m| m.key == "execute:p-bad-delay"),
            "malformed delay must dispatch immediately"
        );
    }

    fn reject_empty_task_target() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let mut tags = HashMap::new();
        tags.insert("workflow:target".to_owned(), String::new());
        let raw = make_task_create_raw("tl-empty", &tags, "pid1", 5_000, 30_000);
        let data = decode_task_create(&raw, &head).unwrap();
        let status = status_from_bytes(&handle_task_create(&mut state, &head, &data, NOW));
        assert_eq!(status, 400);
        assert!(!state.tasks.contains_key("tl-empty"));
    }

    fn accept_empty_target_for_timer() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let mut tags = HashMap::new();
        tags.insert("workflow:timer".to_owned(), "true".to_owned());
        tags.insert("workflow:target".to_owned(), String::new());
        let status = status_from_bytes(&handle_promise_create(
            &mut state,
            &head,
            &create_data("p-timer-empty-tgt", 10_000, tags),
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn register_inbox_listener() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("p-inbox", 10_000, external_tags()),
            NOW,
            NOW,
        );
        let status = status_from_bytes(&handle_promise_register_listener(
            &mut state,
            &head,
            &PromiseRegisterListenerData {
                awaited: "p-inbox".to_owned(),
                address: "_INBOX.abc".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn reject_empty_listener_address() {
        let mut state = fresh_state();
        apply_promise_create(
            &mut state,
            &create_data("p-empty-address", 10_000, external_tags()),
            NOW,
            NOW,
        );
        let status = dispatch_json(
            &mut state,
            "promise.register_listener",
            json!({"awaited": "p-empty-address", "address": ""}),
            NOW,
        );
        assert_eq!(status, 400);
        assert!(
            state.listeners.is_empty(),
            "an empty address must not be registered"
        );
    }

    fn resume_suspended_task_waiting_on_settled_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        apply_promise_create(
            &mut state,
            &create_data("awaited-res", 500, external_tags()),
            NOW,
            NOW,
        );
        apply_promise_create(
            &mut state,
            &create_data("awaiter-res", 10_000, target_tags("nats://w")),
            NOW,
            NOW,
        );
        state.tasks.insert(
            "awaiter-res".to_owned(),
            StoredTask {
                id: "awaiter-res".to_owned(),
                state: "suspended".to_owned(),
                version: 2,
                resumes: Vec::new(),
                ttl: None,
                pid: None,
                timeout_at: None,
                attempt: None,
                attempt_ended: false,
                attempt_count: None,
                policy_id: None,
                failure_class: None,
                next_retry_at: None,
            parked: None,
            },
        );
        let status = status_from_bytes(&handle_promise_register_callback(
            &mut state,
            &head,
            &PromiseRegisterCallbackData {
                awaiter: "awaiter-res".to_owned(),
                awaited: "awaited-res".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
        assert_eq!(
            state.tasks["awaiter-res"].state, "pending",
            "settled awaited must wake suspended awaiter"
        );
    }

    fn search_promises() {
        let mut state = fresh_state();
        let status = dispatch_json(&mut state, "promise.search", json!({}), NOW);
        assert_eq!(status, 200);
    }

    fn search_tasks() {
        let mut state = fresh_state();
        let status = dispatch_json(&mut state, "task.search", json!({}), NOW);
        assert_eq!(status, 200);
    }

    fn search_schedules() {
        let mut state = fresh_state();
        let status = dispatch_json(&mut state, "schedule.search", json!({}), NOW);
        assert_eq!(status, 200);
    }

    fn get_missing_schedule() {
        let state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_schedule_get(
            &state,
            &head,
            &ScheduleGetData {
                id: "missing".to_owned(),
            },
            SCHED_NOW,
        ));
        assert_eq!(status, 404);
    }

    fn get_existing_schedule() {
        let mut state = fresh_state();
        let head = make_head("c1");
        state.schedules.insert(
            "sched-get".to_owned(),
            StoredSchedule {
                catch_up_until: None,
                id: "sched-get".to_owned(),
                cron: "* * * * *".to_owned(),
                promise_id: "p-{{.id}}".to_owned(),
                promise_timeout: 60_000,
                promise_param: Value::default(),
                promise_tags: HashMap::new(),
                created_at: SCHED_NOW,
                next_run_at: 60_000,
                last_run_at: None,
                token: "tok".to_owned(),
            },
        );
        let status = status_from_bytes(&handle_schedule_get(
            &state,
            &head,
            &ScheduleGetData {
                id: "sched-get".to_owned(),
            },
            SCHED_NOW,
        ));
        assert_eq!(status, 200);
    }

    fn repeat_schedule_creation() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let data = ScheduleCreateData {
            id: "sched-idem".to_owned(),
            cron: "* * * * *".to_owned(),
            promise_id: "p-{{.id}}".to_owned(),
            promise_timeout: Some(60_000),
            promise_param: Value::default(),
            promise_tags: Tags(HashMap::new()),
        };
        handle_schedule_create(&mut state, &head, &data, SCHED_NOW);
        let status = status_from_bytes(&handle_schedule_create(&mut state, &head, &data, SCHED_NOW));
        assert_eq!(status, 200);
    }

    fn create_schedule() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_schedule_create(
            &mut state,
            &head,
            &ScheduleCreateData {
                id: "sched-new".to_owned(),
                cron: "* * * * *".to_owned(),
                promise_id: "p-{{.id}}".to_owned(),
                promise_timeout: Some(60_000),
                promise_param: Value::default(),
                promise_tags: Tags(HashMap::new()),
            },
            SCHED_NOW,
        ));
        assert_eq!(status, 200);
    }

    fn reject_schedule_that_targets_a_timer() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let mut tags = target_tags("nats://w");
        tags.insert("workflow:timer".to_owned(), "true".to_owned());
        let status = status_from_bytes(&handle_schedule_create(
            &mut state,
            &head,
            &ScheduleCreateData {
                id: "sched-timer-tgt".to_owned(),
                cron: "* * * * *".to_owned(),
                promise_id: "p-{{.id}}".to_owned(),
                promise_timeout: Some(60_000),
                promise_param: Value::default(),
                promise_tags: Tags(tags),
            },
            SCHED_NOW,
        ));
        assert_eq!(status, 400);
    }

    fn delete_missing_schedule() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_schedule_delete(
            &mut state,
            &head,
            &ScheduleDeleteData {
                id: "missing".to_owned(),
            },
            SCHED_NOW,
        ));
        assert_eq!(status, 404);
    }

    fn delete_existing_schedule() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let data = ScheduleCreateData {
            id: "sched-del".to_owned(),
            cron: "* * * * *".to_owned(),
            promise_id: "p-{{.id}}".to_owned(),
            promise_timeout: Some(60_000),
            promise_param: Value::default(),
            promise_tags: Tags(HashMap::new()),
        };
        handle_schedule_create(&mut state, &head, &data, SCHED_NOW);
        let status = status_from_bytes(&handle_schedule_delete(
            &mut state,
            &head,
            &ScheduleDeleteData {
                id: "sched-del".to_owned(),
            },
            SCHED_NOW,
        ));
        assert_eq!(status, 200);
    }

    fn get_missing_task() {
        let state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_task_get(
            &state,
            &head,
            &TaskGetData {
                id: "missing".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 404);
    }

    fn get_task_without_backing_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        state.tasks.insert(
            "t-nop".to_owned(),
            StoredTask {
                id: "t-nop".to_owned(),
                state: "pending".to_owned(),
                version: 0,
                resumes: Vec::new(),
                ttl: None,
                pid: None,
                timeout_at: None,
                attempt: None,
                attempt_ended: false,
                attempt_count: None,
                policy_id: None,
                failure_class: None,
                next_retry_at: None,
            parked: None,
            },
        );
        let status = status_from_bytes(&handle_task_get(
            &state,
            &head,
            &TaskGetData {
                id: "t-nop".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 404);
    }

    fn get_pending_task() {
        let mut state = fresh_state();
        let head = make_head("c1");
        create_promise_with_target(&mut state, "t-live", "nats://w", 10_000);
        insert_pending_task(&mut state, "t-live", 0);
        let status = status_from_bytes(&handle_task_get(
            &state,
            &head,
            &TaskGetData {
                id: "t-live".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn get_task_with_settled_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        insert_promise(
            &mut state,
            "t-dead",
            "resolved",
            target_tags("nats://w"),
            10_000,
        );
        state.tasks.insert(
            "t-dead".to_owned(),
            StoredTask {
                id: "t-dead".to_owned(),
                state: "pending".to_owned(),
                version: 1,
                resumes: Vec::new(),
                ttl: None,
                pid: None,
                timeout_at: None,
                attempt: None,
                attempt_ended: false,
                attempt_count: None,
                policy_id: None,
                failure_class: None,
                next_retry_at: None,
            parked: None,
            },
        );
        let status = status_from_bytes(&handle_task_get(
            &state,
            &head,
            &TaskGetData {
                id: "t-dead".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn reject_task_creation_without_target() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let raw = make_task_create_raw("tl-no-tgt", &HashMap::new(), "pid1", 5_000, 30_000);
        let data = decode_task_create(&raw, &head).unwrap();
        let status = status_from_bytes(&handle_task_create(&mut state, &head, &data, NOW));
        assert_eq!(status, 400);
    }

    fn create_targeted_task() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let raw = make_task_create_raw("tl-fresh", &target_tags("nats://w"), "pid1", 5_000, 30_000);
        let data = decode_task_create(&raw, &head).unwrap();
        let status = status_from_bytes(&handle_task_create(&mut state, &head, &data, NOW));
        assert_eq!(status, 200);
    }

    fn reject_task_for_preexisting_targetless_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        insert_promise(&mut state, "tl-422", "pending", HashMap::new(), 30_000);
        let raw = make_task_create_raw("tl-422", &target_tags("nats://w"), "pid1", 5_000, 30_000);
        let data = decode_task_create(&raw, &head).unwrap();
        let status = status_from_bytes(&handle_task_create(&mut state, &head, &data, NOW));
        assert_eq!(status, 422);
    }

    fn repeat_fulfilled_task_creation() {
        let mut state = fresh_state();
        let head = make_head("c1");
        insert_promise(
            &mut state,
            "tl-ful",
            "resolved",
            target_tags("nats://w"),
            10_000,
        );
        state.tasks.insert(
            "tl-ful".to_owned(),
            StoredTask {
                id: "tl-ful".to_owned(),
                state: "fulfilled".to_owned(),
                version: 0,
                resumes: Vec::new(),
                ttl: None,
                pid: None,
                timeout_at: None,
                attempt: None,
                attempt_ended: false,
                attempt_count: None,
                policy_id: None,
                failure_class: None,
                next_retry_at: None,
            parked: None,
            },
        );
        let raw = make_task_create_raw("tl-ful", &target_tags("nats://w"), "pid1", 5_000, 30_000);
        let data = decode_task_create(&raw, &head).unwrap();
        let status = status_from_bytes(&handle_task_create(&mut state, &head, &data, NOW));
        assert_eq!(status, 200);
    }

    fn acquire_pending_task_on_create() {
        let mut state = fresh_state();
        let head = make_head("c1");
        create_promise_with_target(&mut state, "tl-reacq", "nats://w", 30_000);
        insert_pending_task(&mut state, "tl-reacq", 0);
        let raw = make_task_create_raw("tl-reacq", &target_tags("nats://w"), "pid1", 5_000, 30_000);
        let data = decode_task_create(&raw, &head).unwrap();
        let status = status_from_bytes(&handle_task_create(&mut state, &head, &data, NOW));
        assert_eq!(status, 200);
    }

    fn reject_creation_for_acquired_task() {
        let mut state = fresh_state();
        let head = make_head("c1");
        create_promise_with_target(&mut state, "tl-conf", "nats://w", 30_000);
        insert_acquired_task(&mut state, "tl-conf", 1);
        let raw = make_task_create_raw("tl-conf", &target_tags("nats://w"), "pid1", 5_000, 30_000);
        let data = decode_task_create(&raw, &head).unwrap();
        let status = status_from_bytes(&handle_task_create(&mut state, &head, &data, NOW));
        assert_eq!(status, 409);
    }

    fn reject_creation_for_orphaned_targeted_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        insert_promise(
            &mut state,
            "tl-409",
            "pending",
            target_tags("nats://w"),
            30_000,
        );
        let raw = make_task_create_raw("tl-409", &target_tags("nats://w"), "pid1", 5_000, 30_000);
        let data = decode_task_create(&raw, &head).unwrap();
        let status = status_from_bytes(&handle_task_create(&mut state, &head, &data, NOW));
        assert_eq!(status, 409);
    }

    fn reject_task_creation_for_targeted_timer() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let mut tags = target_tags("nats://w");
        tags.insert("workflow:timer".to_owned(), "true".to_owned());
        let raw = make_task_create_raw("tl-timer-tgt", &tags, "pid1", 5_000, 30_000);
        let data = decode_task_create(&raw, &head).unwrap();
        let status = status_from_bytes(&handle_task_create(&mut state, &head, &data, NOW));
        assert_eq!(status, 400);
    }

    fn acquire_missing_task() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_task_acquire(
            &mut state,
            &head,
            &TaskAcquireData {
                id: "missing".to_owned(),
                version: Some(0),
                pid: "p1".to_owned(),
                ttl: 5_000,
                declaration: Vec::new(),
            },
            NOW,
        ));
        assert_eq!(status, 404);
    }

    fn reject_acquisition_without_backing_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        insert_pending_task(&mut state, "ta-nop", 0);
        let status = status_from_bytes(&handle_task_acquire(
            &mut state,
            &head,
            &TaskAcquireData {
                id: "ta-nop".to_owned(),
                version: Some(0),
                pid: "p1".to_owned(),
                ttl: 5_000,
                declaration: Vec::new(),
            },
            NOW,
        ));
        assert_eq!(status, 409);
    }

    fn reject_acquisition_while_task_has_a_lease() {
        let mut state = fresh_state();
        let head = make_head("c1");
        create_promise_with_target(&mut state, "ta-st", "nats://w", 10_000);
        insert_acquired_task(&mut state, "ta-st", 1);
        let status = status_from_bytes(&handle_task_acquire(
            &mut state,
            &head,
            &TaskAcquireData {
                id: "ta-st".to_owned(),
                version: Some(1),
                pid: "p1".to_owned(),
                ttl: 5_000,
                declaration: Vec::new(),
            },
            NOW,
        ));
        assert_eq!(status, 409);
    }

    fn acquire_pending_task() {
        let mut state = fresh_state();
        let head = make_head("c1");
        create_promise_with_target(&mut state, "ta-ok", "nats://w", 10_000);
        insert_pending_task(&mut state, "ta-ok", 0);
        let status = status_from_bytes(&handle_task_acquire(
            &mut state,
            &head,
            &TaskAcquireData {
                id: "ta-ok".to_owned(),
                version: Some(0),
                pid: "p1".to_owned(),
                ttl: 5_000,
                declaration: Vec::new(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn reject_fence_on_own_promise() {
        let head = make_head("c1");
        let raw = make_fence_raw("tf-self", 1, "tf-self");
        let status = decode_task_fence(&raw, &head)
            .err()
            .map(|_| 400)
            .unwrap_or(200);
        assert_eq!(status, 400);
    }

    fn fence_missing_task() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let raw = make_fence_raw("missing", 1, "child");
        let data = decode_task_fence(&raw, &head).unwrap();
        let status = status_from_bytes(&handle_task_fence(&mut state, &head, &data, NOW));
        assert_eq!(status, 404);
    }

    fn reject_fence_for_settled_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        insert_promise(
            &mut state,
            "tf-dead",
            "resolved",
            target_tags("nats://w"),
            10_000,
        );
        insert_acquired_task(&mut state, "tf-dead", 1);
        let raw = make_fence_raw("tf-dead", 1, "child-dead");
        let data = decode_task_fence(&raw, &head).unwrap();
        let status = status_from_bytes(&handle_task_fence(&mut state, &head, &data, NOW));
        assert_eq!(status, 409);
    }

    fn fence_acquired_task() {
        let mut state = fresh_state();
        let head = make_head("c1");
        create_promise_with_target(&mut state, "tf-ok", "nats://w", 10_000);
        insert_acquired_task(&mut state, "tf-ok", 1);
        let raw = make_fence_raw("tf-ok", 1, "child-ok");
        let data = decode_task_fence(&raw, &head).unwrap();
        let status = status_from_bytes(&handle_task_fence(&mut state, &head, &data, NOW));
        assert_eq!(status, 200);
    }

    fn reject_targeted_timer_within_fence() {
        let mut state = fresh_state();
        let head = make_head("c1");
        create_promise_with_target(&mut state, "tf-timer-tgt", "nats://w", 10_000);
        insert_acquired_task(&mut state, "tf-timer-tgt", 1);
        let action_data = json!({
            "id": "child-timer-tgt",
            "timeoutAt": 10_000_i64,
            "param": {},
            "tags": {"workflow:timer": "true", "workflow:target": "nats://w"}
        });
        let action_req = json!({
            "kind": "promise.create",
            "head": {"corrId": "a", "version": VERSION},
            "data": action_data
        });
        let outer = json!({ "id": "tf-timer-tgt", "version": 1, "action": action_req });
        let raw = RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap();
        let data = decode_task_fence(&raw, &head).unwrap();
        let status = status_from_fence_action(&handle_task_fence(&mut state, &head, &data, NOW));
        assert_eq!(status, 400);
    }

    fn heartbeat_with_empty_task_list() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_task_heartbeat(
            &mut state,
            &head,
            &TaskHeartbeatData {
                pid: "p1".to_owned(),
                tasks: Vec::new(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn suspend_on_missing_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        create_promise_with_target(&mut state, "ts-miss", "nats://w", 10_000);
        insert_acquired_task(&mut state, "ts-miss", 1);
        let data = make_suspend_data("ts-miss", 1, &["missing-awaited"]);
        let status = status_from_bytes(&handle_task_suspend(&mut state, &head, &data, NOW));
        assert_eq!(status, 422);
    }

    fn suspend_on_settled_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        create_promise_with_target(&mut state, "ts-300", "nats://w", 10_000);
        insert_acquired_task(&mut state, "ts-300", 1);
        apply_promise_create(
            &mut state,
            &create_data("ts-settled-aw", 500, external_tags()),
            NOW,
            NOW,
        );
        let data = make_suspend_data("ts-300", 1, &["ts-settled-aw"]);
        let status = status_from_bytes(&handle_task_suspend(&mut state, &head, &data, NOW));
        assert_eq!(status, 300);
    }

    fn suspend_on_pending_external_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        create_promise_with_target(&mut state, "ts-ok", "nats://w", 10_000);
        insert_acquired_task(&mut state, "ts-ok", 1);
        apply_promise_create(
            &mut state,
            &create_data("ts-await", 10_000, external_tags()),
            NOW,
            NOW,
        );
        let data = make_suspend_data("ts-ok", 1, &["ts-await"]);
        let status = status_from_bytes(&handle_task_suspend(&mut state, &head, &data, NOW));
        assert_eq!(status, 200);
    }

    fn fulfill_task_without_backing_promise() {
        let mut state = fresh_state();
        let head = make_head("c1");
        insert_acquired_task(&mut state, "tf-nop", 1);
        let status = status_from_bytes(&handle_task_fulfill(
            &mut state,
            &head,
            &make_fulfill_data("tf-nop", 1),
            NOW,
        ));
        assert_eq!(status, 409);
    }

    fn fulfill_acquired_task() {
        let mut state = fresh_state();
        let head = make_head("c1");
        create_promise_with_target(&mut state, "tf-ful", "nats://w", 10_000);
        insert_acquired_task(&mut state, "tf-ful", 1);
        let status = status_from_bytes(&handle_task_fulfill(
            &mut state,
            &head,
            &make_fulfill_data("tf-ful", 1),
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn release_missing_task() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_task_release(
            &mut state,
            &head,
            &TaskReleaseData {
                id: "missing".to_owned(),
                version: Some(1),
                retry: None,
            },
            NOW,
        ));
        assert_eq!(status, 404);
    }

    fn release_acquired_task() {
        let mut state = fresh_state();
        let head = make_head("c1");
        create_promise_with_target(&mut state, "tr-ok", "nats://w", 10_000);
        insert_acquired_task(&mut state, "tr-ok", 1);
        let status = status_from_bytes(&handle_task_release(
            &mut state,
            &head,
            &TaskReleaseData {
                id: "tr-ok".to_owned(),
                version: Some(1),
                retry: None,
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn halt_missing_task() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_task_halt(
            &mut state,
            &head,
            &TaskHaltData {
                id: "missing".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 404);
    }

    fn halt_previously_halted_task() {
        let mut state = fresh_state();
        let head = make_head("c1");
        create_promise_with_target(&mut state, "th-idem", "nats://w", 10_000);
        state.tasks.insert(
            "th-idem".to_owned(),
            StoredTask {
                id: "th-idem".to_owned(),
                state: "halted".to_owned(),
                version: 1,
                resumes: Vec::new(),
                ttl: None,
                pid: None,
                timeout_at: None,
                attempt: None,
                attempt_ended: false,
                attempt_count: None,
                policy_id: None,
                failure_class: None,
                next_retry_at: None,
            parked: None,
            },
        );
        let status = status_from_bytes(&handle_task_halt(
            &mut state,
            &head,
            &TaskHaltData {
                id: "th-idem".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn halt_pending_task() {
        let mut state = fresh_state();
        let head = make_head("c1");
        create_promise_with_target(&mut state, "th-ok", "nats://w", 10_000);
        insert_pending_task(&mut state, "th-ok", 0);
        let status = status_from_bytes(&handle_task_halt(
            &mut state,
            &head,
            &TaskHaltData {
                id: "th-ok".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn continue_missing_task() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let status = status_from_bytes(&handle_task_continue(
            &mut state,
            &head,
            &TaskContinueData {
                id: "missing".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 404);
    }

    fn reject_continuation_for_pending_task() {
        let mut state = fresh_state();
        let head = make_head("c1");
        create_promise_with_target(&mut state, "tc-nh", "nats://w", 10_000);
        insert_pending_task(&mut state, "tc-nh", 0);
        let status = status_from_bytes(&handle_task_continue(
            &mut state,
            &head,
            &TaskContinueData {
                id: "tc-nh".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 409);
    }

    fn continue_halted_task() {
        let mut state = fresh_state();
        let head = make_head("c1");
        create_promise_with_target(&mut state, "tc-ok", "nats://w", 10_000);
        state.tasks.insert(
            "tc-ok".to_owned(),
            StoredTask {
                id: "tc-ok".to_owned(),
                state: "halted".to_owned(),
                version: 3,
                resumes: Vec::new(),
                ttl: None,
                pid: None,
                timeout_at: None,
                attempt: None,
                attempt_ended: false,
                attempt_count: None,
                policy_id: None,
                failure_class: None,
                next_retry_at: None,
            parked: None,
            },
        );
        let status = status_from_bytes(&handle_task_continue(
            &mut state,
            &head,
            &TaskContinueData {
                id: "tc-ok".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 200);
    }

    fn keep_callback_in_request_origin() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let mut other_origin = OriginState::new("other-origin");
        apply_promise_create(
            &mut other_origin,
            &create_data("xo-awaited", 10_000, external_tags()),
            NOW,
            NOW,
        );
        create_promise_with_target(&mut state, "xo-awaiter", "nats://w", 10_000);
        let status = status_from_bytes(&handle_promise_register_callback(
            &mut state,
            &head,
            &PromiseRegisterCallbackData {
                awaiter: "xo-awaiter".to_owned(),
                awaited: "xo-awaited".to_owned(),
            },
            NOW,
        ));
        assert_eq!(status, 404);
        assert!(
            !state.callbacks.contains_key("xo-awaited"),
            "a foreign-origin awaited must not gain a callback entry in this origin"
        );
        assert!(
            state.promises["xo-awaiter"].is_pending(),
            "the awaiter must be untouched by a cross-origin register_callback"
        );
    }

    fn keep_task_acquired_when_dependency_is_in_another_origin() {
        let mut state = fresh_state();
        let head = make_head("c1");
        let mut other_origin = OriginState::new("other-origin");
        apply_promise_create(
            &mut other_origin,
            &create_data("xo-task-awaited", 10_000, external_tags()),
            NOW,
            NOW,
        );
        create_promise_with_target(&mut state, "xo-task", "nats://w", 10_000);
        insert_acquired_task(&mut state, "xo-task", 1);
        let data = make_suspend_data("xo-task", 1, &["xo-task-awaited"]);
        let status = status_from_bytes(&handle_task_suspend(&mut state, &head, &data, NOW));
        assert_eq!(status, 422);
        assert_eq!(
            state.tasks["xo-task"].state, "acquired",
            "a cross-origin awaited must not suspend the task"
        );
        assert!(
            !state.callbacks.contains_key("xo-task-awaited"),
            "a foreign-origin awaited must not gain a callback entry in this origin"
        );
    }
}

fn journal_get(state: &mut OriginState, data: JsonValue) -> Vec<u8> {
    let req = RawRequest {
        kind: "promise.get".into(),
        head: make_head("journal"),
        data: RawValue::from_string(data.to_string()).unwrap(),
    };
    dispatch(state, &req, None, None, NOW, false).unwrap()
}

#[test]
fn journal_get_reads_numeric_siblings_up_to_the_first_gap() {
    let mut state = fresh_state();
    for (id, status) in [
        ("root/inner/9", "resolved"),
        ("root/inner/10", "pending"),
        ("root/inner/11", "rejected"),
        ("root/inner/13", "resolved"),
        ("root/inner/09", "resolved"),
        ("root/inner/9/0", "resolved"),
    ] {
        insert_promise(&mut state, id, status, HashMap::new(), NOW + 1000);
    }
    let reply = parse_response(&journal_get(
        &mut state,
        json!({"id":"root/inner/9","journalLimit":32}),
    ));
    assert_eq!(reply["data"]["promise"]["id"], "root/inner/9");
    let tail = reply["data"]["journalTail"].as_array().unwrap();
    assert_eq!(tail.len(), 2);
    for (entry, id) in tail.iter().zip(["root/inner/10", "root/inner/11"]) {
        let single = parse_response(&journal_get(&mut state, json!({"id":id})));
        assert_eq!(entry, &single["data"]["promise"]);
    }
    assert_eq!(
        status_from_bytes(&journal_get(
            &mut state,
            json!({"id":"root/inner/12","journalLimit":32})
        )),
        404
    );
    for id in ["root/inner/09", "root/inner/11"] {
        let single = journal_get(&mut state, json!({"id":id}));
        assert_eq!(
            journal_get(&mut state, json!({"id":id,"journalLimit":32})),
            single
        );
    }
}

#[test]
fn journal_get_batches_dot_and_detached_histories() {
    let mut state = fresh_state();
    for (id, status) in [
        ("dot.0", "resolved"),
        ("dot.1", "pending"),
        ("dot.d2", "resolved"),
        ("dot.3", "resolved"),
        ("slash.d0", "resolved"),
        ("slash.d1", "pending"),
        ("slash.2", "resolved"),
    ] {
        insert_promise(&mut state, id, status, HashMap::new(), NOW + 1000);
    }

    let dot = parse_response(&journal_get(
        &mut state,
        json!({"id":"dot.0","journalLimit":32}),
    ));
    let dot_tail = dot["data"]["journalTail"].as_array().unwrap();
    assert_eq!(
        dot_tail
            .iter()
            .map(|entry| entry["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["dot.1", "dot.d2", "dot.3"]
    );
    assert_eq!(dot["data"]["journalComplete"], true);

    let slash = parse_response(&journal_get(
        &mut state,
        json!({"id":"slash.d0","journalLimit":32}),
    ));
    let slash_tail = slash["data"]["journalTail"].as_array().unwrap();
    assert_eq!(
        slash_tail
            .iter()
            .map(|entry| entry["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["slash.d1", "slash.2"]
    );
    assert_eq!(slash["data"]["journalComplete"], true);
}

#[test]
fn journal_get_respects_count_and_encoded_size_limits() {
    let mut state = fresh_state();
    for i in 0..33 {
        insert_promise(
            &mut state,
            &format!("root/{i}"),
            "resolved",
            HashMap::new(),
            NOW + 1000,
        );
    }
    let ordinary = journal_get(&mut state, json!({"id":"root/0"}));
    for limit in [0, 1] {
        assert_eq!(
            journal_get(&mut state, json!({"id":"root/0","journalLimit":limit})),
            ordinary
        );
    }
    let page = json!({"id":"root/0","journalLimit":32});
    assert_eq!(
        parse_response(&journal_get(&mut state, page.clone()))["data"]["journalTail"]
            .as_array()
            .unwrap()
            .len(),
        31
    );
    assert_eq!(
        parse_response(&journal_get(&mut state, page.clone()))["data"]["journalComplete"],
        false
    );
    for bad in [json!(33), json!(-1), json!("32"), json!(1.5)] {
        assert_eq!(
            status_from_bytes(&journal_get(
                &mut state,
                json!({"id":"root/0","journalLimit":bad})
            )),
            400
        );
    }
    state.promises.get_mut("root/2").unwrap().value.data = Some("a".repeat(128 * 1024));
    let short = journal_get(&mut state, page);
    assert!(short.len() <= 128 * 1024);
    assert_eq!(
        parse_response(&short)["data"]["journalTail"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(parse_response(&short)["data"]["journalComplete"], false);
    let large = journal_get(&mut state, json!({"id":"root/2","journalLimit":32}));
    assert_eq!(large, journal_get(&mut state, json!({"id":"root/2"})));
}

#[test]
fn journal_get_reads_dot_siblings_without_mixing_namespaces() {
    let mut state = fresh_state();
    for id in [
        "root/child.9",
        "root/child.10",
        "root/child/11",
        "root/child.09",
    ] {
        insert_promise(&mut state, id, "resolved", HashMap::new(), NOW + 1000);
    }
    let read = |state: &mut OriginState, id: &str| {
        parse_response(&journal_get(state, json!({"id":id,"journalLimit":32})))
    };
    let response = read(&mut state, "root/child.9");
    let tail = response["data"]["journalTail"].as_array().unwrap();
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[0]["id"], "root/child.10");
    assert!(read(&mut state, "root/child.09")["data"]["journalTail"].is_null());
}
