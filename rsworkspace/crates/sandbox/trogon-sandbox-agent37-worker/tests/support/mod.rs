//! Shared fixtures: a stateful fake of the Agent37 instances API and request builders.

#![allow(dead_code)]

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};
use trogon_sandbox_agent37_worker::{
    Agent37Api, Agent37ApiKey, Agent37Config, Agent37ConfigParts, Agent37Endpoint, Agent37Provider, Agent37Template,
};
use trogon_sandbox_contract::{ProviderCleanupRequest, ProviderDispatchPayload};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate, matchers::any};

pub type TestResult = Result<(), Box<dyn std::error::Error>>;
pub type Boxed<T> = Result<T, Box<dyn std::error::Error>>;

pub const TEMPLATE: &str = "agent37-base";
pub const KEY: &str = "sk_live_test";
pub const READ_CHUNK: usize = 192 * 1024;

/// One request the fake received.
#[derive(Clone, Debug)]
pub struct Call {
    pub method: String,
    pub path: String,
    pub body: Value,
}

/// What a captured command reports.
#[derive(Clone)]
pub struct Capture {
    pub stdout: String,
    pub stderr: String,
    pub status: i32,
    pub timed_out: bool,
    pub truncated: bool,
}

impl Default for Capture {
    fn default() -> Self {
        Self {
            stdout: "hi\n".to_owned(),
            stderr: String::new(),
            status: 0,
            timed_out: false,
            truncated: false,
        }
    }
}

/// The fake's data and the failures it can be told to produce.
pub struct State {
    pub instances: Vec<Value>,
    pub calls: Vec<Call>,
    pub created: usize,
    pub echo_metadata: bool,
    pub public_scheme: &'static str,
    pub boot_status: String,
    pub create_status: Option<u16>,
    pub create_response_lost: bool,
    pub list_fails: bool,
    pub delete_failures: usize,
    pub capture: Capture,
    pub omit_trailer: bool,
    pub capture_exit_code: i32,
    pub exec_exit: Vec<(String, i32)>,
    pub read_data: Vec<u8>,
    pub read_exit_code: i32,
    pub sleep_errors: Vec<(u16, &'static str)>,
    pub start_errors: Vec<(u16, &'static str)>,
    pub start_reports_starting: bool,
    pub exec_suspended: bool,
    pub balance_usd: f64,
    pub past_due: bool,
    pub billing_fails: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            instances: Vec::new(),
            calls: Vec::new(),
            created: 0,
            echo_metadata: true,
            public_scheme: "https",
            boot_status: "running".to_owned(),
            create_status: None,
            create_response_lost: false,
            list_fails: false,
            delete_failures: 0,
            capture: Capture::default(),
            omit_trailer: false,
            capture_exit_code: 0,
            exec_exit: Vec::new(),
            read_data: Vec::new(),
            read_exit_code: 0,
            sleep_errors: Vec::new(),
            start_errors: Vec::new(),
            start_reports_starting: false,
            exec_suspended: false,
            balance_usd: 0.0,
            past_due: false,
            billing_fails: false,
        }
    }
}

struct Fake(Arc<Mutex<State>>);

fn reply(value: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(value)
}

fn failure(code: u16, error: &str) -> ResponseTemplate {
    ResponseTemplate::new(code).set_body_json(json!({"error": {"code": error, "message": "secret detail"}}))
}

fn guard(state: &Arc<Mutex<State>>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn find<'a>(items: &'a mut [Value], id: &str) -> Option<&'a mut Value> {
    items.iter_mut().find(|item| item["id"] == id)
}

fn quoted_after(command: &str, marker: &str) -> Option<String> {
    let start = command.find(marker)? + marker.len();
    let rest = &command[start..];
    Some(rest[..rest.find('\'')?].to_owned())
}

fn exec_reply(state: &State, command: &str) -> ResponseTemplate {
    if let Some((_, code)) = state
        .exec_exit
        .iter()
        .find(|(needle, _)| command.contains(needle.as_str()))
    {
        return reply(json!({"exit_code": code, "stdout": "", "stderr": "", "truncated": false}));
    }
    if command.contains("'sandbox-capture' '") {
        let token = quoted_after(command, "'sandbox-capture' '").unwrap_or_default();
        let capture = &state.capture;
        let trailer = if state.omit_trailer {
            String::new()
        } else {
            format!("\n{token}:{}:{}\n", capture.status, u8::from(capture.timed_out))
        };
        return reply(json!({
            "exit_code": state.capture_exit_code,
            "stdout": capture.stdout,
            "stderr": format!("{}{trailer}", capture.stderr),
            "truncated": capture.truncated,
        }));
    }
    if command.contains("dd if=") {
        if state.read_exit_code != 0 {
            return reply(json!({"exit_code": state.read_exit_code, "stdout": "", "stderr": "", "truncated": false}));
        }
        let skip: usize = command
            .rsplit('\'')
            .nth(1)
            .and_then(|digits| digits.parse().ok())
            .unwrap_or(0);
        let start = (skip * READ_CHUNK).min(state.read_data.len());
        let end = (start + READ_CHUNK).min(state.read_data.len());
        let encoded = base64::engine::general_purpose::STANDARD.encode(&state.read_data[start..end]);
        return reply(json!({"exit_code": 0, "stdout": encoded, "stderr": "", "truncated": false}));
    }
    if command.contains("mktemp --") {
        return reply(
            json!({"exit_code": 0, "stdout": "/work/file.trogon.abc123\n", "stderr": "", "truncated": false}),
        );
    }
    reply(json!({"exit_code": 0, "stdout": "", "stderr": "", "truncated": false}))
}

fn instance_json(state: &State, id: &str, body: &Value) -> Value {
    let ports: Vec<Value> = body["public_ports"]
        .as_array()
        .map(|ports| {
            ports
                .iter()
                .map(|port| {
                    let number = port["port"].as_u64().unwrap_or(0);
                    json!({"port": number, "url": format!("{}://{id}-{number}.example.test", state.public_scheme)})
                })
                .collect()
        })
        .unwrap_or_default();
    let mut instance = json!({
        "id": id,
        "status": state.boot_status,
        "mount_path": "/mnt/data",
        "public_ports": ports,
        "request": body,
    });
    if state.echo_metadata {
        instance["metadata"] = body["metadata"].clone();
    }
    instance
}

impl Respond for Fake {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let authorized = request
            .headers
            .get("authorization")
            .is_some_and(|value| value.as_bytes() == format!("Bearer {KEY}").as_bytes());
        if !authorized {
            return failure(401, "unauthorized");
        }
        let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        let path = request.url.path().to_owned();
        let method = request.method.to_string();
        let mut state = guard(&self.0);
        state.calls.push(Call {
            method: method.clone(),
            path: path.clone(),
            body: body.clone(),
        });
        let segments: Vec<&str> = path.split('/').collect();
        match (method.as_str(), segments.as_slice()) {
            ("GET", ["", "v1", "billing"]) => {
                if state.billing_fails {
                    return failure(503, "unavailable");
                }
                reply(json!({"balance_usd": state.balance_usd, "past_due": state.past_due}))
            }
            ("GET", ["", "v1", "instances"]) => {
                if state.list_fails {
                    return failure(503, "unavailable");
                }
                reply(json!({"data": state.instances.clone()}))
            }
            ("POST", ["", "v1", "instances"]) => {
                if let Some(code) = state.create_status {
                    return failure(
                        code,
                        if code == 402 {
                            "insufficient_balance"
                        } else {
                            "quota_exceeded"
                        },
                    );
                }
                state.created += 1;
                let id = format!("inst{}", state.created);
                let instance = instance_json(&state, &id, &body);
                state.instances.push(instance.clone());
                if state.create_response_lost {
                    return failure(500, "internal");
                }
                reply(instance)
            }
            ("GET", ["", "v1", "instances", id]) => match find(&mut state.instances, id) {
                Some(instance) => reply(instance.clone()),
                None => failure(404, "not_found"),
            },
            ("DELETE", ["", "v1", "instances", id]) => {
                if state.delete_failures > 0 {
                    state.delete_failures -= 1;
                    return failure(503, "unavailable");
                }
                let present = state.instances.iter().any(|instance| instance["id"] == *id);
                state.instances.retain(|instance| instance["id"] != *id);
                if present {
                    reply(json!({"deleted": true}))
                } else {
                    failure(404, "not_found")
                }
            }
            ("POST", ["", "v1", "instances", id, "sleep"]) => {
                if let Some((code, error)) = state.sleep_errors.pop() {
                    if error == "memory_not_saved"
                        && let Some(instance) = find(&mut state.instances, id)
                    {
                        instance["status"] = json!("sleeping");
                        instance["status_reason"] = json!({"code": "memory_not_saved", "message": "no memory"});
                    }
                    return failure(code, error);
                }
                if let Some(instance) = find(&mut state.instances, id) {
                    instance["status"] = json!("sleeping");
                }
                reply(json!({"status": "sleeping"}))
            }
            ("POST", ["", "v1", "instances", id, "start"]) => {
                if let Some((code, error)) = state.start_errors.pop() {
                    return failure(code, error);
                }
                let starting = state.start_reports_starting;
                if let Some(instance) = find(&mut state.instances, id) {
                    instance["status"] = json!("running");
                }
                reply(json!({"status": if starting { "starting" } else { "running" }}))
            }
            ("POST", ["", "v1", "instances", id, "exec"]) => {
                if !state.instances.iter().any(|instance| instance["id"] == *id) {
                    return failure(404, "not_found");
                }
                if state.exec_suspended {
                    return ResponseTemplate::new(402).set_body_json(json!({"error": "instance_suspended"}));
                }
                let command = body["command"].as_str().unwrap_or_default().to_owned();
                exec_reply(&state, &command)
            }
            _ => failure(404, "not_found"),
        }
    }
}

/// A running fake of the instances API.
pub struct Agent37 {
    server: MockServer,
    state: Arc<Mutex<State>>,
}

impl Agent37 {
    pub async fn start() -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(Fake(state.clone()))
            .mount(&server)
            .await;
        Self { server, state }
    }

    pub fn url(&self) -> String {
        self.server.uri()
    }

    pub fn with<R>(&self, change: impl FnOnce(&mut State) -> R) -> R {
        change(&mut guard(&self.state))
    }

    pub fn calls(&self) -> Vec<Call> {
        self.with(|state| state.calls.clone())
    }

    /// How many requests used `method` on a path ending in `suffix`.
    pub fn count(&self, method: &str, suffix: &str) -> usize {
        self.with(|state| {
            state
                .calls
                .iter()
                .filter(|call| call.method == method && call.path.ends_with(suffix))
                .count()
        })
    }

    pub fn instances(&self) -> Vec<Value> {
        self.with(|state| state.instances.clone())
    }

    /// The commands sent to the exec endpoint, oldest first.
    pub fn commands(&self) -> Vec<String> {
        self.with(|state| {
            state
                .calls
                .iter()
                .filter(|call| call.path.ends_with("/exec"))
                .filter_map(|call| call.body["command"].as_str().map(str::to_owned))
                .collect()
        })
    }

    pub fn api(&self) -> Boxed<Agent37Api> {
        Ok(Agent37Api::new(
            Agent37Endpoint::parse(&self.url())?,
            Agent37ApiKey::new(KEY)?,
        )?)
    }
}

/// The settings every test starts from.
pub fn parts(dir: &Path) -> Boxed<Agent37ConfigParts> {
    Ok(Agent37ConfigParts {
        template: Agent37Template::new(TEMPLATE)?,
        state_dir: dir.join("state"),
        boot_timeout: Duration::from_secs(2),
        max_leases: 2,
    })
}

/// A fake, a state directory and a provider talking to the one through the other.
pub struct Env {
    pub fake: Agent37,
    pub dir: tempfile::TempDir,
    pub provider: Arc<Agent37Provider>,
}

impl Env {
    pub async fn start() -> Boxed<Self> {
        let fake = Agent37::start().await;
        let dir = tempfile::tempdir()?;
        let provider = Arc::new(Agent37Provider::new(
            fake.api()?,
            Agent37Config::new(parts(dir.path())?)?,
        )?);
        Ok(Self { fake, dir, provider })
    }

    /// A second provider over the same fake and state directory, as after a restart.
    pub fn restarted(self) -> Boxed<Self> {
        let Self { fake, dir, provider } = self;
        drop(provider);
        let provider = Arc::new(Agent37Provider::new(
            fake.api()?,
            Agent37Config::new(parts(dir.path())?)?,
        )?);
        Ok(Self { fake, dir, provider })
    }
}

pub fn request_json() -> Value {
    json!({
        "tenant": "test",
        "provider_pref": ["agent37"],
        "spec": {
            "image": {
                "kind": "registry",
                "reference": {"registry": "", "repository": TEMPLATE},
            },
            "workspace": {"empty": {}},
            "cpu_seconds": 10,
            "memory_mib": 512,
            "env": {},
        },
        "ttl_seconds": 60,
        "idempotency_key": "test",
        "persistent": false,
    })
}

pub fn request() -> Boxed<trogon_sandbox_contract::LeaseRequest> {
    Ok(serde_json::from_value(request_json())?)
}

/// A request changed through `change` before it is parsed.
pub fn request_with(change: impl FnOnce(&mut Value)) -> Boxed<trogon_sandbox_contract::LeaseRequest> {
    let mut wire = request_json();
    change(&mut wire);
    Ok(serde_json::from_value(wire)?)
}

pub fn target_json(env: &Env, attempt: &str) -> Value {
    json!({"worker_id": env.provider.dispatch_ledger().worker_id().as_str(), "attempt_id": attempt})
}

pub fn dispatch_payload(
    env: &Env,
    lease: &str,
    attempt: Option<&str>,
    request: Value,
) -> Boxed<ProviderDispatchPayload> {
    let mut wire = json!({"lease_id": lease, "request": request, "resolved_drives": []});
    if let Some(attempt) = attempt {
        wire["target"] = target_json(env, attempt);
    }
    Ok(serde_json::from_value(wire)?)
}

pub fn cleanup_request(env: &Env, lease: &str, attempt: &str, intent: &str) -> Boxed<ProviderCleanupRequest> {
    Ok(serde_json::from_value(json!({
        "identity": {"lease_id": lease, "provider": "agent37", "target": target_json(env, attempt)},
        "intent": intent,
    }))?)
}
