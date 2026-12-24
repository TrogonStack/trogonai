//! Shared fixtures: a stateful fake of the InstaBox machines API and request builders.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Value, json};
use trogon_sandbox_contract::{ProviderCleanupRequest, ProviderDispatchPayload};
use trogon_sandbox_instabox_worker::{
    InstaboxApi, InstaboxApiKey, InstaboxConfig, InstaboxConfigParts, InstaboxEndpoint, InstaboxProvider,
    InstaboxTemplate,
};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate, matchers::any};

pub type TestResult = Result<(), Box<dyn std::error::Error>>;
pub type Boxed<T> = Result<T, Box<dyn std::error::Error>>;

pub const TEMPLATE: &str = "agent-browser";
pub const KEY: &str = "ibk_0123456789012345678901234567890123456789012345678901";
pub const CREATED_AT: &str = "2026-01-01T00:00:00Z";

/// One request the fake received.
#[derive(Clone, Debug)]
pub struct Call {
    pub method: String,
    pub path: String,
    pub body: Value,
    pub idempotency_key: Option<String>,
    pub metadata_filters: Vec<String>,
}

/// What the exec endpoint reports.
#[derive(Clone)]
pub struct Capture {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub timed_out: bool,
    pub truncated: bool,
}

impl Default for Capture {
    fn default() -> Self {
        Self {
            stdout: "hi\n".to_owned(),
            stderr: String::new(),
            exit_code: 0,
            timed_out: false,
            truncated: false,
        }
    }
}

#[derive(Clone)]
struct Recorded {
    method: String,
    path: String,
    body: Value,
    status: u16,
    response: Value,
}

/// The fake's data and the failures it can be told to produce.
pub struct State {
    pub machines: Vec<Value>,
    pub operations: Vec<Value>,
    pub ports: BTreeMap<String, Vec<Value>>,
    pub files: BTreeMap<String, Vec<u8>>,
    pub calls: Vec<Call>,
    pub created: usize,
    pub echo_metadata: bool,
    pub public_scheme: &'static str,
    pub omit_machines_from_list: bool,
    pub create_status: Option<u16>,
    pub defer_created_machine: bool,
    pub deferred_machine: Option<Value>,
    pub fail_create_operation: bool,
    pub delete_status: Option<u16>,
    pub fail_delete_operation: bool,
    pub suspend_status: Option<u16>,
    pub resume_status: Option<u16>,
    pub resume_processes_preserved: Option<bool>,
    pub edge_operation_pending: bool,
    pub file_status: Option<u16>,
    pub capture: Capture,
    idempotency: BTreeMap<String, Recorded>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            machines: Vec::new(),
            operations: Vec::new(),
            ports: BTreeMap::new(),
            files: BTreeMap::new(),
            calls: Vec::new(),
            created: 0,
            echo_metadata: true,
            public_scheme: "https",
            omit_machines_from_list: false,
            create_status: None,
            defer_created_machine: false,
            deferred_machine: None,
            fail_create_operation: false,
            delete_status: None,
            fail_delete_operation: false,
            suspend_status: None,
            resume_status: None,
            resume_processes_preserved: Some(true),
            edge_operation_pending: false,
            file_status: None,
            capture: Capture::default(),
            idempotency: BTreeMap::new(),
        }
    }
}

struct Fake(Arc<Mutex<State>>);

fn reply(value: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(value)
}

fn json_reply(status: u16, value: Value) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(value)
}

fn failure(code: u16, error: &str) -> ResponseTemplate {
    json_reply(
        code,
        json!({"error": {"code": error, "message": "sensitive upstream detail"}}),
    )
}

fn guard(state: &Arc<Mutex<State>>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn find<'a>(items: &'a mut [Value], id: &str) -> Option<&'a mut Value> {
    items.iter_mut().find(|item| item["id"] == id)
}

fn machine_json(state: &State, id: &str, body: &Value) -> Value {
    let metadata = if state.echo_metadata {
        body.get("metadata").cloned().unwrap_or_else(|| json!({}))
    } else {
        json!({})
    };
    json!({
        "id": id,
        "name": body.get("name").and_then(Value::as_str).unwrap_or(id),
        "desiredState": "running",
        "state": "running",
        "revision": 1,
        "operationId": null,
        "template": {"id": TEMPLATE, "version": "1", "digest": "sha256:test"},
        "spec": {"vcpus": 2, "memMiB": 4096, "persistentDiskGiB": 20},
        "storage": {"sizeGiB": 20, "mountPath": "/data", "persistent": true, "synced": true},
        "runtime": {"ready": true},
        "autoSuspendAfterSeconds": null,
        "maxRunMinutes": null,
        "runStartedAt": null,
        "cooldownUntil": null,
        "metadata": metadata,
        "vault": false,
        "guestUser": "user",
        "orgId": "org_test",
        "createdAt": CREATED_AT,
        "updatedAt": CREATED_AT,
    })
}

fn operation(state: &mut State, machine_id: &str, kind: &str) -> Value {
    let id = format!("op_{}", state.operations.len() + 1);
    let machine = find(&mut state.machines, machine_id).cloned();
    let mut operation = json!({
        "id": id,
        "machineId": machine_id,
        "type": kind,
        "state": "succeeded",
        "error": null,
        "phase": "done",
        "createdAt": CREATED_AT,
        "updatedAt": CREATED_AT,
    });
    if let Some(machine) = machine {
        operation["machine"] = machine;
    }
    state.operations.push(operation.clone());
    operation
}

fn edge_operation(state: &mut State, id: &str, kind: &str) -> Value {
    let mut initial = operation(state, id, kind);
    if state.edge_operation_pending {
        initial["state"] = json!("queued");
        initial["machine"] = Value::Null;
    }
    initial
}

fn path_segments(path: &str) -> Vec<&str> {
    path.split('/').collect()
}

fn request_path(url: &url::Url) -> String {
    url.path().to_owned()
}

fn query_value(url: &url::Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find_map(|(key, value)| (key == name).then(|| value.into_owned()))
}

fn route(state: &mut State, method: &str, path: &str, body: &Value, metadata_filters: &[String]) -> (u16, Value) {
    let segments = path_segments(path);
    match (method, segments.as_slice()) {
        ("GET", ["", "v1", "machines"]) => {
            let machines = if state.omit_machines_from_list {
                Vec::new()
            } else {
                state
                    .machines
                    .iter()
                    .filter(|machine| {
                        metadata_filters.iter().all(|term| {
                            term.split_once(':')
                                .is_some_and(|(key, value)| machine["metadata"][key] == value)
                        })
                    })
                    .collect::<Vec<_>>()
            };
            (200, json!({"machines": machines, "nextCursor": null}))
        }
        ("POST", ["", "v1", "machines"]) => {
            if let Some(code) = state.create_status {
                return (
                    code,
                    json!({"error": {"code": "quota_exceeded", "message": "create refused"}}),
                );
            }
            state.created += 1;
            let suffix = char::from(b'a' + u8::try_from(state.created - 1).unwrap_or(0) % 26);
            let id = format!("m_aaaaaaaaaaaaaaaaaaaaaaaaa{suffix}");
            let machine = machine_json(state, &id, body);
            if state.defer_created_machine {
                state.deferred_machine = Some(machine);
                return (502, json!({"error": {"code": "unavailable"}}));
            }
            state.machines.push(machine);
            let mut created = operation(state, &id, "create");
            if state.fail_create_operation {
                created["state"] = json!("failed");
                if let Some(operation) = state.operations.last_mut() {
                    *operation = created.clone();
                }
            }
            (202, created)
        }
        ("GET", ["", "v1", "operations", id]) => match find(&mut state.operations, id) {
            Some(operation) => (200, operation.clone()),
            None => (404, json!({"error": {"code": "not_found", "message": "no operation"}})),
        },
        ("GET", ["", "v1", "machines", id]) => match find(&mut state.machines, id) {
            Some(machine) => (200, machine.clone()),
            None => (404, json!({"error": {"code": "not_found", "message": "no machine"}})),
        },
        ("DELETE", ["", "v1", "machines", id]) => {
            if let Some(code) = state.delete_status {
                return (
                    code,
                    json!({"error": {"code": "unavailable", "message": "delete refused"}}),
                );
            }
            if state.fail_delete_operation {
                let mut deleted = operation(state, id, "delete");
                deleted["state"] = json!("failed");
                if let Some(operation) = state.operations.last_mut() {
                    *operation = deleted.clone();
                }
                return (202, deleted);
            }
            state.machines.retain(|machine| machine["id"] != *id);
            state.ports.remove(*id);
            let operation = operation(state, id, "delete");
            (202, operation)
        }
        ("POST", ["", "v1", "machines", id, "suspend"]) => {
            if let Some(code) = state.suspend_status {
                return (
                    code,
                    json!({"error": {"code": "operation_conflict", "message": "busy"}}),
                );
            }
            let Some(machine) = find(&mut state.machines, id) else {
                return (404, json!({"error": {"code": "not_found", "message": "no machine"}}));
            };
            machine["state"] = json!("suspended");
            machine["desiredState"] = json!("suspended");
            machine["runtime"] = json!({"ready": false});
            let operation = edge_operation(state, id, "suspend");
            (202, operation)
        }
        ("POST", ["", "v1", "machines", id, action @ ("resume" | "start")]) => {
            if let Some(code) = state.resume_status {
                return (
                    code,
                    json!({"error": {"code": "operation_conflict", "message": "busy"}}),
                );
            }
            let Some(machine) = find(&mut state.machines, id) else {
                return (404, json!({"error": {"code": "not_found", "message": "no machine"}}));
            };
            machine["state"] = json!("running");
            machine["desiredState"] = json!("running");
            machine["runtime"] = match state.resume_processes_preserved {
                Some(preserved) => json!({"ready": true, "processesPreserved": preserved}),
                None => json!({"ready": true}),
            };
            let operation = edge_operation(state, id, action);
            (202, operation)
        }
        ("POST", ["", "v1", "machines", id, "exec"]) => {
            let Some(machine) = find(&mut state.machines, id) else {
                return (404, json!({"error": {"code": "not_found", "message": "no machine"}}));
            };
            if machine["state"] != "running" {
                return (
                    409,
                    json!({"error": {"code": "machine_not_running", "message": "paused"}}),
                );
            }
            let capture = &state.capture;
            (
                200,
                json!({
                    "stdout": capture.stdout,
                    "stderr": capture.stderr,
                    "exitCode": capture.exit_code,
                    "timedOut": capture.timed_out,
                    "truncated": capture.truncated,
                }),
            )
        }
        ("POST", ["", "v1", "machines", id, "ports"]) => {
            if !state.machines.iter().any(|machine| machine["id"] == *id) {
                return (404, json!({"error": {"code": "not_found", "message": "no machine"}}));
            }
            let port = body["port"].as_u64().unwrap_or(0);
            let access = body.get("access").and_then(Value::as_str).unwrap_or("public");
            let published = json!({
                "id": format!("port_{id}_{port}"),
                "machineId": id,
                "port": port,
                "name": format!("Port {port}"),
                "url": format!("{}://{port}-{id}.example.test", state.public_scheme),
                "access": access,
                "createdAt": CREATED_AT,
            });
            let ports = state.ports.entry((*id).to_owned()).or_default();
            if let Some(existing) = ports.iter_mut().find(|item| item["port"] == port) {
                *existing = published.clone();
            } else {
                ports.push(published.clone());
            }
            (201, published)
        }
        ("GET", ["", "v1", "machines", id, "ports"]) => {
            let ports = state.ports.get(*id).cloned().unwrap_or_default();
            (200, json!({"enabled": true, "ports": ports}))
        }
        ("DELETE", ["", "v1", "machines", id, "ports", port]) => {
            if let Some(ports) = state.ports.get_mut(*id) {
                ports.retain(|item| item["port"].as_u64() != port.parse::<u64>().ok());
            }
            (204, Value::Null)
        }
        _ => (404, json!({"error": {"code": "not_found", "message": "unknown route"}})),
    }
}

impl Respond for Fake {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let bearer = request
            .headers
            .get("authorization")
            .is_some_and(|value| value.as_bytes() == format!("Bearer {KEY}").as_bytes());
        let api_key = request
            .headers
            .get("x-api-key")
            .is_some_and(|value| value.as_bytes() == KEY.as_bytes());
        if !bearer && !api_key {
            return failure(401, "invalid_key");
        }

        let method = request.method.to_string();
        let path = request_path(&request.url);
        let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        let idempotency_key = request
            .headers
            .get("idempotency-key")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let metadata_filters = request
            .url
            .query_pairs()
            .filter(|(key, _)| key == "metadata")
            .map(|(_, term)| term.into_owned())
            .collect::<Vec<_>>();
        let mut state = guard(&self.0);
        state.calls.push(Call {
            method: method.clone(),
            path: path.clone(),
            body: body.clone(),
            idempotency_key: idempotency_key.clone(),
            metadata_filters: metadata_filters.clone(),
        });

        if let Some(key) = &idempotency_key
            && let Some(recorded) = state.idempotency.get(key)
        {
            if recorded.method == method && recorded.path == path && recorded.body == body {
                return json_reply(recorded.status, recorded.response.clone());
            }
            return failure(409, "idempotency_conflict");
        }

        if method == "GET" && path.ends_with("/files/content") {
            let Some(path) = query_value(&request.url, "path") else {
                return failure(400, "bad_request");
            };
            return match state.files.get(&path) {
                Some(bytes) => ResponseTemplate::new(200).set_body_bytes(bytes.clone()),
                None => failure(404, "not_found"),
            };
        }

        if method == "PUT" && path.ends_with("/files") {
            if let Some(code) = state.file_status {
                return failure(code, "write_failed");
            }
            let Some(path) = query_value(&request.url, "path") else {
                return failure(400, "bad_request");
            };
            let created = !state.files.contains_key(&path);
            state.files.insert(path.clone(), request.body.clone());
            let mode = query_value(&request.url, "mode").unwrap_or_else(|| "0644".to_owned());
            return json_reply(
                if created { 201 } else { 200 },
                json!({
                    "path": path,
                    "size": request.body.len(),
                    "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
                    "mode": mode,
                    "created": created,
                }),
            );
        }

        let (status, response) = route(&mut state, &method, &path, &body, &metadata_filters);
        if let Some(key) = idempotency_key {
            state.idempotency.insert(
                key,
                Recorded {
                    method,
                    path,
                    body,
                    status,
                    response: response.clone(),
                },
            );
        }
        json_reply(status, response)
    }
}

/// A running fake of the machines API.
pub struct Instabox {
    server: MockServer,
    state: Arc<Mutex<State>>,
}

impl Instabox {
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

    pub fn machines(&self) -> Vec<Value> {
        self.with(|state| state.machines.clone())
    }

    pub fn idempotency_keys(&self, method: &str, suffix: &str) -> Vec<String> {
        self.with(|state| {
            state
                .calls
                .iter()
                .filter(|call| call.method == method && call.path.ends_with(suffix))
                .filter_map(|call| call.idempotency_key.clone())
                .collect()
        })
    }

    pub fn api(&self) -> Boxed<InstaboxApi> {
        Ok(InstaboxApi::new(
            InstaboxEndpoint::parse(&self.url())?,
            InstaboxApiKey::new(KEY)?,
        )?)
    }
}

/// The settings every test starts from.
pub fn parts(dir: &Path) -> Boxed<InstaboxConfigParts> {
    Ok(InstaboxConfigParts {
        template: InstaboxTemplate::new(TEMPLATE)?,
        state_dir: dir.join("state"),
        boot_timeout: Duration::from_secs(2),
        max_leases: 2,
    })
}

/// A fake, a state directory and a provider talking to the one through the other.
pub struct Env {
    pub fake: Instabox,
    pub dir: tempfile::TempDir,
    pub provider: Arc<InstaboxProvider>,
}

impl Env {
    pub async fn start() -> Boxed<Self> {
        let fake = Instabox::start().await;
        let dir = tempfile::tempdir()?;
        let provider = Arc::new(InstaboxProvider::new(
            fake.api()?,
            InstaboxConfig::new(parts(dir.path())?)?,
        )?);
        Ok(Self { fake, dir, provider })
    }

    /// A second provider over the same fake and state directory, as after a restart.
    pub fn restarted(self) -> Boxed<Self> {
        let Self { fake, dir, provider } = self;
        drop(provider);
        let provider = Arc::new(InstaboxProvider::new(
            fake.api()?,
            InstaboxConfig::new(parts(dir.path())?)?,
        )?);
        Ok(Self { fake, dir, provider })
    }
}

pub fn request_json() -> Value {
    json!({
        "tenant": "test",
        "provider_pref": ["instabox"],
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
        "identity": {"lease_id": lease, "provider": "instabox", "target": target_json(env, attempt)},
        "intent": intent,
    }))?)
}
