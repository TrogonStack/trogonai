//! Mutation outcome contract tests.
//!
//! Each public mutation is driven through both public request shapes: the
//! NATS JSON envelope and the Connect-RPC proto3 JSON request. The tests pin
//! what a caller can learn from a repeat, from a read after the mutation, and
//! after a reply is lost once the state has committed.
//!
//! The Connect side parses the generated proto request type before applying
//! the same field mapping as `connectrpc::server`, so a request shape that the
//! HTTP transport would reject cannot silently pass here.

use std::collections::HashMap;
use std::sync::Mutex;

use durable_nats::connectrpc::proto::durable_nats::v1::{
    PromiseServiceCreateRequest, PromiseServiceGetRequest, PromiseServiceRegisterCallbackRequest,
    PromiseServiceRegisterListenerRequest, PromiseServiceSettleRequest,
    ScheduleServiceCreateRequest, ScheduleServiceDeleteRequest, ScheduleServiceGetRequest,
    TaskFenceKind, TaskServiceAcquireRequest, TaskServiceContinueRequest, TaskServiceCreateRequest,
    TaskServiceFenceRequest, TaskServiceFulfillRequest, TaskServiceGetRequest,
    TaskServiceHaltRequest, TaskServiceHeartbeatRequest, TaskServiceReleaseRequest,
    TaskServiceSuspendRequest, Value as ProtoValue,
};
use durable_nats::handler::dispatch;
use durable_nats::pipeline::{execute_request_with_io, ExecuteOptions, PipelineIo};
use durable_nats::protocol::{
    OutgoingMessage, OutgoingTimeout, RawRequest, RequestHead, Value, TASK_RETRY_TTL,
    TASK_TIMEOUT_TYPE_LEASE, VERSION,
};
use durable_nats::store::{Cache, CacheEntry, OriginState, StoreError};
use serde::de::DeserializeOwned;
use serde_json::{json, Value as Json};

const ORIGIN: &str = "mutation-outcomes";
const NOW: i64 = 1_000_000;
const FUTURE: i64 = 10_000_000;
const TARGET: &str = "nats://worker";

#[derive(Clone, Copy, Debug)]
enum Transport {
    Nats,
    Connect,
}

#[derive(Clone, Debug)]
enum FenceAction {
    Create {
        id: String,
        timeout_at: i64,
        param: Value,
        tags: HashMap<String, String>,
    },
    Settle {
        id: String,
        state: String,
        value: Value,
    },
}

#[derive(Clone, Debug)]
enum Mutation {
    PromiseGet {
        id: String,
    },
    PromiseCreate {
        id: String,
        timeout_at: i64,
        param: Value,
        tags: HashMap<String, String>,
    },
    PromiseSettle {
        id: String,
        state: String,
        value: Value,
    },
    RegisterCallback {
        awaiter: String,
        awaited: String,
    },
    RegisterListener {
        awaited: String,
        address: String,
    },
    TaskGet {
        id: String,
    },
    TaskCreate {
        id: String,
        pid: String,
        ttl: i64,
        timeout_at: i64,
        param: Value,
        tags: HashMap<String, String>,
    },
    TaskAcquire {
        id: String,
        version: i32,
        pid: String,
        ttl: i64,
    },
    TaskHeartbeat {
        pid: String,
        tasks: Vec<(String, i32)>,
    },
    TaskRelease {
        id: String,
        version: i32,
    },
    TaskSuspend {
        id: String,
        version: i32,
        callbacks: Vec<(String, String)>,
    },
    TaskFulfill {
        id: String,
        version: i32,
        state: String,
        value: Value,
    },
    TaskFence {
        id: String,
        version: i32,
        action: FenceAction,
    },
    TaskHalt {
        id: String,
    },
    TaskContinue {
        id: String,
    },
    ScheduleGet {
        id: String,
    },
    ScheduleCreate {
        id: String,
        cron: String,
        promise_id: String,
        promise_timeout: i64,
        param: Value,
        tags: HashMap<String, String>,
    },
    ScheduleDelete {
        id: String,
    },
}

fn value(data: &str) -> Value {
    Value {
        headers: None,
        data: Some(data.to_owned()),
    }
}

fn tag_map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn raw(data: Json) -> Box<serde_json::value::RawValue> {
    serde_json::value::RawValue::from_string(data.to_string()).unwrap()
}

fn head(corr: &str) -> RequestHead {
    RequestHead {
        corr_id: corr.to_owned(),
        version: VERSION.to_owned(),
        origin: ORIGIN.to_owned(),
        debug_time: None,
    }
}

fn proto_value(v: Option<ProtoValue>) -> Value {
    match v {
        None => Value::default(),
        Some(v) => Value {
            headers: if v.headers.is_empty() {
                None
            } else {
                Some(v.headers.into_iter().collect())
            },
            data: if v.data.is_empty() {
                None
            } else {
                Some(v.data)
            },
        },
    }
}

fn parse_proto<T: DeserializeOwned>(body: Json) -> T {
    serde_json::from_value(body).unwrap_or_else(|e| panic!("invalid Connect request shape: {e}"))
}

impl Mutation {
    fn kind(&self) -> &'static str {
        match self {
            Mutation::PromiseGet { .. } => "promise.get",
            Mutation::PromiseCreate { .. } => "promise.create",
            Mutation::PromiseSettle { .. } => "promise.settle",
            Mutation::RegisterCallback { .. } => "promise.register_callback",
            Mutation::RegisterListener { .. } => "promise.register_listener",
            Mutation::TaskGet { .. } => "task.get",
            Mutation::TaskCreate { .. } => "task.create",
            Mutation::TaskAcquire { .. } => "task.acquire",
            Mutation::TaskHeartbeat { .. } => "task.heartbeat",
            Mutation::TaskRelease { .. } => "task.release",
            Mutation::TaskSuspend { .. } => "task.suspend",
            Mutation::TaskFulfill { .. } => "task.fulfill",
            Mutation::TaskFence { .. } => "task.fence",
            Mutation::TaskHalt { .. } => "task.halt",
            Mutation::TaskContinue { .. } => "task.continue",
            Mutation::ScheduleGet { .. } => "schedule.get",
            Mutation::ScheduleCreate { .. } => "schedule.create",
            Mutation::ScheduleDelete { .. } => "schedule.delete",
        }
    }

    fn action_create_json(
        id: &str,
        timeout_at: i64,
        param: &Value,
        tags: &HashMap<String, String>,
    ) -> Json {
        json!({
            "kind": "promise.create",
            "head": {"corrId": "a", "version": VERSION, "workflow:origin": ORIGIN},
            "data": {"id": id, "timeoutAt": timeout_at, "param": param, "tags": tags},
        })
    }

    fn action_settle_json(id: &str, state: &str, value: &Value) -> Json {
        json!({
            "kind": "promise.settle",
            "head": {"corrId": "a", "version": VERSION, "workflow:origin": ORIGIN},
            "data": {"id": id, "state": state, "value": value},
        })
    }

    fn nats_data(&self) -> Json {
        match self {
            Mutation::PromiseGet { id } => json!({"id": id}),
            Mutation::PromiseCreate {
                id,
                timeout_at,
                param,
                tags,
            } => json!({"id": id, "timeoutAt": timeout_at, "param": param, "tags": tags}),
            Mutation::PromiseSettle { id, state, value } => {
                json!({"id": id, "state": state, "value": value})
            }
            Mutation::RegisterCallback { awaiter, awaited } => {
                json!({"awaiter": awaiter, "awaited": awaited})
            }
            Mutation::RegisterListener { awaited, address } => {
                json!({"awaited": awaited, "address": address})
            }
            Mutation::TaskGet { id } => json!({"id": id}),
            Mutation::TaskCreate {
                id,
                pid,
                ttl,
                timeout_at,
                param,
                tags,
            } => json!({
                "pid": pid,
                "ttl": ttl,
                "action": Self::action_create_json(id, *timeout_at, param, tags),
            }),
            Mutation::TaskAcquire {
                id,
                version,
                pid,
                ttl,
            } => json!({"id": id, "version": version, "pid": pid, "ttl": ttl}),
            Mutation::TaskHeartbeat { pid, tasks } => json!({
                "pid": pid,
                "tasks": tasks
                    .iter()
                    .map(|(id, version)| json!({"id": id, "version": version}))
                    .collect::<Vec<_>>(),
            }),
            Mutation::TaskRelease { id, version } => json!({"id": id, "version": version}),
            Mutation::TaskSuspend {
                id,
                version,
                callbacks,
            } => json!({
                "id": id,
                "version": version,
                "actions": callbacks
                    .iter()
                    .map(|(awaiter, awaited)| json!({
                        "kind": "promise.register_callback",
                        "head": {"corrId": "a", "version": VERSION, "workflow:origin": ORIGIN},
                        "data": {"awaiter": awaiter, "awaited": awaited},
                    }))
                    .collect::<Vec<_>>(),
            }),
            Mutation::TaskFulfill {
                id,
                version,
                state,
                value,
            } => json!({
                "id": id,
                "version": version,
                "action": Self::action_settle_json(id, state, value),
            }),
            Mutation::TaskFence {
                id,
                version,
                action,
            } => {
                let action = match action {
                    FenceAction::Create {
                        id,
                        timeout_at,
                        param,
                        tags,
                    } => Self::action_create_json(id, *timeout_at, param, tags),
                    FenceAction::Settle { id, state, value } => {
                        Self::action_settle_json(id, state, value)
                    }
                };
                json!({"id": id, "version": version, "action": action})
            }
            Mutation::TaskHalt { id } => json!({"id": id}),
            Mutation::TaskContinue { id } => json!({"id": id}),
            Mutation::ScheduleGet { id } => json!({"id": id}),
            Mutation::ScheduleCreate {
                id,
                cron,
                promise_id,
                promise_timeout,
                param,
                tags,
            } => json!({
                "id": id,
                "cron": cron,
                "promiseId": promise_id,
                "promiseTimeout": promise_timeout,
                "promiseParam": param,
                "promiseTags": tags,
            }),
            Mutation::ScheduleDelete { id } => json!({"id": id}),
        }
    }

    fn connect_body(&self) -> Json {
        match self {
            Mutation::PromiseGet { id } => json!({"origin": ORIGIN, "id": id}),
            Mutation::PromiseCreate {
                id,
                timeout_at,
                param,
                tags,
            } => json!({
                "origin": ORIGIN,
                "id": id,
                "timeoutAt": timeout_at,
                "param": param,
                "tags": tags,
            }),
            Mutation::PromiseSettle { id, state, value } => json!({
                "origin": ORIGIN,
                "id": id,
                "state": state,
                "value": value,
            }),
            Mutation::RegisterCallback { awaiter, awaited } => json!({
                "origin": ORIGIN,
                "awaiter": awaiter,
                "awaited": awaited,
            }),
            Mutation::RegisterListener { awaited, address } => json!({
                "origin": ORIGIN,
                "awaited": awaited,
                "address": address,
            }),
            Mutation::TaskGet { id } => json!({"origin": ORIGIN, "id": id}),
            Mutation::TaskCreate {
                id,
                pid,
                ttl,
                timeout_at,
                param,
                tags,
            } => json!({
                "origin": ORIGIN,
                "pid": pid,
                "ttl": ttl,
                "action": {
                    "promiseId": id,
                    "promiseTimeoutAt": timeout_at,
                    "promiseParam": param,
                    "promiseTags": tags,
                },
            }),
            Mutation::TaskAcquire {
                id,
                version,
                pid,
                ttl,
            } => json!({
                "origin": ORIGIN,
                "id": id,
                "version": version,
                "pid": pid,
                "ttl": ttl,
            }),
            Mutation::TaskHeartbeat { pid, tasks } => json!({
                "origin": ORIGIN,
                "pid": pid,
                "tasks": tasks
                    .iter()
                    .map(|(id, version)| json!({"id": id, "version": version}))
                    .collect::<Vec<_>>(),
            }),
            Mutation::TaskRelease { id, version } => {
                json!({"origin": ORIGIN, "id": id, "version": version})
            }
            Mutation::TaskSuspend {
                id,
                version,
                callbacks,
            } => json!({
                "origin": ORIGIN,
                "id": id,
                "version": version,
                "callbacks": callbacks
                    .iter()
                    .map(|(awaiter, awaited)| json!({"awaiter": awaiter, "awaited": awaited}))
                    .collect::<Vec<_>>(),
            }),
            Mutation::TaskFulfill {
                id,
                version,
                state,
                value,
            } => json!({
                "origin": ORIGIN,
                "id": id,
                "version": version,
                "action": {"promiseState": state, "promiseValue": value},
            }),
            Mutation::TaskFence {
                id,
                version,
                action,
            } => {
                let action = match action {
                    FenceAction::Create {
                        id,
                        timeout_at,
                        param,
                        tags,
                    } => json!({
                        "kind": "TASK_FENCE_KIND_PROMISE_CREATE",
                        "promiseId": id,
                        "promiseTimeoutAt": timeout_at,
                        "promiseParam": param,
                        "promiseTags": tags,
                    }),
                    FenceAction::Settle { id, state, value } => json!({
                        "kind": "TASK_FENCE_KIND_PROMISE_SETTLE",
                        "promiseId": id,
                        "promiseState": state,
                        "promiseValue": value,
                    }),
                };
                json!({"origin": ORIGIN, "id": id, "version": version, "action": action})
            }
            Mutation::TaskHalt { id } => json!({"origin": ORIGIN, "id": id}),
            Mutation::TaskContinue { id } => json!({"origin": ORIGIN, "id": id}),
            Mutation::ScheduleGet { id } => json!({"origin": ORIGIN, "id": id}),
            Mutation::ScheduleCreate {
                id,
                cron,
                promise_id,
                promise_timeout,
                param,
                tags,
            } => json!({
                "origin": ORIGIN,
                "id": id,
                "cron": cron,
                "promiseId": promise_id,
                "promiseTimeout": promise_timeout,
                "promiseParam": param,
                "promiseTags": tags,
            }),
            Mutation::ScheduleDelete { id } => json!({"origin": ORIGIN, "id": id}),
        }
    }

    fn nats_request(&self, corr: &str) -> RawRequest {
        RawRequest {
            kind: self.kind().to_owned(),
            head: head(corr),
            data: raw(self.nats_data()),
        }
    }

    /// Parses the proto3 JSON request, then applies the same field mapping as
    /// the Connect service implementation before dispatching.
    fn connect_request(&self, corr: &str) -> RawRequest {
        let body = self.connect_body();
        match self {
            Mutation::PromiseGet { .. } => {
                let req: PromiseServiceGetRequest = parse_proto(body);
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(json!({"id": req.id})),
                }
            }
            Mutation::PromiseCreate { .. } => {
                let req: PromiseServiceCreateRequest = parse_proto(body);
                let data = json!({
                    "id": req.id,
                    "timeoutAt": req.timeout_at,
                    "param": proto_value(req.param.into_option()),
                    "tags": req.tags,
                });
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(data),
                }
            }
            Mutation::PromiseSettle { .. } => {
                let req: PromiseServiceSettleRequest = parse_proto(body);
                let data = json!({
                    "id": req.id,
                    "state": req.state,
                    "value": proto_value(req.value.into_option()),
                });
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(data),
                }
            }
            Mutation::RegisterCallback { .. } => {
                let req: PromiseServiceRegisterCallbackRequest = parse_proto(body);
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(json!({"awaiter": req.awaiter, "awaited": req.awaited})),
                }
            }
            Mutation::RegisterListener { .. } => {
                let req: PromiseServiceRegisterListenerRequest = parse_proto(body);
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(json!({"awaited": req.awaited, "address": req.address})),
                }
            }
            Mutation::TaskGet { .. } => {
                let req: TaskServiceGetRequest = parse_proto(body);
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(json!({"id": req.id})),
                }
            }
            Mutation::TaskCreate { .. } => {
                let req: TaskServiceCreateRequest = parse_proto(body);
                let action = req.action.into_option().unwrap_or_default();
                let data = json!({
                    "pid": req.pid,
                    "ttl": req.ttl,
                    "action": Self::action_create_json(
                        &action.promise_id,
                        action.promise_timeout_at,
                        &proto_value(action.promise_param.into_option()),
                        &action.promise_tags.into_iter().collect(),
                    ),
                });
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(data),
                }
            }
            Mutation::TaskAcquire { .. } => {
                let req: TaskServiceAcquireRequest = parse_proto(body);
                let data = json!({
                    "id": req.id,
                    "version": req.version,
                    "pid": req.pid,
                    "ttl": req.ttl,
                });
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(data),
                }
            }
            Mutation::TaskHeartbeat { .. } => {
                let req: TaskServiceHeartbeatRequest = parse_proto(body);
                let data = json!({
                    "pid": req.pid,
                    "tasks": req
                        .tasks
                        .iter()
                        .map(|t| json!({"id": t.id, "version": t.version}))
                        .collect::<Vec<_>>(),
                });
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(data),
                }
            }
            Mutation::TaskRelease { .. } => {
                let req: TaskServiceReleaseRequest = parse_proto(body);
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(json!({"id": req.id, "version": req.version})),
                }
            }
            Mutation::TaskSuspend { .. } => {
                let req: TaskServiceSuspendRequest = parse_proto(body);
                let actions: Vec<Json> = req
                    .callbacks
                    .iter()
                    .map(|cb| {
                        json!({
                            "kind": "promise.register_callback",
                            "head": {
                                "corrId": "a",
                                "version": VERSION,
                                "workflow:origin": ORIGIN,
                            },
                            "data": {"awaiter": cb.awaiter, "awaited": cb.awaited},
                        })
                    })
                    .collect();
                let data = json!({"id": req.id, "version": req.version, "actions": actions});
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(data),
                }
            }
            Mutation::TaskFulfill { .. } => {
                let req: TaskServiceFulfillRequest = parse_proto(body);
                let action = req.action.into_option().unwrap_or_default();
                let data = json!({
                    "id": req.id,
                    "version": req.version,
                    "action": Self::action_settle_json(
                        &req.id,
                        &action.promise_state,
                        &proto_value(action.promise_value.into_option()),
                    ),
                });
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(data),
                }
            }
            Mutation::TaskFence { .. } => {
                let req: TaskServiceFenceRequest = parse_proto(body);
                let action = req.action.into_option().unwrap_or_default();
                let action = match action.kind {
                    buffa::EnumValue::Known(TaskFenceKind::PromiseCreate) => {
                        Self::action_create_json(
                            &action.promise_id,
                            action.promise_timeout_at,
                            &proto_value(action.promise_param.into_option()),
                            &action.promise_tags.into_iter().collect(),
                        )
                    }
                    buffa::EnumValue::Known(TaskFenceKind::PromiseSettle) => {
                        Self::action_settle_json(
                            &action.promise_id,
                            &action.promise_state,
                            &proto_value(action.promise_value.into_option()),
                        )
                    }
                    other => panic!("unsupported fence action: {other:?}"),
                };
                let data = json!({"id": req.id, "version": req.version, "action": action});
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(data),
                }
            }
            Mutation::TaskHalt { .. } => {
                let req: TaskServiceHaltRequest = parse_proto(body);
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(json!({"id": req.id})),
                }
            }
            Mutation::TaskContinue { .. } => {
                let req: TaskServiceContinueRequest = parse_proto(body);
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(json!({"id": req.id})),
                }
            }
            Mutation::ScheduleGet { .. } => {
                let req: ScheduleServiceGetRequest = parse_proto(body);
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(json!({"id": req.id})),
                }
            }
            Mutation::ScheduleCreate { .. } => {
                let req: ScheduleServiceCreateRequest = parse_proto(body);
                let data = json!({
                    "id": req.id,
                    "cron": req.cron,
                    "promiseId": req.promise_id,
                    "promiseTimeout": req.promise_timeout,
                    "promiseParam": proto_value(req.promise_param.into_option()),
                    "promiseTags": req.promise_tags,
                });
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(data),
                }
            }
            Mutation::ScheduleDelete { .. } => {
                let req: ScheduleServiceDeleteRequest = parse_proto(body);
                RawRequest {
                    kind: self.kind().to_owned(),
                    head: head(corr),
                    data: raw(json!({"id": req.id})),
                }
            }
        }
    }
}

fn invoke_corr(
    state: &mut OriginState,
    transport: Transport,
    mutation: &Mutation,
    now: i64,
    corr: &str,
) -> Json {
    let req = match transport {
        Transport::Nats => mutation.nats_request(corr),
        Transport::Connect => mutation.connect_request(corr),
    };
    let bytes = dispatch(state, &req, None, None, now, false)
        .expect("public requests always produce a response");
    serde_json::from_slice(&bytes).unwrap()
}

fn invoke(state: &mut OriginState, transport: Transport, mutation: &Mutation, now: i64) -> Json {
    invoke_corr(state, transport, mutation, now, "c1")
}

fn status(response: &Json) -> i64 {
    response["head"]["status"].as_i64().unwrap()
}

fn for_each_transport(test: impl Fn(Transport)) {
    test(Transport::Nats);
    test(Transport::Connect);
}

fn promise_create(id: &str, param: &str) -> Mutation {
    Mutation::PromiseCreate {
        id: id.to_owned(),
        timeout_at: FUTURE,
        param: value(param),
        tags: HashMap::new(),
    }
}

fn targeted_create(id: &str) -> Mutation {
    Mutation::PromiseCreate {
        id: id.to_owned(),
        timeout_at: FUTURE,
        param: value("job"),
        tags: tag_map(&[("workflow:target", TARGET)]),
    }
}

fn external_create(id: &str) -> Mutation {
    Mutation::PromiseCreate {
        id: id.to_owned(),
        timeout_at: FUTURE,
        param: Value::default(),
        tags: tag_map(&[("workflow:external", "true")]),
    }
}

fn task_create(id: &str, pid: &str, ttl: i64) -> Mutation {
    Mutation::TaskCreate {
        id: id.to_owned(),
        pid: pid.to_owned(),
        ttl,
        timeout_at: FUTURE,
        param: value("job"),
        tags: tag_map(&[("workflow:target", TARGET)]),
    }
}

fn get_promise(state: &mut OriginState, transport: Transport, id: &str, now: i64) -> Json {
    invoke(
        state,
        transport,
        &Mutation::PromiseGet { id: id.to_owned() },
        now,
    )
}

fn get_task(state: &mut OriginState, transport: Transport, id: &str, now: i64) -> Json {
    invoke(
        state,
        transport,
        &Mutation::TaskGet { id: id.to_owned() },
        now,
    )
}

fn get_schedule(state: &mut OriginState, transport: Transport, id: &str, now: i64) -> Json {
    invoke(
        state,
        transport,
        &Mutation::ScheduleGet { id: id.to_owned() },
        now,
    )
}

fn fire_task_lease_timeout(state: &mut OriginState, id: &str, version: i32, now: i64) {
    let timeout_at = state.tasks[id].timeout_at.expect("armed lease");
    let req = RawRequest {
        kind: "task.timeout".to_owned(),
        head: head("timeout"),
        data: raw(json!({
            "id": id,
            "version": version,
            "type": TASK_TIMEOUT_TYPE_LEASE,
            "timeoutAt": timeout_at,
        })),
    };
    assert!(dispatch(state, &req, None, None, now, false).is_none());
}

// ---- promise.create ----

#[test]
fn promise_create_same_intent_is_idempotent_on_both_transports() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        let create = promise_create("p-same", "first");
        let first = invoke(&mut state, transport, &create, NOW);
        let second = invoke_corr(&mut state, transport, &create, NOW, "c2");
        assert_eq!(status(&first), 200);
        assert_eq!(status(&second), 200);
        assert_eq!(first["data"]["promise"], second["data"]["promise"]);
        assert_eq!(state.promises.len(), 1);
    });
}

#[test]
fn promise_create_conflicting_intent_returns_the_retained_record() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        let first_intent = promise_create("p-conflict", "first");
        let first = invoke(&mut state, transport, &first_intent, NOW);
        let conflicting = Mutation::PromiseCreate {
            id: "p-conflict".to_owned(),
            timeout_at: FUTURE + 1,
            param: value("second"),
            tags: tag_map(&[("app", "other")]),
        };
        let retry = invoke_corr(&mut state, transport, &conflicting, NOW, "c2");

        assert_eq!(status(&retry), 200);
        assert_eq!(retry["data"]["promise"], first["data"]["promise"]);
        assert_eq!(retry["data"]["promise"]["param"]["data"], "first");
        assert_ne!(retry["data"]["promise"]["param"], conflicting_param());
        assert_eq!(
            state.promises["p-conflict"].param.data.as_deref(),
            Some("first")
        );
        assert_eq!(state.promises["p-conflict"].timeout_at, FUTURE);
    });
}

fn conflicting_param() -> Json {
    json!({"data": "second"})
}

#[test]
fn promise_create_expired_record_is_terminal_evidence() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        let create = Mutation::PromiseCreate {
            id: "p-expiry".to_owned(),
            timeout_at: NOW + 100,
            param: value("kept"),
            tags: HashMap::new(),
        };
        assert_eq!(status(&invoke(&mut state, transport, &create, NOW)), 200);

        let retry = invoke_corr(&mut state, transport, &create, NOW + 200, "c2");
        assert_eq!(status(&retry), 200);
        assert_eq!(retry["data"]["promise"]["state"], "rejected_timedout");
        assert_eq!(retry["data"]["promise"]["param"]["data"], "kept");

        let timer = Mutation::PromiseCreate {
            id: "timer-expiry".to_owned(),
            timeout_at: NOW + 100,
            param: Value::default(),
            tags: tag_map(&[("workflow:timer", "true")]),
        };
        assert_eq!(status(&invoke(&mut state, transport, &timer, NOW)), 200);
        let retry = invoke_corr(&mut state, transport, &timer, NOW + 200, "c3");
        assert_eq!(status(&retry), 200);
        assert_eq!(retry["data"]["promise"]["state"], "resolved");
    });
}

#[test]
fn absent_promise_evidence_is_a_not_found_read() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        assert_eq!(
            status(&get_promise(&mut state, transport, "missing", NOW)),
            404
        );
    });
}

// ---- promise.settle ----

#[test]
fn promise_settle_same_intent_is_idempotent() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(
            &mut state,
            transport,
            &promise_create("p-settle", "arg"),
            NOW,
        );
        let settle = Mutation::PromiseSettle {
            id: "p-settle".to_owned(),
            state: "resolved".to_owned(),
            value: value("done"),
        };
        let first = invoke(&mut state, transport, &settle, NOW);
        let second = invoke_corr(&mut state, transport, &settle, NOW, "c2");
        assert_eq!(status(&first), 200);
        assert_eq!(status(&second), 200);
        assert_eq!(first["data"]["promise"], second["data"]["promise"]);
        assert_eq!(second["data"]["promise"]["state"], "resolved");
        assert_eq!(second["data"]["promise"]["value"]["data"], "done");
    });
}

#[test]
fn promise_settle_conflicting_intent_keeps_the_first_outcome() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(
            &mut state,
            transport,
            &promise_create("p-settle-c", "arg"),
            NOW,
        );
        let first_intent = Mutation::PromiseSettle {
            id: "p-settle-c".to_owned(),
            state: "resolved".to_owned(),
            value: value("first"),
        };
        let first = invoke(&mut state, transport, &first_intent, NOW);
        let conflicting = Mutation::PromiseSettle {
            id: "p-settle-c".to_owned(),
            state: "rejected".to_owned(),
            value: value("second"),
        };
        let retry = invoke_corr(&mut state, transport, &conflicting, NOW, "c2");

        assert_eq!(status(&retry), 200);
        assert_eq!(retry["data"]["promise"], first["data"]["promise"]);
        assert_eq!(retry["data"]["promise"]["state"], "resolved");
        assert_eq!(retry["data"]["promise"]["value"]["data"], "first");
    });
}

#[test]
fn promise_settle_expired_or_absent_evidence_is_distinguishable() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        let create = Mutation::PromiseCreate {
            id: "p-settle-exp".to_owned(),
            timeout_at: NOW + 100,
            param: Value::default(),
            tags: HashMap::new(),
        };
        invoke(&mut state, transport, &create, NOW);
        let late_settle = Mutation::PromiseSettle {
            id: "p-settle-exp".to_owned(),
            state: "resolved".to_owned(),
            value: Value::default(),
        };
        let expired = invoke_corr(&mut state, transport, &late_settle, NOW + 200, "c2");
        assert_eq!(status(&expired), 200);
        assert_eq!(expired["data"]["promise"]["state"], "rejected_timedout");

        let missing = Mutation::PromiseSettle {
            id: "never-created".to_owned(),
            state: "resolved".to_owned(),
            value: Value::default(),
        };
        assert_eq!(status(&invoke(&mut state, transport, &missing, NOW)), 404);
    });
}

// ---- promise.register_callback and promise.register_listener ----

#[test]
fn callback_registration_is_deduplicated_by_identity() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(&mut state, transport, &external_create("awaited"), NOW);
        invoke(&mut state, transport, &targeted_create("awaiter"), NOW);
        let register = Mutation::RegisterCallback {
            awaiter: "awaiter".to_owned(),
            awaited: "awaited".to_owned(),
        };
        assert_eq!(status(&invoke(&mut state, transport, &register, NOW)), 200);
        assert_eq!(
            status(&invoke_corr(&mut state, transport, &register, NOW, "c2")),
            200
        );
        assert_eq!(state.callbacks["awaited"], vec!["awaiter".to_owned()]);

        invoke(&mut state, transport, &external_create("awaited-2"), NOW);
        let other = Mutation::RegisterCallback {
            awaiter: "awaiter".to_owned(),
            awaited: "awaited-2".to_owned(),
        };
        assert_eq!(status(&invoke(&mut state, transport, &other, NOW)), 200);
        assert_eq!(state.callbacks["awaited-2"], vec!["awaiter".to_owned()]);
    });
}

#[test]
fn callback_on_settled_awaited_resumes_without_duplicate_resumes() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(&mut state, transport, &external_create("awaited-s"), NOW);
        invoke(&mut state, transport, &targeted_create("awaiter-s"), NOW);
        let settle = Mutation::PromiseSettle {
            id: "awaited-s".to_owned(),
            state: "resolved".to_owned(),
            value: Value::default(),
        };
        invoke(&mut state, transport, &settle, NOW);
        let register = Mutation::RegisterCallback {
            awaiter: "awaiter-s".to_owned(),
            awaited: "awaited-s".to_owned(),
        };
        let first = invoke(&mut state, transport, &register, NOW);
        let second = invoke_corr(&mut state, transport, &register, NOW, "c2");
        assert_eq!(status(&first), 200);
        assert_eq!(status(&second), 200);
        assert_eq!(first["data"]["promise"]["state"], "resolved");
        assert_eq!(
            state.tasks["awaiter-s"]
                .resumes
                .iter()
                .filter(|id| id.as_str() == "awaited-s")
                .count(),
            1
        );
    });
}

#[test]
fn callback_and_listener_absent_evidence() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(&mut state, transport, &targeted_create("awaiter-a"), NOW);
        let missing_awaited = Mutation::RegisterCallback {
            awaiter: "awaiter-a".to_owned(),
            awaited: "missing".to_owned(),
        };
        assert_eq!(
            status(&invoke(&mut state, transport, &missing_awaited, NOW)),
            404
        );
        let missing_awaiter = Mutation::RegisterCallback {
            awaiter: "missing".to_owned(),
            awaited: "awaiter-a".to_owned(),
        };
        assert_eq!(
            status(&invoke(&mut state, transport, &missing_awaiter, NOW)),
            422
        );
        let listener = Mutation::RegisterListener {
            awaited: "missing".to_owned(),
            address: "nats://listener".to_owned(),
        };
        assert_eq!(status(&invoke(&mut state, transport, &listener, NOW)), 404);
    });
}

#[test]
fn listener_registration_is_deduplicated_by_identity() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(&mut state, transport, &external_create("awaited-l"), NOW);
        let register = Mutation::RegisterListener {
            awaited: "awaited-l".to_owned(),
            address: "nats://listener".to_owned(),
        };
        assert_eq!(status(&invoke(&mut state, transport, &register, NOW)), 200);
        assert_eq!(
            status(&invoke_corr(&mut state, transport, &register, NOW, "c2")),
            200
        );
        assert_eq!(
            state.listeners["awaited-l"],
            vec!["nats://listener".to_owned()]
        );

        let second_address = Mutation::RegisterListener {
            awaited: "awaited-l".to_owned(),
            address: "nats://listener-2".to_owned(),
        };
        assert_eq!(
            status(&invoke(&mut state, transport, &second_address, NOW)),
            200
        );
        assert_eq!(state.listeners["awaited-l"].len(), 2);
    });
}

// ---- task.create ----

#[test]
fn task_create_repeat_while_acquired_is_a_fenced_conflict() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        let create = task_create("t-create", "worker-1", 5_000);
        let first = invoke(&mut state, transport, &create, NOW);
        let second = invoke_corr(&mut state, transport, &create, NOW, "c2");
        assert_eq!(status(&first), 200);
        assert_eq!(first["data"]["task"]["state"], "acquired");
        assert_eq!(first["data"]["task"]["version"], 1);
        assert_eq!(status(&second), 409);
        assert_eq!(state.tasks["t-create"].version, 1);
        assert_eq!(state.tasks["t-create"].pid.as_deref(), Some("worker-1"));
    });
}

#[test]
fn task_create_repeat_after_fulfillment_returns_the_existing_task() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        let create = Mutation::TaskCreate {
            id: "t-create-done".to_owned(),
            pid: "worker-1".to_owned(),
            ttl: 5_000,
            timeout_at: NOW - 1,
            param: value("job"),
            tags: tag_map(&[("workflow:target", TARGET)]),
        };
        let first = invoke(&mut state, transport, &create, NOW);
        let second = invoke_corr(&mut state, transport, &create, NOW, "c2");
        assert_eq!(status(&first), 200);
        assert_eq!(first["data"]["task"]["state"], "fulfilled");
        assert_eq!(status(&second), 200);
        assert_eq!(second["data"]["task"], first["data"]["task"]);
        assert_eq!(second["data"]["promise"], first["data"]["promise"]);

        let conflicting = Mutation::TaskCreate {
            id: "t-create-done".to_owned(),
            pid: "worker-2".to_owned(),
            ttl: 9_000,
            timeout_at: NOW - 1,
            param: value("other"),
            tags: tag_map(&[("workflow:target", TARGET), ("app", "other")]),
        };
        let third = invoke_corr(&mut state, transport, &conflicting, NOW, "c3");
        assert_eq!(status(&third), 200);
        assert_eq!(third["data"]["task"], first["data"]["task"]);
        assert_eq!(third["data"]["promise"], first["data"]["promise"]);
        assert_eq!(third["data"]["promise"]["param"]["data"], "job");
    });
}

#[test]
fn task_create_pending_offer_is_reacquired_with_a_new_version() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(&mut state, transport, &targeted_create("t-reacquire"), NOW);
        let create = task_create("t-reacquire", "worker-1", 1_000);
        let first = invoke(&mut state, transport, &create, NOW);
        assert_eq!(status(&first), 200);
        assert_eq!(first["data"]["task"]["version"], 1);

        fire_task_lease_timeout(&mut state, "t-reacquire", 1, NOW + 1_000);
        let second = invoke_corr(&mut state, transport, &create, NOW + 1_000, "c2");
        assert_eq!(status(&second), 200);
        assert_eq!(second["data"]["task"]["version"], 2);
        assert_eq!(second["data"]["task"]["pid"], "worker-1");

        let conflicting = task_create("t-reacquire", "worker-2", 9_000);
        let third = invoke_corr(&mut state, transport, &conflicting, NOW + 1_000, "c3");
        assert_eq!(status(&third), 409);
        assert_eq!(state.tasks["t-reacquire"].pid.as_deref(), Some("worker-1"));
    });
}

// ---- task.acquire ----

#[test]
fn task_acquire_repeat_is_fenced_and_read_shows_the_owner() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(&mut state, transport, &targeted_create("t-acq"), NOW);
        let acquire = Mutation::TaskAcquire {
            id: "t-acq".to_owned(),
            version: 0,
            pid: "worker-1".to_owned(),
            ttl: 5_000,
        };
        let first = invoke(&mut state, transport, &acquire, NOW);
        let retry = invoke_corr(&mut state, transport, &acquire, NOW, "c2");
        assert_eq!(status(&first), 200);
        assert_eq!(first["data"]["task"]["version"], 1);
        assert_eq!(status(&retry), 409);

        let read = get_task(&mut state, transport, "t-acq", NOW);
        assert_eq!(status(&read), 200);
        assert_eq!(read["data"]["task"]["state"], "acquired");
        assert_eq!(read["data"]["task"]["version"], 1);
        assert_eq!(read["data"]["task"]["pid"], "worker-1");

        let other = Mutation::TaskAcquire {
            id: "t-acq".to_owned(),
            version: 0,
            pid: "worker-2".to_owned(),
            ttl: 9_000,
        };
        assert_eq!(
            status(&invoke_corr(&mut state, transport, &other, NOW, "c3")),
            409
        );
        assert_eq!(state.tasks["t-acq"].pid.as_deref(), Some("worker-1"));
    });
}

#[test]
fn task_acquire_expired_lease_leaves_a_pending_offer_at_the_same_version() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(&mut state, transport, &targeted_create("t-acq-exp"), NOW);
        let acquire = Mutation::TaskAcquire {
            id: "t-acq-exp".to_owned(),
            version: 0,
            pid: "worker-1".to_owned(),
            ttl: 1_000,
        };
        assert_eq!(status(&invoke(&mut state, transport, &acquire, NOW)), 200);
        fire_task_lease_timeout(&mut state, "t-acq-exp", 1, NOW + 1_000);

        let read = get_task(&mut state, transport, "t-acq-exp", NOW + 1_000);
        assert_eq!(read["data"]["task"]["state"], "pending");
        assert_eq!(read["data"]["task"]["version"], 1);
        assert_eq!(read["data"]["task"]["pid"], Json::Null);

        assert_eq!(
            status(&invoke_corr(
                &mut state,
                transport,
                &acquire,
                NOW + 1_000,
                "c2"
            )),
            409
        );
        let reacquire = Mutation::TaskAcquire {
            id: "t-acq-exp".to_owned(),
            version: 1,
            pid: "worker-1".to_owned(),
            ttl: 1_000,
        };
        let next = invoke_corr(&mut state, transport, &reacquire, NOW + 1_000, "c3");
        assert_eq!(status(&next), 200);
        assert_eq!(next["data"]["task"]["version"], 2);
    });
}

#[test]
fn task_acquire_absent_evidence_is_not_found() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        let acquire = Mutation::TaskAcquire {
            id: "missing".to_owned(),
            version: 0,
            pid: "worker-1".to_owned(),
            ttl: 1_000,
        };
        assert_eq!(status(&invoke(&mut state, transport, &acquire, NOW)), 404);
    });
}

// ---- task.heartbeat ----

#[test]
fn heartbeat_repeats_renew_only_the_matching_pid_and_version() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(
            &mut state,
            transport,
            &task_create("t-hb", "worker-1", 5_000),
            NOW,
        );
        let heartbeat = Mutation::TaskHeartbeat {
            pid: "worker-1".to_owned(),
            tasks: vec![("t-hb".to_owned(), 1)],
        };
        assert_eq!(status(&invoke(&mut state, transport, &heartbeat, NOW)), 200);
        assert_eq!(state.tasks["t-hb"].timeout_at, Some(NOW + 5_000));
        assert_eq!(
            status(&invoke_corr(
                &mut state,
                transport,
                &heartbeat,
                NOW + 1_000,
                "c2"
            )),
            200
        );
        assert_eq!(state.tasks["t-hb"].timeout_at, Some(NOW + 6_000));

        let wrong_version = Mutation::TaskHeartbeat {
            pid: "worker-1".to_owned(),
            tasks: vec![("t-hb".to_owned(), 2)],
        };
        assert_eq!(
            status(&invoke_corr(
                &mut state,
                transport,
                &wrong_version,
                NOW + 2_000,
                "c3"
            )),
            200
        );
        assert_eq!(state.tasks["t-hb"].timeout_at, Some(NOW + 6_000));

        let wrong_pid = Mutation::TaskHeartbeat {
            pid: "worker-2".to_owned(),
            tasks: vec![("t-hb".to_owned(), 1)],
        };
        assert_eq!(
            status(&invoke_corr(
                &mut state,
                transport,
                &wrong_pid,
                NOW + 2_000,
                "c4"
            )),
            200
        );
        assert_eq!(state.tasks["t-hb"].timeout_at, Some(NOW + 6_000));

        let read = get_task(&mut state, transport, "t-hb", NOW + 2_000);
        assert_eq!(read["data"]["task"]["pid"], "worker-1");
        assert_eq!(read["data"]["task"]["version"], 1);
    });
}

#[test]
fn heartbeat_absent_evidence_is_an_empty_success_and_a_missing_read() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        let heartbeat = Mutation::TaskHeartbeat {
            pid: "worker-1".to_owned(),
            tasks: vec![("missing".to_owned(), 0)],
        };
        let response = invoke(&mut state, transport, &heartbeat, NOW);
        assert_eq!(status(&response), 200);
        assert_eq!(response["data"], json!({}));
        assert_eq!(
            status(&get_task(&mut state, transport, "missing", NOW)),
            404
        );
    });
}

// ---- task.release ----

#[test]
fn task_release_repeat_is_fenced_and_read_shows_the_pending_offer() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(
            &mut state,
            transport,
            &task_create("t-release", "worker-1", 5_000),
            NOW,
        );
        let release = Mutation::TaskRelease {
            id: "t-release".to_owned(),
            version: 1,
        };
        assert_eq!(status(&invoke(&mut state, transport, &release, NOW)), 200);
        assert_eq!(
            status(&invoke_corr(&mut state, transport, &release, NOW, "c2")),
            409
        );
        let read = get_task(&mut state, transport, "t-release", NOW);
        assert_eq!(read["data"]["task"]["state"], "pending");
        assert_eq!(read["data"]["task"]["version"], 1);
        assert_eq!(read["data"]["task"]["pid"], Json::Null);

        let stale = Mutation::TaskRelease {
            id: "t-release".to_owned(),
            version: 0,
        };
        assert_eq!(
            status(&invoke_corr(&mut state, transport, &stale, NOW, "c3")),
            409
        );
    });
}

#[test]
fn task_release_absent_evidence_is_not_found() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        let release = Mutation::TaskRelease {
            id: "missing".to_owned(),
            version: 0,
        };
        assert_eq!(status(&invoke(&mut state, transport, &release, NOW)), 404);
    });
}

// ---- task.suspend ----

#[test]
fn task_suspend_repeat_is_fenced_and_read_shows_suspended() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(&mut state, transport, &external_create("awaited-sus"), NOW);
        invoke(
            &mut state,
            transport,
            &task_create("t-sus", "worker-1", 5_000),
            NOW,
        );
        let suspend = Mutation::TaskSuspend {
            id: "t-sus".to_owned(),
            version: 1,
            callbacks: vec![("t-sus".to_owned(), "awaited-sus".to_owned())],
        };
        assert_eq!(status(&invoke(&mut state, transport, &suspend, NOW)), 200);
        assert_eq!(
            status(&invoke_corr(&mut state, transport, &suspend, NOW, "c2")),
            409
        );
        let read = get_task(&mut state, transport, "t-sus", NOW);
        assert_eq!(read["data"]["task"]["state"], "suspended");
        assert_eq!(read["data"]["task"]["version"], 1);
        assert_eq!(state.callbacks["awaited-sus"], vec!["t-sus".to_owned()]);
    });
}

#[test]
fn task_suspend_resume_immediately_is_repeatable_without_suspending() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(&mut state, transport, &external_create("awaited-300"), NOW);
        invoke(
            &mut state,
            transport,
            &task_create("t-sus-300", "worker-1", 5_000),
            NOW,
        );
        let settle = Mutation::PromiseSettle {
            id: "awaited-300".to_owned(),
            state: "resolved".to_owned(),
            value: Value::default(),
        };
        invoke(&mut state, transport, &settle, NOW);

        let suspend = Mutation::TaskSuspend {
            id: "t-sus-300".to_owned(),
            version: 1,
            callbacks: vec![("t-sus-300".to_owned(), "awaited-300".to_owned())],
        };
        let first = invoke(&mut state, transport, &suspend, NOW);
        let second = invoke_corr(&mut state, transport, &suspend, NOW, "c2");
        assert_eq!(status(&first), 300);
        assert_eq!(status(&second), 300);
        assert_eq!(state.tasks["t-sus-300"].state, "acquired");

        invoke(
            &mut state,
            transport,
            &external_create("awaited-pending"),
            NOW,
        );
        let different = Mutation::TaskSuspend {
            id: "t-sus-300".to_owned(),
            version: 1,
            callbacks: vec![("t-sus-300".to_owned(), "awaited-pending".to_owned())],
        };
        let third = invoke_corr(&mut state, transport, &different, NOW, "c3");
        assert_eq!(status(&third), 200);
        assert_eq!(state.tasks["t-sus-300"].state, "suspended");
    });
}

#[test]
fn task_suspend_absent_or_invalid_evidence() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        let missing = Mutation::TaskSuspend {
            id: "missing".to_owned(),
            version: 0,
            callbacks: vec![("missing".to_owned(), "some-awaited".to_owned())],
        };
        assert_eq!(status(&invoke(&mut state, transport, &missing, NOW)), 404);

        invoke(
            &mut state,
            transport,
            &task_create("t-sus-bad", "worker-1", 5_000),
            NOW,
        );
        let bad_awaited = Mutation::TaskSuspend {
            id: "t-sus-bad".to_owned(),
            version: 1,
            callbacks: vec![("t-sus-bad".to_owned(), "missing".to_owned())],
        };
        assert_eq!(
            status(&invoke(&mut state, transport, &bad_awaited, NOW)),
            422
        );
    });
}

// ---- task.halt and task.continue ----

#[test]
fn task_halt_is_idempotent_and_continue_is_fenced() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(
            &mut state,
            transport,
            &task_create("t-halt", "worker-1", 5_000),
            NOW,
        );
        let halt = Mutation::TaskHalt {
            id: "t-halt".to_owned(),
        };
        assert_eq!(status(&invoke(&mut state, transport, &halt, NOW)), 200);
        assert_eq!(
            status(&invoke_corr(&mut state, transport, &halt, NOW, "c2")),
            200
        );
        assert_eq!(
            get_task(&mut state, transport, "t-halt", NOW)["data"]["task"]["state"],
            "halted"
        );

        let cont = Mutation::TaskContinue {
            id: "t-halt".to_owned(),
        };
        assert_eq!(status(&invoke(&mut state, transport, &cont, NOW)), 200);
        assert_eq!(
            status(&invoke_corr(&mut state, transport, &cont, NOW, "c3")),
            409
        );
        let read = get_task(&mut state, transport, "t-halt", NOW);
        assert_eq!(read["data"]["task"]["state"], "pending");
        assert_eq!(read["data"]["task"]["version"], 1);

        assert_eq!(
            status(&invoke(
                &mut state,
                transport,
                &Mutation::TaskHalt {
                    id: "missing".to_owned()
                },
                NOW
            )),
            404
        );
        assert_eq!(
            status(&invoke(
                &mut state,
                transport,
                &Mutation::TaskContinue {
                    id: "missing".to_owned()
                },
                NOW
            )),
            404
        );
    });
}

// ---- task.fulfill ----

#[test]
fn task_fulfill_repeat_is_fenced_and_the_promise_is_authoritative() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(
            &mut state,
            transport,
            &task_create("t-ful", "worker-1", 5_000),
            NOW,
        );
        let fulfill = Mutation::TaskFulfill {
            id: "t-ful".to_owned(),
            version: 1,
            state: "resolved".to_owned(),
            value: value("done"),
        };
        let first = invoke(&mut state, transport, &fulfill, NOW);
        let retry = invoke_corr(&mut state, transport, &fulfill, NOW, "c2");
        assert_eq!(status(&first), 200);
        assert_eq!(first["data"]["promise"]["state"], "resolved");
        assert_eq!(status(&retry), 409);

        let conflicting = Mutation::TaskFulfill {
            id: "t-ful".to_owned(),
            version: 1,
            state: "rejected".to_owned(),
            value: value("other"),
        };
        assert_eq!(
            status(&invoke_corr(&mut state, transport, &conflicting, NOW, "c3")),
            409
        );

        let promise = get_promise(&mut state, transport, "t-ful", NOW);
        assert_eq!(promise["data"]["promise"]["state"], "resolved");
        assert_eq!(promise["data"]["promise"]["value"]["data"], "done");
        assert_eq!(
            get_task(&mut state, transport, "t-ful", NOW)["data"]["task"]["state"],
            "fulfilled"
        );
    });
}

#[test]
fn task_fulfill_expired_lease_is_fenced_and_root_expiry_is_terminal() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(
            &mut state,
            transport,
            &task_create("t-ful-exp", "worker-1", 1_000),
            NOW,
        );
        let fulfill = Mutation::TaskFulfill {
            id: "t-ful-exp".to_owned(),
            version: 1,
            state: "resolved".to_owned(),
            value: Value::default(),
        };
        fire_task_lease_timeout(&mut state, "t-ful-exp", 1, NOW + 1_000);
        assert_eq!(
            status(&invoke_corr(
                &mut state,
                transport,
                &fulfill,
                NOW + 1_000,
                "c2"
            )),
            409
        );
        assert_eq!(
            get_task(&mut state, transport, "t-ful-exp", NOW + 1_000)["data"]["task"]["state"],
            "pending"
        );

        let create = Mutation::TaskCreate {
            id: "t-ful-root-exp".to_owned(),
            pid: "worker-1".to_owned(),
            ttl: 5_000,
            timeout_at: NOW + 100,
            param: Value::default(),
            tags: tag_map(&[("workflow:target", TARGET)]),
        };
        invoke(&mut state, transport, &create, NOW);
        let late = Mutation::TaskFulfill {
            id: "t-ful-root-exp".to_owned(),
            version: 1,
            state: "resolved".to_owned(),
            value: Value::default(),
        };
        assert_eq!(
            status(&invoke_corr(&mut state, transport, &late, NOW + 200, "c3")),
            409
        );
        assert_eq!(
            get_promise(&mut state, transport, "t-ful-root-exp", NOW + 200)["data"]["promise"]
                ["state"],
            "rejected_timedout"
        );
    });
}

#[test]
fn task_fulfill_absent_evidence_is_not_found() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        let fulfill = Mutation::TaskFulfill {
            id: "missing".to_owned(),
            version: 0,
            state: "resolved".to_owned(),
            value: Value::default(),
        };
        assert_eq!(status(&invoke(&mut state, transport, &fulfill, NOW)), 404);
    });
}

// ---- task.fence ----

#[test]
fn task_fence_repeats_are_idempotent_at_the_inner_action() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(
            &mut state,
            transport,
            &task_create("t-fence", "worker-1", 5_000),
            NOW,
        );
        let create_child = Mutation::TaskFence {
            id: "t-fence".to_owned(),
            version: 1,
            action: FenceAction::Create {
                id: "child".to_owned(),
                timeout_at: FUTURE,
                param: value("first"),
                tags: HashMap::new(),
            },
        };
        let first = invoke(&mut state, transport, &create_child, NOW);
        let second = invoke_corr(&mut state, transport, &create_child, NOW, "c2");
        assert_eq!(status(&first), 200);
        assert_eq!(first["data"]["action"]["head"]["status"], 200);
        assert_eq!(status(&second), 200);
        assert_eq!(
            second["data"]["action"]["data"]["promise"],
            first["data"]["action"]["data"]["promise"]
        );

        let conflicting = Mutation::TaskFence {
            id: "t-fence".to_owned(),
            version: 1,
            action: FenceAction::Create {
                id: "child".to_owned(),
                timeout_at: FUTURE,
                param: value("second"),
                tags: HashMap::new(),
            },
        };
        let third = invoke_corr(&mut state, transport, &conflicting, NOW, "c3");
        assert_eq!(status(&third), 200);
        assert_eq!(
            third["data"]["action"]["data"]["promise"]["param"]["data"],
            "first"
        );

        let settle = Mutation::TaskFence {
            id: "t-fence".to_owned(),
            version: 1,
            action: FenceAction::Settle {
                id: "child".to_owned(),
                state: "resolved".to_owned(),
                value: value("done"),
            },
        };
        assert_eq!(status(&invoke(&mut state, transport, &settle, NOW)), 200);
        let conflicting_settle = Mutation::TaskFence {
            id: "t-fence".to_owned(),
            version: 1,
            action: FenceAction::Settle {
                id: "child".to_owned(),
                state: "rejected".to_owned(),
                value: value("other"),
            },
        };
        let retry_settle = invoke_corr(&mut state, transport, &conflicting_settle, NOW, "c4");
        assert_eq!(status(&retry_settle), 200);
        assert_eq!(
            retry_settle["data"]["action"]["data"]["promise"]["state"],
            "resolved"
        );
        assert_eq!(
            retry_settle["data"]["action"]["data"]["promise"]["value"]["data"],
            "done"
        );
        assert_eq!(state.tasks["t-fence"].state, "acquired");
        assert_eq!(state.tasks["t-fence"].version, 1);
    });
}

#[test]
fn task_fence_fences_stale_versions_and_reports_missing_actions() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(
            &mut state,
            transport,
            &task_create("t-fence-guard", "worker-1", 5_000),
            NOW,
        );
        let stale = Mutation::TaskFence {
            id: "t-fence-guard".to_owned(),
            version: 0,
            action: FenceAction::Create {
                id: "child-stale".to_owned(),
                timeout_at: FUTURE,
                param: Value::default(),
                tags: HashMap::new(),
            },
        };
        assert_eq!(status(&invoke(&mut state, transport, &stale, NOW)), 409);

        let settle_missing_child = Mutation::TaskFence {
            id: "t-fence-guard".to_owned(),
            version: 1,
            action: FenceAction::Settle {
                id: "no-child".to_owned(),
                state: "resolved".to_owned(),
                value: Value::default(),
            },
        };
        let response = invoke(&mut state, transport, &settle_missing_child, NOW);
        assert_eq!(status(&response), 200);
        assert_eq!(response["data"]["action"]["head"]["status"], 404);
    });
}

// ---- schedule.create and schedule.delete ----

fn schedule_create(id: &str, cron: &str, param: &str) -> Mutation {
    Mutation::ScheduleCreate {
        id: id.to_owned(),
        cron: cron.to_owned(),
        promise_id: format!("p-{id}-{{{{.timestamp}}}}"),
        promise_timeout: 60_000,
        param: value(param),
        tags: HashMap::new(),
    }
}

#[test]
fn schedule_create_same_intent_is_idempotent() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        let create = schedule_create("s-same", "*/5 * * * *", "first");
        let first = invoke(&mut state, transport, &create, NOW);
        let second = invoke_corr(&mut state, transport, &create, NOW, "c2");
        assert_eq!(status(&first), 200);
        assert_eq!(status(&second), 200);
        assert_eq!(first["data"]["schedule"], second["data"]["schedule"]);
        assert_eq!(state.schedules.len(), 1);
    });
}

#[test]
fn schedule_create_conflicting_intent_returns_the_retained_schedule() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        let create = schedule_create("s-conflict", "*/5 * * * *", "first");
        let first = invoke(&mut state, transport, &create, NOW);
        let conflicting = schedule_create("s-conflict", "0 * * * *", "second");
        let retry = invoke_corr(&mut state, transport, &conflicting, NOW, "c2");
        assert_eq!(status(&retry), 200);
        assert_eq!(retry["data"]["schedule"], first["data"]["schedule"]);
        assert_eq!(retry["data"]["schedule"]["cron"], "*/5 * * * *");
        assert_eq!(retry["data"]["schedule"]["promiseParam"]["data"], "first");
        assert_eq!(state.schedules["s-conflict"].cron, "*/5 * * * *");
    });
}

#[test]
fn schedule_delete_is_terminal_absence_without_a_tombstone() {
    for_each_transport(|transport| {
        let mut state = OriginState::new(ORIGIN);
        invoke(
            &mut state,
            transport,
            &schedule_create("s-delete", "*/5 * * * *", "first"),
            NOW,
        );
        let delete = Mutation::ScheduleDelete {
            id: "s-delete".to_owned(),
        };
        assert_eq!(status(&invoke(&mut state, transport, &delete, NOW)), 200);
        assert_eq!(
            status(&invoke_corr(&mut state, transport, &delete, NOW, "c2")),
            404
        );
        assert_eq!(
            status(&get_schedule(&mut state, transport, "s-delete", NOW)),
            404
        );
        assert_eq!(
            status(&get_schedule(&mut state, transport, "never", NOW)),
            404
        );
    });
}

// ---- Broker-internal timeout messages ----

fn dispatch_internal(state: &mut OriginState, kind: &str, data: Json, now: i64) {
    let req = RawRequest {
        kind: kind.to_owned(),
        head: head("internal"),
        data: raw(data),
    };
    assert!(dispatch(state, &req, None, None, now, false).is_none());
}

#[test]
fn promise_timeout_redelivery_is_guarded_by_identity_and_deadline() {
    let mut state = OriginState::new(ORIGIN);
    let create = Mutation::PromiseCreate {
        id: "p-timeout".to_owned(),
        timeout_at: NOW + 100,
        param: Value::default(),
        tags: HashMap::new(),
    };
    invoke(&mut state, Transport::Nats, &create, NOW);
    let stale = json!({"id": "p-timeout", "timeoutAt": NOW + 99});
    dispatch_internal(&mut state, "promise.timeout", stale, NOW + 50);
    assert_eq!(state.promises["p-timeout"].state, "pending");

    let due = json!({"id": "p-timeout", "timeoutAt": NOW + 100});
    dispatch_internal(&mut state, "promise.timeout", due.clone(), NOW + 100);
    assert_eq!(state.promises["p-timeout"].state, "rejected_timedout");
    dispatch_internal(&mut state, "promise.timeout", due, NOW + 100);
    assert_eq!(state.promises["p-timeout"].state, "rejected_timedout");
}

#[test]
fn task_timeout_redelivery_is_guarded_by_state_version_and_deadline() {
    let mut state = OriginState::new(ORIGIN);
    invoke(
        &mut state,
        Transport::Nats,
        &task_create("t-timeout", "worker-1", 1_000),
        NOW,
    );
    let timeout_at = state.tasks["t-timeout"].timeout_at.unwrap();
    let stale = json!({
        "id": "t-timeout",
        "version": 0,
        "type": TASK_TIMEOUT_TYPE_LEASE,
        "timeoutAt": timeout_at,
    });
    dispatch_internal(&mut state, "task.timeout", stale, NOW + 1_000);
    assert_eq!(state.tasks["t-timeout"].state, "acquired");

    let due = json!({
        "id": "t-timeout",
        "version": 1,
        "type": TASK_TIMEOUT_TYPE_LEASE,
        "timeoutAt": timeout_at,
    });
    dispatch_internal(&mut state, "task.timeout", due.clone(), NOW + 1_000);
    assert_eq!(state.tasks["t-timeout"].state, "pending");
    dispatch_internal(&mut state, "task.timeout", due, NOW + 1_000);
    assert_eq!(state.tasks["t-timeout"].state, "pending");
}

#[test]
fn schedule_timeout_redelivery_advances_once_and_rejects_a_stale_token() {
    let mut state = OriginState::new(ORIGIN);
    let create = schedule_create("s-timeout", "* * * * *", "first");
    invoke(&mut state, Transport::Nats, &create, 0);
    let token = state.schedules["s-timeout"].token.clone();
    let next_run_at = state.schedules["s-timeout"].next_run_at;
    assert_eq!(next_run_at, 60_000);

    let stale = json!({"id": "s-timeout", "token": "stale"});
    dispatch_internal(&mut state, "schedule.timeout", stale, next_run_at);
    assert_eq!(state.schedules["s-timeout"].next_run_at, next_run_at);

    let fire = json!({"id": "s-timeout", "token": token});
    dispatch_internal(&mut state, "schedule.timeout", fire.clone(), next_run_at);
    assert_eq!(state.schedules["s-timeout"].last_run_at, Some(60_000));
    assert_eq!(state.schedules["s-timeout"].next_run_at, 120_000);
    let messages = state.messages.len();
    dispatch_internal(&mut state, "schedule.timeout", fire, next_run_at);
    assert_eq!(state.schedules["s-timeout"].next_run_at, 120_000);
    assert_eq!(state.messages.len(), messages);
}

// ---- Reply loss after commit ----

#[derive(Default)]
struct MemIo {
    store: Mutex<HashMap<String, (OriginState, u64)>>,
}

impl PipelineIo for MemIo {
    async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
        if cache.contains_key(origin) {
            return Ok(());
        }
        let store = self.store.lock().unwrap();
        let entry = match store.get(origin) {
            Some((state, revision)) => CacheEntry {
                state: state.clone(),
                revision: *revision,
            },
            None => CacheEntry {
                state: OriginState::new(origin),
                revision: 0,
            },
        };
        cache.insert(origin.to_owned(), entry);
        Ok(())
    }

    async fn save(
        &self,
        cache: &mut Cache,
        origin: &str,
        state: &OriginState,
        revision: u64,
    ) -> Result<u64, StoreError> {
        let mut store = self.store.lock().unwrap();
        let current = store.get(origin).map(|(_, rev)| *rev).unwrap_or(0);
        if current != revision {
            return Err(StoreError::CasConflict);
        }
        let next = revision + 1;
        store.insert(origin.to_owned(), (state.clone(), next));
        cache.insert(
            origin.to_owned(),
            CacheEntry {
                state: state.clone(),
                revision: next,
            },
        );
        Ok(next)
    }

    async fn publish_messages(&self, _msgs: &[OutgoingMessage]) -> anyhow::Result<()> {
        Ok(())
    }

    async fn publish_timeouts(&self, _timeouts: &[OutgoingTimeout]) -> anyhow::Result<()> {
        Ok(())
    }
}

async fn pipeline_request(
    io: &MemIo,
    cache: &mut Cache,
    transport: Transport,
    mutation: &Mutation,
    now: i64,
    corr: &str,
) -> Json {
    let req = match transport {
        Transport::Nats => mutation.nats_request(corr),
        Transport::Connect => mutation.connect_request(corr),
    };
    let clock = durable_nats::clock::ServerClock::process();
    let recovery = durable_nats::recovery::OutboxRecovery::process();
    let opts = ExecuteOptions {
        now,
        headers: None,
        debug: false,
        publish_outbox: true,
        server_url: "",
        retry_ttl: TASK_RETRY_TTL,
        clock: &clock,
        recovery: &recovery,
    };
    let response = execute_request_with_io(io, None, cache, ORIGIN, &req, opts)
        .await
        .expect("pipeline request");
    match response {
        Some(bytes) => serde_json::from_slice(&bytes).unwrap(),
        None => Json::Null,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_reply_create_retries_observe_the_committed_record() {
    for transport in [Transport::Nats, Transport::Connect] {
        let io = MemIo::default();
        let mut cache = Cache::new();
        let create = promise_create("lost-create", "committed");
        let lost = pipeline_request(&io, &mut cache, transport, &create, NOW, "lost-1").await;
        assert_eq!(status(&lost), 200);
        let retry = pipeline_request(&io, &mut cache, transport, &create, NOW, "retry-2").await;
        assert_eq!(status(&retry), 200);
        assert_eq!(retry["data"]["promise"], lost["data"]["promise"]);

        let conflicting = Mutation::PromiseCreate {
            id: "lost-create".to_owned(),
            timeout_at: FUTURE,
            param: value("other"),
            tags: HashMap::new(),
        };
        let conflict =
            pipeline_request(&io, &mut cache, transport, &conflicting, NOW, "retry-3").await;
        assert_eq!(status(&conflict), 200);
        assert_eq!(conflict["data"]["promise"], lost["data"]["promise"]);
        assert_eq!(conflict["data"]["promise"]["param"]["data"], "committed");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_reply_settle_retries_observe_the_committed_outcome() {
    for transport in [Transport::Nats, Transport::Connect] {
        let io = MemIo::default();
        let mut cache = Cache::new();
        pipeline_request(
            &io,
            &mut cache,
            transport,
            &promise_create("lost-settle", "arg"),
            NOW,
            "setup",
        )
        .await;
        let settle = Mutation::PromiseSettle {
            id: "lost-settle".to_owned(),
            state: "resolved".to_owned(),
            value: value("done"),
        };
        let lost = pipeline_request(&io, &mut cache, transport, &settle, NOW, "lost-1").await;
        assert_eq!(status(&lost), 200);
        let retry = pipeline_request(&io, &mut cache, transport, &settle, NOW, "retry-2").await;
        assert_eq!(status(&retry), 200);
        assert_eq!(retry["data"]["promise"], lost["data"]["promise"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_reply_acquire_is_fenced_and_task_read_recovers_the_owner() {
    for transport in [Transport::Nats, Transport::Connect] {
        let io = MemIo::default();
        let mut cache = Cache::new();
        pipeline_request(
            &io,
            &mut cache,
            transport,
            &targeted_create("lost-acquire"),
            NOW,
            "setup",
        )
        .await;
        let acquire = Mutation::TaskAcquire {
            id: "lost-acquire".to_owned(),
            version: 0,
            pid: "worker-1".to_owned(),
            ttl: 5_000,
        };
        let lost = pipeline_request(&io, &mut cache, transport, &acquire, NOW, "lost-1").await;
        assert_eq!(status(&lost), 200);
        let retry = pipeline_request(&io, &mut cache, transport, &acquire, NOW, "retry-2").await;
        assert_eq!(status(&retry), 409);
        let read = pipeline_request(
            &io,
            &mut cache,
            transport,
            &Mutation::TaskGet {
                id: "lost-acquire".to_owned(),
            },
            NOW,
            "read",
        )
        .await;
        assert_eq!(read["data"]["task"]["state"], "acquired");
        assert_eq!(read["data"]["task"]["version"], 1);
        assert_eq!(read["data"]["task"]["pid"], "worker-1");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_reply_fulfill_is_fenced_and_promise_read_recovers_the_result() {
    for transport in [Transport::Nats, Transport::Connect] {
        let io = MemIo::default();
        let mut cache = Cache::new();
        pipeline_request(
            &io,
            &mut cache,
            transport,
            &task_create("lost-fulfill", "worker-1", 5_000),
            NOW,
            "setup",
        )
        .await;
        let fulfill = Mutation::TaskFulfill {
            id: "lost-fulfill".to_owned(),
            version: 1,
            state: "resolved".to_owned(),
            value: value("done"),
        };
        let lost = pipeline_request(&io, &mut cache, transport, &fulfill, NOW, "lost-1").await;
        assert_eq!(status(&lost), 200);
        let retry = pipeline_request(&io, &mut cache, transport, &fulfill, NOW, "retry-2").await;
        assert_eq!(status(&retry), 409);
        let read = pipeline_request(
            &io,
            &mut cache,
            transport,
            &Mutation::PromiseGet {
                id: "lost-fulfill".to_owned(),
            },
            NOW,
            "read",
        )
        .await;
        assert_eq!(read["data"]["promise"]["state"], "resolved");
        assert_eq!(read["data"]["promise"]["value"]["data"], "done");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_reply_schedule_create_and_delete_are_reconcilable() {
    for transport in [Transport::Nats, Transport::Connect] {
        let io = MemIo::default();
        let mut cache = Cache::new();
        let create = schedule_create("lost-schedule", "*/5 * * * *", "first");
        let lost = pipeline_request(&io, &mut cache, transport, &create, NOW, "lost-1").await;
        assert_eq!(status(&lost), 200);
        let retry = pipeline_request(&io, &mut cache, transport, &create, NOW, "retry-2").await;
        assert_eq!(status(&retry), 200);
        assert_eq!(retry["data"]["schedule"], lost["data"]["schedule"]);

        let delete = Mutation::ScheduleDelete {
            id: "lost-schedule".to_owned(),
        };
        let lost_delete =
            pipeline_request(&io, &mut cache, transport, &delete, NOW, "lost-3").await;
        assert_eq!(status(&lost_delete), 200);
        let retry_delete =
            pipeline_request(&io, &mut cache, transport, &delete, NOW, "retry-4").await;
        assert_eq!(status(&retry_delete), 404);
        let read = pipeline_request(
            &io,
            &mut cache,
            transport,
            &Mutation::ScheduleGet {
                id: "lost-schedule".to_owned(),
            },
            NOW,
            "read",
        )
        .await;
        assert_eq!(status(&read), 404);
    }
}
