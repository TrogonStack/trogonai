use super::model::{Create, Effect, Operation, Reply, Settlement, State};
use super::{Event, Observation, Outcome};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{from_value, json, Value};
use std::ops::RangeInclusive;

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("missing {key}"))
}

fn number(v: &Value, key: &str) -> Result<i64> {
    v[key]
        .as_i64()
        .with_context(|| format!("missing integer {key}"))
}

// ProtoJSON uses strings for 64-bit fields. Never convert payload strings.
fn integers(data: &mut Value) -> Result<()> {
    for key in [
        "timeoutAt",
        "createdAt",
        "settledAt",
        "settlementSeq",
        "attempt",
        "ttl",
        "promiseTimeoutAt",
    ] {
        if let Some(s) = data[key].as_str() {
            data[key] = Value::Number(s.parse()?);
        }
    }
    Ok(())
}

fn create(data: &Value) -> Result<Create> {
    let mut input: Create = from_value(data.clone())?;
    ensure!(
        !input.tags.contains_key("workflow:fn-version"),
        "unmodeled version admission"
    );
    input.timeout_at = input.timeout_at.min(253_402_300_799_999);
    Ok(input)
}

fn settle(data: &Value) -> Result<Settlement> {
    let s: Settlement = from_value(data.clone())?;
    ensure!(
        !matches!(s.state, State::Pending | State::RejectedTimedout),
        "invalid client settlement"
    );
    Ok(s)
}

fn operation(kind: &str, data: &Value, connect: bool) -> Result<Operation> {
    use Operation::*;
    let id = || field(data, "id").map(str::to_owned);
    let awaited = || field(data, "awaited").map(str::to_owned);
    let action = &data["action"];
    Ok(match kind {
        "promise.create" => Create(create(data)?),
        "promise.get" => Get(id()?),
        "promise.settle" => Settle(settle(data)?),
        "promise.register_listener" => Listen {
            awaited: awaited()?,
            address: field(data, "address")?.to_owned(),
        },
        "promise.register_callback" => Callback {
            awaited: awaited()?,
            awaiter: field(data, "awaiter")?.to_owned(),
        },
        "promise.timeout" => PromiseWake {
            id: id()?,
            deadline: number(data, "timeoutAt")?,
        },
        "task.fence" => {
            let f: super::model::Fence = from_value(data.clone())?;
            let kind = if connect {
                match &action["kind"] {
                    k if k == 1 || k == "TASK_FENCE_KIND_PROMISE_CREATE" => "promise.create",
                    k if k == 2 || k == "TASK_FENCE_KIND_PROMISE_SETTLE" => "promise.settle",
                    _ => bail!("unknown Connect fence action"),
                }
            } else {
                field(action, "kind")?
            };
            let child = if connect {
                json!({"id":action["promiseId"],"timeoutAt":action["promiseTimeoutAt"],
                    "param":action.get("promiseParam").cloned().unwrap_or(json!({})),
                    "tags":action.get("promiseTags").cloned().unwrap_or(json!({})),
                    "state":action["promiseState"],"value":action.get("promiseValue").cloned().unwrap_or(json!({}))})
            } else {
                action["data"].clone()
            };
            ensure!(
                child["id"] != f.id,
                "fence action must address another promise"
            );
            match kind {
                "promise.create" => FencedCreate(f, create(&child)?),
                "promise.settle" => FencedSettle(f, settle(&child)?),
                _ => bail!("unknown nested action"),
            }
        }
        "task.create" => {
            let input = if connect {
                create(
                    &json!({"id":action["promiseId"],"timeoutAt":action["promiseTimeoutAt"],
                    "param":action.get("promiseParam").cloned().unwrap_or(json!({})),
                    "tags":action.get("promiseTags").cloned().unwrap_or(json!({}))}),
                )?
            } else {
                ensure!(action["kind"] == "promise.create", "wrong nested action");
                create(&action["data"])?
            };
            Start(input, from_value(data.clone())?)
        }
        "task.get" => TaskGet(id()?),
        "task.acquire" => Acquire(from_value(data.clone())?, from_value(data.clone())?),
        "task.release" => {
            ensure!(data.get("retry").is_none(), "unmodeled retry decision");
            Release(from_value(data.clone())?)
        }
        "task.heartbeat" => Heartbeat {
            pid: field(data, "pid")?.to_owned(),
            tasks: from_value(data["tasks"].clone())?,
        },
        "task.halt" => Halt(id()?),
        "task.continue" => Continue(id()?),
        "task.suspend" => {
            let mut ids = vec![];
            let callbacks = &data[if connect { "callbacks" } else { "actions" }];
            for cb in callbacks.as_array().context("missing callbacks")? {
                let cb = if connect {
                    cb
                } else {
                    ensure!(cb["kind"] == "promise.register_callback", "wrong callback");
                    &cb["data"]
                };
                ensure!(cb["awaiter"] == data["id"], "wrong awaiter");
                ids.push(field(cb, "awaited")?.to_owned());
            }
            Suspend(from_value(data.clone())?, ids)
        }
        "task.fulfill" => {
            let s = if connect {
                settle(&json!({"id":id()?,"state":action["promiseState"],
                    "value":action.get("promiseValue").cloned().unwrap_or(json!({}))}))?
            } else {
                ensure!(action["kind"] == "promise.settle", "wrong nested action");
                settle(&action["data"])?
            };
            Fulfill(from_value(data.clone())?, s)
        }
        "task.timeout" => TaskWake {
            fence: from_value(data.clone())?,
            deadline: number(data, "timeoutAt")?,
            lease: match number(data, "type")? {
                0 => false,
                1 => true,
                _ => bail!("unknown wake type"),
            },
        },
        _ => bail!("unmodeled operation {kind}"),
    })
}

fn proto_defaults(payload: &mut super::model::Payload) {
    if payload.data.as_deref() == Some("") {
        payload.data = None;
    }
    if payload.headers.as_ref().is_some_and(|h| h.is_empty()) {
        payload.headers = None;
    }
}

pub(super) fn project_connect(reply: &mut Reply) {
    if let Some(p) = &mut reply.promise {
        proto_defaults(&mut p.param);
        proto_defaults(&mut p.value);
    }
}

fn reply(status: u16, body: &Value, connect: bool) -> Result<Outcome> {
    let record = |key: &str| -> Result<Option<Value>> {
        let Some(mut value) = body.get(key).cloned() else {
            return Ok(None);
        };
        if connect {
            integers(&mut value)?;
            if matches!(key, "promise" | "actionPromise") {
                for field in ["createdAt", "timeoutAt"] {
                    if value.get(field).is_none() {
                        value[field] = json!(0);
                    }
                }
            }
        } else if key == "task" {
            number(&value, "version")?;
        }
        Ok(Some(value))
    };
    let (action_status, promise) = if connect && body.get("actionStatus").is_some() {
        (
            Some(number(body, "actionStatus")?.try_into()?),
            record("actionPromise")?,
        )
    } else if let Some(action) = body.get("action") {
        (
            Some(number(&action["head"], "status")?.try_into()?),
            action["data"]
                .get("promise")
                .filter(|p| !p.is_null())
                .cloned(),
        )
    } else {
        (None, record("promise")?)
    };
    let mut reply = Reply {
        status,
        action_status,
        promise: promise.map(from_value).transpose()?,
        task: record("task")?.map(from_value).transpose()?,
    };
    if connect {
        project_connect(&mut reply);
    }
    Ok(Outcome::Known {
        reply: Box::new(reply),
        connect,
    })
}

impl Event {
    pub fn nats(
        window: RangeInclusive<u64>,
        now: i64,
        request: &Value,
        response: Option<&Value>,
    ) -> Result<Self> {
        let head = &request["head"];
        let origin = field(head, "workflow:origin")?.to_owned();
        let kind = field(request, "kind")?;
        if kind == "task.fence" {
            if let Some(inner) = request["data"]["action"]["head"]["workflow:origin"].as_str() {
                ensure!(inner.is_empty() || inner == origin, "cross-origin fence");
            }
        }
        let op = operation(kind, &request["data"], false)?;
        let outcome = if let Some(response) = response {
            ensure!(
                response["kind"] == kind
                    && field(&response["head"], "corrId")? == field(head, "corrId")?,
                "unmatched NATS reply"
            );
            reply(
                number(&response["head"], "status")?.try_into()?,
                &response["data"],
                false,
            )?
        } else if matches!(
            op,
            Operation::TaskWake { .. } | Operation::PromiseWake { .. }
        ) {
            Outcome::Silent
        } else {
            Outcome::Lost
        };
        Ok(Self {
            window,
            origin,
            observation: Observation::Call { now, op, outcome },
        })
    }

    pub fn connect(
        window: RangeInclusive<u64>,
        now: i64,
        method: &str,
        request: &Value,
        response: Option<(u16, &Value)>,
    ) -> Result<Self> {
        let origin = field(request, "origin")?.to_owned();
        let kind = match method {
            "PromiseService/Create" => "promise.create",
            "PromiseService/Get" => "promise.get",
            "PromiseService/Settle" => "promise.settle",
            "PromiseService/RegisterListener" => "promise.register_listener",
            "PromiseService/RegisterCallback" => "promise.register_callback",
            "TaskService/Create" => "task.create",
            "TaskService/Get" => "task.get",
            "TaskService/Acquire" => "task.acquire",
            "TaskService/Release" => "task.release",
            "TaskService/Heartbeat" => "task.heartbeat",
            "TaskService/Suspend" => "task.suspend",
            "TaskService/Halt" => "task.halt",
            "TaskService/Continue" => "task.continue",
            "TaskService/Fence" => "task.fence",
            "TaskService/Fulfill" => "task.fulfill",
            _ => bail!("unmodeled Connect method {method}"),
        };
        let mut data = request.clone();
        integers(&mut data)?;
        if let Some(action) = data.get_mut("action") {
            integers(action)?;
        }
        let mut op = operation(kind, &data, true)?;
        match &mut op {
            Operation::Create(c) | Operation::Start(c, _) | Operation::FencedCreate(_, c) => {
                proto_defaults(&mut c.param)
            }
            Operation::Settle(s) | Operation::Fulfill(_, s) | Operation::FencedSettle(_, s) => {
                proto_defaults(&mut s.value)
            }
            _ => (),
        }
        let outcome = if let Some((http, body)) = response {
            let status = match http {
                200 if method.ends_with("/Get") && body.get("status").is_none() => 200,
                200 => {
                    let code = number(body, "status")?;
                    ensure!(
                        matches!(code, 200 | 300),
                        "unexpected Connect success status"
                    );
                    code as u16
                }
                400 if body["code"] == "invalid_argument" => 400,
                400 if body["code"] == "failed_precondition" => 422,
                404 if body["code"] == "not_found" => 404,
                409 if body["code"] == "already_exists" => 409,
                _ => bail!("unsupported Connect response {http}"),
            };
            reply(status, body, true)?
        } else {
            Outcome::Lost
        };
        Ok(Self {
            window,
            origin,
            observation: Observation::Call { now, op, outcome },
        })
    }

    pub fn published(at: u64, origin: &str, address: &str, message: &Value) -> Result<Self> {
        let data = &message["data"];
        let address = address.to_owned();
        let effect = match field(message, "kind")? {
            "execute" => Effect::Execute {
                address,
                id: field(&data["task"], "id")?.to_owned(),
                version: number(&data["task"], "version")?.try_into()?,
            },
            "unblock" => Effect::Unblock {
                address,
                promise: from_value(data["promise"].clone())?,
            },
            kind => bail!("unmodeled effect {kind}"),
        };
        Ok(Self {
            window: at..=at,
            origin: origin.to_owned(),
            observation: Observation::Publication(effect),
        })
    }
}
