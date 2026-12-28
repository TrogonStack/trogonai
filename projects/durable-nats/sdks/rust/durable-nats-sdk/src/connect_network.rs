//! Connect-RPC HTTP transport implementing the `Network` trait.
//!
//! `ConnectNetwork` routes SDK requests over HTTP to the engine's Connect-RPC
//! endpoints while delegating subscribe/new_inbox and all push-based operations
//! (execute, unblock) to a lazily-connected inner `NatsNetwork`.  The upper SDK
//! layers (`Transport`, `PromiseClient`, `Worker`, …) are unchanged.
//!
//! ## URL convention
//!
//!   POST {http_url}/durable_nats.v1.{Service}/{Method}
//!
//! ## Proto3 JSON normalization
//!
//! The Connect-RPC server serializes proto3 `Value` as `{headers:{},data:""}` even
//! when both fields are empty.  The SDK's `Value` type treats empty data/headers as
//! `None`, so we strip them during response reconstruction.

use std::collections::HashMap;
use std::pin::Pin;
use std::time::Duration;

use durable_nats_tracing::{client, inject, operation};
use futures::Stream;
use serde_json::Value as Json;
use tokio::sync::Mutex;

use crate::error::{
    malformed_reply, payload_too_large_from_http_body, ClientError, PayloadLimitKind, Result,
};
use crate::network::{NatsNetwork, Network, NetworkConnectionState};
use crate::wire::VERSION;

/// Default encoded HTTP request-body ceiling, matching the engine's
/// Connect library limit.
pub const DEFAULT_CONNECT_BODY_LIMIT: usize = 4 * 1024 * 1024;

// ─── ConnectNetwork ───────────────────────────────────────────────────────────

/// HTTP-based `Network` implementation that speaks Connect-RPC JSON.
///
/// Request kinds that map to a known service method are POSTed to the engine's
/// HTTP listener.  `debug.*` and any unrecognised kind fall through to the
/// wrapped `NatsNetwork`, which is connected lazily on first use.  A failed
/// connect attempt is not cached; the next call retries.
pub struct ConnectNetwork {
    nats_url: String,
    origin: String,
    nats: Mutex<Option<NatsNetwork>>,
    http_client: reqwest::Client,
    http_url: String,
    request_timeout: Duration,
    body_limit: usize,
}

impl ConnectNetwork {
    /// Construct a `ConnectNetwork` without connecting to NATS.
    ///
    /// The NATS connection is established on the first operation that requires
    /// it (subscribe, new_inbox, or a debug/unmapped send kind).  `http_url` is
    /// the base URL of the Connect-RPC HTTP server (no trailing slash), e.g.
    /// `"http://127.0.0.1:8080"`.
    pub fn new(
        nats_url: impl Into<String>,
        origin: impl Into<String>,
        http_url: impl Into<String>,
    ) -> Self {
        Self::with_timeout(nats_url, origin, http_url, Duration::from_secs(30))
    }

    /// Construct a Connect network with one elapsed-time budget for headers
    /// and the response body.
    pub fn with_timeout(
        nats_url: impl Into<String>,
        origin: impl Into<String>,
        http_url: impl Into<String>,
        request_timeout: Duration,
    ) -> Self {
        Self::with_timeout_and_body_limit(
            nats_url,
            origin,
            http_url,
            request_timeout,
            DEFAULT_CONNECT_BODY_LIMIT,
        )
    }

    /// Construct a Connect network with an elapsed-time budget and an
    /// encoded request-body ceiling.
    pub fn with_timeout_and_body_limit(
        nats_url: impl Into<String>,
        origin: impl Into<String>,
        http_url: impl Into<String>,
        request_timeout: Duration,
        body_limit: usize,
    ) -> Self {
        Self {
            nats_url: nats_url.into(),
            origin: origin.into(),
            nats: Mutex::new(None),
            http_client: reqwest::Client::new(),
            http_url: http_url.into(),
            request_timeout,
            body_limit,
        }
    }

    /// Set the encoded HTTP request-body ceiling checked before sending.
    pub fn with_body_limit(mut self, body_limit: usize) -> Self {
        self.body_limit = body_limit;
        self
    }

    /// The encoded HTTP request-body ceiling applied before sending.
    pub fn body_limit(&self) -> usize {
        self.body_limit
    }

    /// Return a reference to the lazily-connected `NatsNetwork`, connecting now
    /// if not already connected.  A failed attempt is not cached; the caller
    /// will retry on the next use.
    async fn nats(&self) -> Result<tokio::sync::MutexGuard<'_, Option<NatsNetwork>>> {
        let mut guard = self.nats.lock().await;
        if guard.is_none() {
            let inner = NatsNetwork::connect(&self.nats_url, self.origin.clone())
                .await
                .map_err(|e| {
                    crate::error::ClientError::ConnectionError(format!(
                        "NATS connect to {} failed: {e}",
                        self.nats_url
                    ))
                })?;
            *guard = Some(inner);
        }
        Ok(guard)
    }

    async fn request(
        &self,
        req_val: Json,
        kind: String,
        (service, method): (&str, &str),
    ) -> Result<String> {
        let corr_id = req_val["head"]["corrId"].as_str().unwrap_or("").to_owned();
        let origin = req_val["head"]["workflow:origin"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let data = req_val["data"].clone();

        let url = format!("{}/durable_nats.v1.{}/{}", self.http_url, service, method);

        let body = build_http_body_safe(&kind, &origin, data)?;
        let body_text = body.to_string();

        tracing::debug!(direction = "http_req", kind = %kind, payload_bytes = body_text.len(), "connect_network");

        if body_text.len() > self.body_limit {
            return Err(ClientError::PayloadTooLarge {
                operation: kind,
                observed: Some(body_text.len()),
                limit: self.body_limit,
                kind: PayloadLimitKind::Transport,
                status: 429,
            });
        }

        let timeout = self.request_timeout;
        let (http_status, mut resp_body) = tokio::time::timeout(timeout, async {
            let mut headers = reqwest::header::HeaderMap::new();
            inject(|name, value| {
                if let Ok(value) = reqwest::header::HeaderValue::from_str(value) {
                    headers.insert(name, value);
                }
            });
            let request = self
                .http_client
                .post(&url)
                .header("Content-Type", "application/json")
                .headers(headers)
                .body(body_text);
            let http_resp = operation("send HTTP request", request.send())
                .await
                .map_err(|e| ClientError::NetworkError(anyhow::anyhow!("HTTP send: {e}")))?;

            let http_status = http_resp.status().as_u16() as i32;
            let body = operation("read HTTP response", http_resp.bytes())
                .await
                .map_err(|e| ClientError::NetworkError(anyhow::anyhow!("HTTP decode: {e}")))?;
            let resp_body: Json = if kind == crate::engine::ENGINE_INFO_KIND {
                serde_json::from_slice(&body)
                    .unwrap_or_else(|_| Json::String(String::from_utf8_lossy(&body).into_owned()))
            } else {
                serde_json::from_slice(&body).map_err(ClientError::MalformedReply)?
            };
            Ok::<_, ClientError>((http_status, resp_body))
        })
        .await
        .map_err(|_| crate::error::ClientError::RequestTimeout {
            millis: timeout.as_millis().min(u128::from(u64::MAX)) as u64,
        })??;

        let response_bytes = serde_json::to_vec(&resp_body)?.len();
        tracing::debug!(
            direction = "http_res",
            status = http_status,
            payload_bytes = response_bytes,
            "connect_network"
        );

        if http_status != 200 {
            let code = resp_body["code"].as_str().unwrap_or("");
            let message = resp_body["message"].as_str().unwrap_or("");
            if let Some(error) = payload_too_large_from_http_body(&kind, http_status, code, message)
            {
                return Err(error);
            }
        }

        if http_status == 200 {
            if !resp_body.is_object() {
                return Err(malformed_reply(format!(
                    "{kind} success reply body is not an object"
                )));
            }
        } else if kind == crate::engine::ENGINE_INFO_KIND {
            let code = resp_body["code"].as_str().unwrap_or("");
            if !code.is_empty() && connect_code_http_status(code).is_none() {
                let message = resp_body["message"]
                    .as_str()
                    .unwrap_or("engine discovery failed")
                    .to_owned();
                return Err(ClientError::ServerError {
                    code: http_status,
                    message,
                });
            }
        } else if kind.starts_with("signal.") {
            validate_signal_connect_error(&resp_body, http_status)?;
        } else {
            validate_connect_error(&resp_body, http_status)?;
        }

        // Protobuf JSON omits empty repeated fields. Only restore the
        // collection promised by the requested actor operation.
        if http_status == 200 && kind == "object.invoke" {
            let collection = match body["action"].as_str() {
                Some("inspect") => Some("entries"),
                Some("readsteering") => Some("instructions"),
                _ => None,
            };
            if let (Some(field), Some(object)) = (collection, resp_body.as_object_mut()) {
                object
                    .entry(field)
                    .or_insert_with(|| Json::Array(Vec::new()));
            }
        }
        let envelope = reconstruct_response(&kind, &corr_id, http_status, resp_body);
        Ok(serde_json::to_string(&envelope)?)
    }
}

#[async_trait::async_trait]
impl Network for ConnectNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let req_val: Json = serde_json::from_str(&request_json)?;
        let kind = req_val["kind"].as_str().unwrap_or("").to_owned();

        let Some(endpoint) = map_kind_to_endpoint(&kind) else {
            // Clone out of the lock so a long request never makes
            // `connection_state` report a contended lock as disconnected.
            let nats = self.nats().await?.as_ref().unwrap().clone();
            return nats.send(request_json).await;
        };
        client(
            "send request",
            "connect",
            self.request(req_val, kind, endpoint),
        )
        .await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        let nats = self.nats().await?.as_ref().unwrap().clone();
        nats.subscribe(subject).await
    }

    async fn queue_subscribe(
        &self,
        subject: &str,
        queue_group: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        let nats = self.nats().await?.as_ref().unwrap().clone();
        nats.queue_subscribe(subject, queue_group).await
    }

    async fn flush(&self) -> Result<()> {
        let nats = self.nats().await?.as_ref().unwrap().clone();
        nats.flush().await
    }

    fn new_inbox(&self) -> String {
        use rand::RngCore;
        let mut b = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut b);
        let hex: String = b.iter().map(|byte| format!("{:02x}", byte)).collect();
        format!("_INBOX.{hex}")
    }

    fn connection_state(&self) -> NetworkConnectionState {
        match self.nats.try_lock() {
            Ok(guard) => guard
                .as_ref()
                .map(NatsNetwork::connection_state)
                .unwrap_or(NetworkConnectionState::Disconnected),
            Err(_) => NetworkConnectionState::Disconnected,
        }
    }

    fn routing_origin(&self) -> Option<&str> {
        Some(&self.origin)
    }
}

// ─── Kind → endpoint mapping ──────────────────────────────────────────────────

fn map_kind_to_endpoint(kind: &str) -> Option<(&'static str, &'static str)> {
    match kind {
        "engine.info" => Some(("EngineService", "Info")),
        "promise.get" => Some(("PromiseService", "Get")),
        "promise.create" => Some(("PromiseService", "Create")),
        "promise.search" => Some(("PromiseService", "Search")),
        "promise.settle" => Some(("PromiseService", "Settle")),
        "promise.register_callback" => Some(("PromiseService", "RegisterCallback")),
        "promise.register_listener" => Some(("PromiseService", "RegisterListener")),
        "task.get" => Some(("TaskService", "Get")),
        "task.create" => Some(("TaskService", "Create")),
        "task.acquire" => Some(("TaskService", "Acquire")),
        "task.release" => Some(("TaskService", "Release")),
        "task.heartbeat" => Some(("TaskService", "Heartbeat")),
        "task.fulfill" => Some(("TaskService", "Fulfill")),
        "task.suspend" => Some(("TaskService", "Suspend")),
        "task.fence" => Some(("TaskService", "Fence")),
        "task.halt" => Some(("TaskService", "Halt")),
        "task.continue" => Some(("TaskService", "Continue")),
        "schedule.get" => Some(("ScheduleService", "Get")),
        "schedule.create" => Some(("ScheduleService", "Create")),
        "schedule.delete" => Some(("ScheduleService", "Delete")),
        "worker.announce" => Some(("WorkerService", "Announce")),
        "object.invoke" => Some(("ObjectService", "InvokeObject")),
        "object.get" => Some(("ObjectService", "GetObject")),
        "object.commit" => Some(("ObjectService", "CommitObject")),
        "object.turn" => Some(("ObjectService", "TurnObject")),
        "object.turn.commit" => Some(("ObjectService", "CommitObjectTurn")),
        "signal.send" => Some(("SignalService", "Send")),
        "signal.receive" => Some(("SignalService", "Receive")),
        "signal.bind" => Some(("SignalService", "Bind")),
        "signal.receipt" => Some(("SignalService", "Receipt")),
        "signal.close" => Some(("SignalService", "Close")),
        "cancel.request" => Some(("CancelService", "Request")),
        "cancel.get" => Some(("CancelService", "Get")),
        "cancel.ack" => Some(("CancelService", "Ack")),
        "cancel.reconcile" => Some(("CancelService", "Reconcile")),
        _ => None,
    }
}

// ─── HTTP body construction ───────────────────────────────────────────────────

/// Build the JSON body sent to the Connect-RPC endpoint from the NATS envelope
/// data plus the origin extracted from the request head.
///
/// This function is pure and testable without any network.
pub fn build_http_body(kind: &str, origin: &str, data: Json) -> Json {
    match kind {
        "engine.info" => serde_json::json!({
            "origin": origin,
        }),
        "promise.get" => {
            let mut body = serde_json::json!({ "origin": origin, "id": data["id"] });
            if let Some(limit) = data.get("journalLimit").filter(|v| v.as_u64() != Some(0)) {
                body["journalLimit"] = limit.clone();
            }
            body
        }
        "promise.search" => serde_json::json!({
            "origin": origin,
            "state": data["state"],
            "tags": data["tags"],
            "limit": data["limit"],
            "cursor": data["cursor"],
            "inventoryToken": data["inventoryToken"],
        }),
        "promise.create" => serde_json::json!({
            "origin": origin,
            "id": data["id"],
            "timeoutAt": data["timeoutAt"],
            "param": data["param"],
            "tags": data["tags"],
        }),
        "promise.settle" => serde_json::json!({
            "origin": origin,
            "id": data["id"],
            "state": data["state"],
            "value": data["value"],
        }),
        "promise.register_callback" => serde_json::json!({
            "origin": origin,
            "awaiter": data["awaiter"],
            "awaited": data["awaited"],
        }),
        "promise.register_listener" => serde_json::json!({
            "origin": origin,
            "awaited": data["awaited"],
            "address": data["address"],
        }),
        "task.get" => serde_json::json!({
            "origin": origin,
            "id": data["id"],
        }),
        "task.create" => {
            let action = &data["action"]["data"];
            serde_json::json!({
                "origin": origin,
                "pid": data["pid"],
                "ttl": data["ttl"],
                "action": {
                    "promiseId": action["id"],
                    "promiseTimeoutAt": action["timeoutAt"],
                    "promiseParam": action["param"],
                    "promiseTags": action["tags"],
                },
            })
        }
        "task.acquire" => {
            let mut body = serde_json::json!({
                "origin": origin,
                "id": data["id"],
                "version": data["version"],
                "pid": data["pid"],
                "ttl": data["ttl"],
            });
            copy_declaration(&mut body, &data);
            body
        }
        "worker.announce" => {
            let mut body = serde_json::json!({
                "origin": origin,
                "group": data["group"],
            });
            copy_declaration(&mut body, &data);
            body
        }
        "task.release" => {
            let mut body = serde_json::json!({
                "origin": origin,
                "id": data["id"],
                "version": data["version"],
            });
            if let Some(retry) = data.get("retry").filter(|retry| !retry.is_null()) {
                body["retry"] = serde_json::json!({
                    "policyId": retry["policyId"],
                    "failureClass": retry["failureClass"],
                    "retryAfter": retry["retryAfter"],
                });
            }
            body
        }
        "task.heartbeat" => {
            let tasks: Vec<Json> = data["tasks"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|t| serde_json::json!({ "id": t["id"], "version": t["version"] }))
                .collect();
            serde_json::json!({
                "origin": origin,
                "pid": data["pid"],
                "tasks": tasks,
            })
        }
        "task.fulfill" => {
            let action = &data["action"]["data"];
            serde_json::json!({
                "origin": origin,
                "id": data["id"],
                "version": data["version"],
                "action": {
                    "promiseState": action["state"],
                    "promiseValue": action["value"],
                },
            })
        }
        "task.suspend" => {
            let callbacks: Vec<Json> = data["actions"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|a| {
                    let parsed: Json = if let Some(s) = a.as_str() {
                        serde_json::from_str(s).unwrap_or(Json::Null)
                    } else {
                        a
                    };
                    serde_json::json!({
                        "awaiter": parsed["data"]["awaiter"],
                        "awaited": parsed["data"]["awaited"],
                    })
                })
                .collect();
            serde_json::json!({
                "origin": origin,
                "id": data["id"],
                "version": data["version"],
                "callbacks": callbacks,
            })
        }
        "task.fence" => {
            let action = &data["action"];
            let action_kind_str = action["kind"].as_str().unwrap_or("");
            let proto_kind = if action_kind_str == "promise.create" {
                "TASK_FENCE_KIND_PROMISE_CREATE"
            } else {
                "TASK_FENCE_KIND_PROMISE_SETTLE"
            };
            let ad = &action["data"];
            let mut fa = serde_json::json!({ "kind": proto_kind });
            if action_kind_str == "promise.create" {
                fa["promiseId"] = ad["id"].clone();
                fa["promiseTimeoutAt"] = ad["timeoutAt"].clone();
                fa["promiseParam"] = ad["param"].clone();
                fa["promiseTags"] = ad["tags"].clone();
            } else {
                fa["promiseId"] = ad["id"].clone();
                fa["promiseState"] = ad["state"].clone();
                fa["promiseValue"] = ad["value"].clone();
            }
            serde_json::json!({
                "origin": origin,
                "id": data["id"],
                "version": data["version"],
                "action": fa,
            })
        }
        "task.halt" => serde_json::json!({
            "origin": origin,
            "id": data["id"],
        }),
        "task.continue" => serde_json::json!({
            "origin": origin,
            "id": data["id"],
        }),
        "schedule.get" => serde_json::json!({
            "origin": origin,
            "id": data["id"],
        }),
        "schedule.create" => serde_json::json!({
            "origin": origin,
            "id": data["id"],
            "cron": data["cron"],
            "promiseId": data["promiseId"],
            "promiseTimeout": data["promiseTimeout"],
            "promiseParam": data["promiseParam"],
            "promiseTags": data["promiseTags"],
        }),
        "schedule.delete" => serde_json::json!({
            "origin": origin,
            "id": data["id"],
        }),
        "object.invoke" => {
            let mut body = data;
            if let Some(fields) = body.as_object_mut() {
                fields.insert("origin".into(), origin.into());
            }
            body
        }
        "object.get" | "object.commit" | "object.turn.commit" | "object.turn" => {
            let mut body =
                serde_json::json!({"origin":origin,"name":data["name"],"key":data["key"]});
            copy_present(&mut body, &data, &["commandId", "turnToken"]);
            if kind == "object.turn" {
                copy_present(&mut body, &data, &["action", "leaseMs", "waiterId"]);
            } else if kind != "object.get" {
                copy_present(
                    &mut body,
                    &data,
                    &["expectedVersion", "state", "fingerprint", "result"],
                );
            }
            body
        }
        "signal.send" => {
            let mut body = serde_json::json!({
                "origin": origin,
                "inbox": data["inbox"],
                "signal": data["signal"],
                "messageId": data["messageId"],
                "payload": data.get("payload").cloned().unwrap_or_else(|| serde_json::json!({})),
            });
            copy_present(
                &mut body,
                &data,
                &["timeoutAt", "generation", "inboxCapacity", "signalCapacity"],
            );
            body
        }
        "signal.receive" => {
            let mut body = serde_json::json!({
                "origin": origin,
                "inbox": data["inbox"],
                "signal": data["signal"],
                "cursor": data.get("cursor").cloned().unwrap_or_else(|| serde_json::json!(0)),
                "wait": data.get("wait").cloned().unwrap_or(serde_json::json!(false)),
            });
            copy_present(&mut body, &data, &["taskId", "version", "generation"]);
            body
        }
        "signal.bind" => serde_json::json!({
            "origin": origin,
            "inbox": data["inbox"],
            "generation": data["generation"],
            "taskId": data["taskId"],
        }),
        "signal.receipt" => serde_json::json!({
            "origin": origin,
            "inbox": data["inbox"],
            "signal": data["signal"],
            "messageId": data["messageId"],
        }),
        "signal.close" => serde_json::json!({
            "origin": origin,
            "inbox": data["inbox"],
        }),
        "cancel.request" => {
            let mut body = serde_json::json!({
                "origin": origin,
                "id": data["id"],
                "cancelId": data["cancelId"],
                "reason": {
                    "version": data["reason"]["version"],
                    "code": data["reason"]["code"],
                    "detail": data["reason"]["detail"],
                },
            });
            copy_present(&mut body, &data, &["requester"]);
            body
        }
        "cancel.get" => serde_json::json!({
            "origin": origin,
            "id": data["id"],
        }),
        "cancel.ack" => serde_json::json!({
            "origin": origin,
            "id": data["id"],
            "pid": data["pid"],
            "version": data["version"],
            "effect": data["effect"],
            "cleanup": data["cleanup"],
        }),
        "cancel.reconcile" => serde_json::json!({
            "origin": origin,
            "id": data["id"],
            "outcome": data["outcome"],
            "evidence": data["evidence"],
        }),
        _ => serde_json::json!({ "origin": origin }),
    }
}

fn copy_present(body: &mut Json, data: &Json, fields: &[&str]) {
    for field in fields {
        if let Some(value) = data.get(*field).filter(|value| !value.is_null()) {
            body[*field] = value.clone();
        }
    }
}

fn copy_declaration(body: &mut Json, data: &Json) {
    if let Some(declaration) = data.get("declaration").filter(|value| !value.is_null()) {
        body["declaration"] = declaration.clone();
    }
}

/// Fallible request-body builder used by the live Connect transport.
///
/// The legacy [`build_http_body`] function remains infallible for compatibility
/// with callers that depend on its historical malformed-action normalization.
pub fn build_http_body_safe(kind: &str, origin: &str, data: Json) -> Result<Json> {
    if kind != "task.suspend" {
        return Ok(build_http_body(kind, origin, data));
    }

    let callbacks = data["actions"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|action| {
            let action = match action {
                Json::String(s) => serde_json::from_str::<Json>(&s)?,
                value => value,
            };
            let action_data = action.get("data").unwrap_or(&action);
            Ok(serde_json::json!({
                "awaiter": action_data["awaiter"].as_str().unwrap_or(""),
                "awaited": action_data["awaited"].as_str().unwrap_or(""),
            }))
        })
        .collect::<Result<Vec<_>>>()?;

    Ok(serde_json::json!({
        "origin": origin,
        "id": data["id"],
        "version": data["version"].as_i64().unwrap_or(0),
        "callbacks": callbacks,
    }))
}

// ─── Response reconstruction ──────────────────────────────────────────────────

/// Reconstruct a NATS-shaped response envelope from an HTTP Connect-RPC
/// response.
///
/// This function is pure and testable without any network.
pub fn reconstruct_response(kind: &str, corr_id: &str, http_status: i32, body: Json) -> Json {
    let signal_details = if kind.starts_with("signal.") {
        signal_error_data_for_http(&body, http_status)
    } else {
        None
    };
    let status = if http_status != 200 {
        signal_details
            .as_ref()
            .and_then(signal_error_code_from_data)
            .map(signal_error_code_status)
            .unwrap_or_else(|| connect_error_status_for_kind(kind, &body, http_status))
    } else {
        let inline = body["status"].as_i64().unwrap_or(0) as i32;
        if inline != 0 {
            inline
        } else {
            200
        }
    };

    let head = serde_json::json!({
        "corrId": corr_id,
        "status": status,
        "version": VERSION,
    });

    if http_status != 200 {
        let msg = body["message"]
            .as_str()
            .or_else(|| body.as_str())
            .unwrap_or("")
            .to_owned();
        let data = if let Some(data) = signal_details {
            data
        } else if status == 409
            && matches!(kind, "task.acquire" | "task.create")
            && msg.starts_with(&format!("{kind} failed: version_mismatch: "))
        {
            serde_json::json!({
                "code": crate::wire::VERSION_MISMATCH_CODE,
                "reason": crate::wire::VERSION_MISMATCH_CODE,
                "message": msg,
            })
        } else if matches!(
            kind,
            "object.commit" | "object.turn.commit" | "object.invoke"
        ) {
            match msg
                .strip_prefix(kind)
                .and_then(|s| s.strip_prefix(": "))
                .and_then(|s| s.split_once(": "))
            {
                Some((
                    code @ ("command_conflict" | "turn_lost" | "turn_busy" | "invocation_conflict"),
                    _,
                )) => {
                    serde_json::json!({"code":code,"message":msg})
                }
                _ => Json::String(msg),
            }
        } else if kind.starts_with("signal.") {
            match signal_error_code_from_message(kind, &msg) {
                Some(code) => serde_json::json!({
                    "code": code,
                    "message": msg,
                }),
                None => Json::String(msg),
            }
        } else if let Some(code) = crate::cancellation::connect_error_code(kind, &msg) {
            serde_json::json!({
                "code": code,
                "message": msg,
            })
        } else {
            Json::String(msg)
        };
        return serde_json::json!({
            "kind": kind,
            "head": head,
            "data": data,
        });
    }

    let data = build_response_data(kind, corr_id, &body);

    serde_json::json!({
        "kind": kind,
        "head": head,
        "data": data,
    })
}

fn is_gone_error(body: &Json, http_status: i32) -> bool {
    http_status == 400
        && body["code"] == "failed_precondition"
        && body["details"].as_array().is_some_and(|details| {
            details.iter().any(|detail| {
                detail["value"] == ""
                    && matches!(
                        detail["type"].as_str(),
                        Some(
                            "durable_nats.v1.GoneErrorDetail"
                                | "type.googleapis.com/durable_nats.v1.GoneErrorDetail"
                        )
                    )
            })
        })
}

/// Map a Connect-RPC JSON error body `{"code":"...","message":"..."}` to an
/// internal status integer.
fn connect_error_code_to_status(body: &Json, http_status: i32) -> i32 {
    if is_gone_error(body, http_status) {
        return 410;
    }
    match body["code"].as_str().unwrap_or("") {
        "invalid_argument" => 400,
        "not_found" => 404,
        "already_exists" => 409,
        "failed_precondition" => 422,
        "permission_denied" => 403,
        "unimplemented" => 501,
        "unavailable" => 503,
        "" => http_status,
        _ => 500,
    }
}

/// Signal errors use the HTTP statuses from the Connect protocol rather than
/// the legacy NATS statuses. `failed_precondition` is HTTP 400 and
/// `resource_exhausted` is HTTP 429, both of which the generic mapping above
/// does not model. When the message carries an engine signal code, the
/// engine status for that code wins so both transports report the same
/// status (for example `expired` is 410 on NATS and HTTP).
fn connect_error_status_for_kind(kind: &str, body: &Json, http_status: i32) -> i32 {
    if !kind.starts_with("signal.") {
        return connect_error_code_to_status(body, http_status);
    }
    if let Some(status) = signal_error_data_for_http(body, http_status)
        .as_ref()
        .and_then(signal_error_code_from_data)
        .map(signal_error_code_status)
    {
        return status;
    }
    if let Some(status) = body["message"]
        .as_str()
        .and_then(|message| signal_error_code_from_message(kind, message))
        .map(signal_error_code_status)
    {
        return status;
    }
    match body["code"].as_str().unwrap_or("") {
        "" => http_status,
        code => signal_connect_code_http_status(code).unwrap_or(500),
    }
}

fn signal_connect_code_http_status(code: &str) -> Option<i32> {
    match code {
        "canceled" => Some(499),
        "invalid_argument" => Some(400),
        "deadline_exceeded" => Some(504),
        "not_found" => Some(404),
        "already_exists" => Some(409),
        "permission_denied" => Some(403),
        "resource_exhausted" => Some(429),
        "failed_precondition" => Some(400),
        "aborted" => Some(409),
        "out_of_range" => Some(400),
        "unimplemented" => Some(501),
        "internal" => Some(500),
        "unavailable" => Some(503),
        "data_loss" => Some(500),
        "unauthenticated" => Some(401),
        _ => None,
    }
}

fn validate_signal_connect_error(body: &Json, http_status: i32) -> Result<()> {
    let code = body["code"].as_str().unwrap_or("");
    let Some(expected) = signal_connect_code_http_status(code) else {
        return Err(malformed_reply(format!(
            "unrecognized Connect error code {code:?} with HTTP status {http_status}"
        )));
    };
    if expected != http_status {
        return Err(malformed_reply(format!(
            "Connect error code {code:?} does not match HTTP status {http_status}"
        )));
    }
    if let Some(data) = signal_error_data_from_details(body) {
        let signal_code = signal_error_code_from_data(&data).unwrap_or_default();
        if signal_error_connect_http_status(signal_code) != Some(http_status) {
            return Err(malformed_reply(format!(
                "signal detail code {signal_code:?} does not match HTTP status {http_status}"
            )));
        }
    }
    Ok(())
}

/// The engine includes its `data.code` in the Connect error message as
/// `"{operation} failed: {code}: {message}"`. Recover the code so the
/// SDK can make the same decision on HTTP that it makes on NATS.
fn signal_error_code_from_message(kind: &str, message: &str) -> Option<&'static str> {
    let rest = message.strip_prefix(&format!("{kind} failed: "))?;
    let (code, _) = rest.split_once(": ")?;
    match code {
        "conflict" => Some("conflict"),
        "workflow_finished" => Some("workflow_finished"),
        "generation_closed" => Some("generation_closed"),
        "expired" => Some("expired"),
        "inbox_full" => Some("inbox_full"),
        _ => None,
    }
}

/// The engine status for a signal refusal code, as the engine reports it
/// over NATS.
fn signal_error_code_status(code: &str) -> i32 {
    match code {
        "expired" => 410,
        "inbox_full" => 429,
        _ => 409,
    }
}

const SIGNAL_ERROR_DETAIL_TYPE: &str = "durable_nats.v1.SignalErrorDetail";

fn signal_error_code_from_data(data: &Json) -> Option<&str> {
    data.get("code")?.as_str()
}

fn is_known_signal_error_code(code: &str) -> bool {
    matches!(
        code,
        "conflict" | "workflow_finished" | "generation_closed" | "expired" | "inbox_full"
    )
}

fn signal_error_connect_http_status(code: &str) -> Option<i32> {
    match code {
        "expired" => Some(400),
        "inbox_full" => Some(429),
        "conflict" | "workflow_finished" | "generation_closed" => Some(409),
        _ => None,
    }
}

fn signal_error_data_for_http(body: &Json, http_status: i32) -> Option<Json> {
    let data = signal_error_data_from_details(body)?;
    let code = signal_error_code_from_data(&data)?;
    (signal_error_connect_http_status(code) == Some(http_status)).then_some(data)
}

/// Reads the structured signal detail a new engine attaches to Connect
/// errors. `debug` is the JSON representation of the same typed detail and is
/// the easiest form for the SDK to consume; `value` remains the canonical
/// protobuf form for generated clients and is decoded when `debug` is absent.
fn signal_error_data_from_details(body: &Json) -> Option<Json> {
    let details = body.get("details")?.as_array()?;
    details.iter().find_map(|detail| {
        let type_url = detail.get("type")?.as_str()?;
        if type_url != SIGNAL_ERROR_DETAIL_TYPE
            && type_url != format!("type.googleapis.com/{SIGNAL_ERROR_DETAIL_TYPE}")
        {
            return None;
        }
        if let Some(data) = detail.get("debug").and_then(Json::as_object) {
            let data = Json::Object(data.clone());
            if signal_error_code_from_data(&data).is_some_and(is_known_signal_error_code) {
                return Some(data);
            }
        }
        let value = detail.get("value")?.as_str()?;
        decode_signal_error_detail(value, body)
    })
}

fn decode_signal_error_detail(value: &str, body: &Json) -> Option<Json> {
    use base64::Engine as _;

    let bytes = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(value)
        .or_else(|_| base64::engine::general_purpose::STANDARD.decode(value))
        .ok()?;
    let mut pos = 0;
    let mut code = None;
    let mut message = None;
    let mut receipt = None;
    let mut retryable = None;
    let mut active_generation = None;
    let mut task_id = None;

    while pos < bytes.len() {
        let (field, wire) = proto_next_field(&bytes, &mut pos)?;
        match (field, wire) {
            (1, 2) => code = Some(proto_string(&bytes, &mut pos)?),
            (2, 2) => message = Some(proto_string(&bytes, &mut pos)?),
            (3, 2) => {
                receipt = decode_signal_receipt(proto_bytes(&bytes, &mut pos)?);
            }
            (4, 0) => retryable = Some(proto_varint(&bytes, &mut pos)? != 0),
            (5, 0) => active_generation = Some(proto_varint(&bytes, &mut pos)?),
            (6, 2) => task_id = Some(proto_string(&bytes, &mut pos)?),
            _ => proto_skip(&bytes, &mut pos, wire)?,
        }
    }

    let code = code?;
    if !is_known_signal_error_code(&code) {
        return None;
    }
    let mut data = serde_json::Map::new();
    data.insert("code".to_owned(), Json::String(code));
    let message = message.or_else(|| {
        body.get("message")
            .and_then(Json::as_str)
            .map(str::to_owned)
    });
    if let Some(message) = message {
        data.insert("message".to_owned(), Json::String(message));
    }
    if let Some(receipt) = receipt {
        data.insert("receipt".to_owned(), receipt);
    }
    if let Some(retryable) = retryable {
        data.insert("retryable".to_owned(), Json::Bool(retryable));
    }
    if let Some(active_generation) = active_generation {
        data.insert(
            "activeGeneration".to_owned(),
            Json::Number(active_generation.into()),
        );
    }
    if let Some(task_id) = task_id.filter(|task_id| !task_id.is_empty()) {
        data.insert("taskId".to_owned(), Json::String(task_id));
    }
    Some(Json::Object(data))
}

fn decode_signal_receipt(data: &[u8]) -> Option<Json> {
    let mut pos = 0;
    let mut inbox = None;
    let mut signal = None;
    let mut message_id = None;
    let mut sequence = None;
    let mut state = None;
    let mut payload_hash = None;
    let mut timeout_at = None;
    let mut accepted_at = None;
    let mut delivered_at = None;
    let mut delivery_count = None;
    let mut generation = None;

    while pos < data.len() {
        let (field, wire) = proto_next_field(data, &mut pos)?;
        match (field, wire) {
            (1, 2) => inbox = Some(proto_string(data, &mut pos)?),
            (2, 2) => signal = Some(proto_string(data, &mut pos)?),
            (3, 2) => message_id = Some(proto_string(data, &mut pos)?),
            (4, 0) => sequence = Some(proto_varint(data, &mut pos)?),
            (5, 2) => state = Some(proto_string(data, &mut pos)?),
            (6, 2) => payload_hash = Some(proto_string(data, &mut pos)?),
            (7, 0) => timeout_at = Some(proto_varint(data, &mut pos)? as i64),
            (8, 0) => accepted_at = Some(proto_varint(data, &mut pos)? as i64),
            (9, 0) => delivered_at = Some(proto_varint(data, &mut pos)? as i64),
            (10, 0) => delivery_count = Some(proto_varint(data, &mut pos)?),
            (11, 0) => generation = Some(proto_varint(data, &mut pos)?),
            _ => proto_skip(data, &mut pos, wire)?,
        }
    }

    let mut receipt = serde_json::Map::new();
    receipt.insert("inbox".to_owned(), Json::String(inbox?));
    receipt.insert("signal".to_owned(), Json::String(signal?));
    receipt.insert("messageId".to_owned(), Json::String(message_id?));
    receipt.insert(
        "sequence".to_owned(),
        Json::Number(sequence.unwrap_or(0).into()),
    );
    receipt.insert("state".to_owned(), Json::String(state?));
    receipt.insert("payloadHash".to_owned(), Json::String(payload_hash?));
    if let Some(timeout_at) = timeout_at {
        receipt.insert("timeoutAt".to_owned(), Json::Number(timeout_at.into()));
    }
    receipt.insert(
        "acceptedAt".to_owned(),
        Json::Number(accepted_at.unwrap_or(0).into()),
    );
    if let Some(delivered_at) = delivered_at {
        receipt.insert("deliveredAt".to_owned(), Json::Number(delivered_at.into()));
    }
    receipt.insert(
        "deliveryCount".to_owned(),
        Json::Number(delivery_count.unwrap_or(0).into()),
    );
    receipt.insert(
        "generation".to_owned(),
        Json::Number(generation.unwrap_or(0).into()),
    );
    Some(Json::Object(receipt))
}

fn proto_next_field(data: &[u8], pos: &mut usize) -> Option<(u32, u8)> {
    let tag = proto_varint(data, pos)?;
    let field = u32::try_from(tag >> 3).ok()?;
    if field == 0 {
        return None;
    }
    Some((field, (tag & 0x07) as u8))
}

fn proto_varint(data: &[u8], pos: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0u32;
    loop {
        let byte = *data.get(*pos)?;
        *pos += 1;
        if shift == 63 && byte > 1 {
            return None;
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift = shift.checked_add(7)?;
        if shift >= 70 {
            return None;
        }
    }
}

fn proto_bytes<'a>(data: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let len = usize::try_from(proto_varint(data, pos)?).ok()?;
    let end = pos.checked_add(len)?;
    let bytes = data.get(*pos..end)?;
    *pos = end;
    Some(bytes)
}

fn proto_string(data: &[u8], pos: &mut usize) -> Option<String> {
    std::str::from_utf8(proto_bytes(data, pos)?)
        .ok()
        .map(str::to_owned)
}

fn proto_skip(data: &[u8], pos: &mut usize, wire: u8) -> Option<()> {
    match wire {
        0 => {
            proto_varint(data, pos)?;
        }
        1 => {
            let end = pos.checked_add(8)?;
            data.get(*pos..end)?;
            *pos = end;
        }
        2 => {
            proto_bytes(data, pos)?;
        }
        5 => {
            let end = pos.checked_add(4)?;
            data.get(*pos..end)?;
            *pos = end;
        }
        _ => return None,
    }
    Some(())
}

/// The HTTP status a Connect error code is documented to use.
fn connect_code_http_status(code: &str) -> Option<i32> {
    match code {
        "invalid_argument" => Some(400),
        "not_found" => Some(404),
        "already_exists" => Some(409),
        "failed_precondition" => Some(422),
        "permission_denied" => Some(403),
        "unimplemented" => Some(501),
        "internal" => Some(500),
        "unavailable" => Some(503),
        _ => None,
    }
}

/// Reject a Connect error whose code is unknown to this SDK revision or whose
/// HTTP status disagrees with the documented code mapping.
fn validate_connect_error(body: &Json, http_status: i32) -> Result<()> {
    if is_gone_error(body, http_status) {
        return Ok(());
    }
    let code = body["code"].as_str().unwrap_or("");
    let Some(expected) = connect_code_http_status(code) else {
        return Err(malformed_reply(format!(
            "unrecognized Connect error code {code:?} with HTTP status {http_status}"
        )));
    };
    if expected != http_status {
        return Err(malformed_reply(format!(
            "Connect error code {code:?} does not match HTTP status {http_status}"
        )));
    }
    Ok(())
}

/// Build the `data` payload of the NATS-shaped response envelope from the HTTP
/// body, per kind.
///
/// This function is pure and testable without any network.
pub fn build_response_data(kind: &str, corr_id: &str, body: &Json) -> Json {
    match kind {
        "engine.info" => serde_json::json!({
            "protocolVersion": body
                .get("protocolVersion")
                .or_else(|| body.get("protocol_version"))
                .cloned()
                .unwrap_or(Json::Null),
            "engineVersion": body
                .get("engineVersion")
                .or_else(|| body.get("engine_version"))
                .cloned()
                .unwrap_or(Json::Null),
            "instanceId": body
                .get("instanceId")
                .or_else(|| body.get("instance_id"))
                .cloned()
                .unwrap_or(Json::Null),
            "capabilities": body
                .get("capabilities")
                .cloned()
                .unwrap_or_else(|| Json::Array(Vec::new())),
            "scope": body.get("scope").cloned().unwrap_or(Json::Null),
        }),

        "promise.get"
        | "promise.create"
        | "promise.settle"
        | "promise.register_callback"
        | "promise.register_listener" => {
            let mut data = serde_json::json!({});
            if let Some(p) = body.get("promise") {
                data["promise"] = normalize_promise(p.clone());
            }
            if kind == "promise.get" {
                if let Some(tail) = body.get("journalTail").or_else(|| body.get("journal_tail")) {
                    data["journalTail"] = match tail {
                        Json::Array(entries) => {
                            Json::Array(entries.iter().cloned().map(normalize_promise).collect())
                        }
                        // Preserve malformed fields for the typed journal decoder.
                        other => other.clone(),
                    };
                }
                if let Some(complete) = body
                    .get("journalComplete")
                    .or_else(|| body.get("journal_complete"))
                {
                    data["journalComplete"] = complete.clone();
                }
            }
            data
        }

        "promise.search" => {
            let promises: Vec<Json> = body
                .get("promises")
                .and_then(Json::as_array)
                .map(|list| list.iter().cloned().map(normalize_promise).collect())
                .unwrap_or_default();
            serde_json::json!({
                "promises": promises,
                "cursor": body.get("cursor"),
                "inventoryToken": body.get("inventory_token").or_else(|| body.get("inventoryToken")),
                "inventoryRevision": body.get("inventory_revision").or_else(|| body.get("inventoryRevision")),
                "inventoryCount": body.get("inventory_count").or_else(|| body.get("inventoryCount")),
                "inventoryComplete": body.get("inventory_complete").or_else(|| body.get("inventoryComplete")),
            })
        }

        "task.get" => {
            let task = body.get("task").cloned();
            match task {
                Some(t) => serde_json::json!({ "task": normalize_task(t) }),
                None => serde_json::json!({}),
            }
        }

        "task.create" | "task.acquire" => {
            let task = body.get("task").cloned().map(normalize_task);
            let promise = body.get("promise").cloned().map(normalize_promise);
            let preload = normalize_preload(body.get("preload").cloned());
            serde_json::json!({
                "task": task,
                "promise": promise,
                "preload": preload,
            })
        }

        "task.fulfill" => {
            let promise = body.get("promise").cloned().map(normalize_promise);
            serde_json::json!({ "promise": promise })
        }

        "task.suspend" => {
            if body["status"].as_i64() == Some(300) {
                let preload = normalize_preload(body.get("preload").cloned());
                serde_json::json!({ "preload": preload })
            } else {
                serde_json::json!({})
            }
        }

        "task.fence" => {
            let preload = normalize_preload(body.get("preload").cloned());
            let action_status = body["actionStatus"].as_i64().unwrap_or(0) as i32;
            let action_promise = body.get("actionPromise").cloned().map(normalize_promise);
            let action_kind = if action_promise
                .as_ref()
                .and_then(|p| p.get("settledAt"))
                .is_some()
            {
                "promise.settle"
            } else {
                "promise.create"
            };
            let action_data = serde_json::json!({
                "kind": action_kind,
                "head": {
                    "corrId": corr_id,
                    "status": action_status,
                    "version": VERSION,
                },
                "data": {
                    "promise": action_promise,
                },
            });
            serde_json::json!({
                "action": action_data,
                "preload": preload,
            })
        }

        "task.heartbeat" => {
            let cancellations = body
                .get("cancellations")
                .and_then(Json::as_array)
                .map(|notices| {
                    notices
                        .iter()
                        .cloned()
                        .map(normalize_cancellation_notice)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            serde_json::json!({ "cancellations": cancellations })
        }

        "task.release" | "task.halt" | "task.continue" => {
            serde_json::json!({})
        }

        "cancel.request" | "cancel.get" | "cancel.ack" | "cancel.reconcile" => {
            let mut data = serde_json::json!({
                "cancellation": body
                    .get("cancellation")
                    .cloned()
                    .map(normalize_cancellation_record),
                "promise": body.get("promise").cloned().map(normalize_promise),
            });
            if kind == "cancel.request" {
                data["created"] = body.get("created").cloned().unwrap_or(Json::Bool(false));
            }
            data
        }

        "schedule.get" | "schedule.create" => {
            let schedule = body.get("schedule").cloned();
            match schedule {
                Some(s) => serde_json::json!({ "schedule": normalize_schedule(s) }),
                None => serde_json::json!({}),
            }
        }

        "schedule.delete" => serde_json::json!({}),

        "object.invoke" => body.clone(),
        "object.get" | "object.commit" | "object.turn.commit" | "object.turn" => {
            let mut data = body.clone();
            for path in ["/version", "/receipt/version"] {
                if let Some(version @ Json::String(_)) = data.pointer_mut(path) {
                    if let Some(number) = version.as_str().and_then(|s| s.parse::<u64>().ok()) {
                        *version = number.into();
                    }
                }
            }
            data
        }
        "signal.send" => serde_json::json!({
            "receipt": body.get("receipt").cloned().map(normalize_signal_receipt),
            "duplicate": body.get("duplicate").and_then(Json::as_bool).unwrap_or(false),
            "activeGeneration": normalized_u64(body.get("activeGeneration")),
        }),

        "signal.receive" => serde_json::json!({
            "message": body
                .get("message")
                .filter(|message| !message.is_null())
                .cloned()
                .map(normalize_signal_delivery),
            "waiting": body.get("waiting").and_then(Json::as_bool).unwrap_or(false),
            "replay": body.get("replay").and_then(Json::as_bool).unwrap_or(false),
            "activeGeneration": normalized_u64(body.get("activeGeneration")),
            "compacted": body.get("compacted").and_then(Json::as_bool).unwrap_or(false),
            "receipt": body
                .get("receipt")
                .filter(|receipt| !receipt.is_null())
                .cloned()
                .map(normalize_signal_receipt),
        }),

        "signal.bind" => serde_json::json!({
            "inbox": body.get("inbox").cloned().unwrap_or_default(),
            "activeGeneration": normalized_u64(body.get("activeGeneration")),
            "taskId": body.get("taskId").cloned().unwrap_or_default(),
        }),

        "signal.receipt" => serde_json::json!({
            "receipt": body.get("receipt").cloned().map(normalize_signal_receipt),
            "activeGeneration": normalized_u64(body.get("activeGeneration")),
        }),

        "signal.close" => serde_json::json!({
            "inbox": body.get("inbox").cloned().unwrap_or_default(),
            "state": body.get("state").cloned().unwrap_or_default(),
        }),

        _ => serde_json::json!({}),
    }
}

fn normalized_u64(value: Option<&Json>) -> u64 {
    match value {
        Some(Json::String(raw)) => raw.parse().unwrap_or(0),
        Some(Json::Number(number)) => number.as_u64().unwrap_or(0),
        _ => 0,
    }
}

/// Normalize a proto3 JSON signal receipt. Int64 and uint64 fields arrive as
/// quoted strings and the SDK types use numbers.
fn normalize_signal_receipt(mut receipt: Json) -> Json {
    if let Some(obj) = receipt.as_object_mut() {
        for field in ["timeoutAt", "acceptedAt", "deliveredAt"] {
            if let Some(value) = obj.get_mut(field) {
                coerce_string_int64_in_place(value);
            }
        }
        for field in ["sequence", "deliveryCount", "generation"] {
            if let Some(value) = obj.get_mut(field) {
                coerce_string_u64_in_place(value);
            }
        }
    }
    receipt
}

fn normalize_signal_delivery(mut delivery: Json) -> Json {
    if let Some(obj) = delivery.as_object_mut() {
        // The NATS shape flattens the receipt into the delivery object
        // while the proto shape nests it under `receipt`.
        if let Some(receipt) = obj.remove("receipt") {
            let receipt = normalize_signal_receipt(receipt);
            if let Some(receipt) = receipt.as_object() {
                for (key, value) in receipt {
                    obj.entry(key.clone()).or_insert_with(|| value.clone());
                }
            }
        }
        if let Some(payload) = obj.get_mut("payload") {
            normalize_value_in_place(payload);
        }
    }
    delivery
}

// ─── Proto3 JSON normalization helpers ────────────────────────────────────────

/// Normalize a proto3 JSON promise object to match the SDK's wire expectations.
///
/// Proto3 JSON serializes `Value` as `{headers:{},data:""}` even when both
/// fields are empty.  The SDK's `Value` deserialization treats empty data as
/// `None` and empty headers as `None`, so we strip them.  We also default-fill
/// missing `timeoutAt` and `createdAt` to 0.
///
/// Proto3 JSON serializes `int64` fields as quoted strings to preserve full
/// 64-bit precision in JavaScript.  The SDK's `DurablePromise` uses plain
/// `i64` fields, so we coerce string integers to JSON numbers here.
fn normalize_promise(mut p: Json) -> Json {
    if let Some(obj) = p.as_object_mut() {
        for field in &["param", "value"] {
            let v = obj
                .entry(*field)
                .or_insert_with(|| Json::Object(serde_json::Map::new()));
            normalize_value_in_place(v);
        }
        for int_field in &[
            "timeoutAt",
            "createdAt",
            "settledAt",
            "settlementSeq",
            "timeout_at",
            "created_at",
            "settled_at",
            "settlement_seq",
        ] {
            if let Some(v) = obj.get_mut(*int_field) {
                coerce_string_int64_in_place(v);
            }
        }
        obj.entry("timeoutAt").or_insert(Json::from(0i64));
        obj.entry("createdAt").or_insert(Json::from(0i64));
        obj.entry("tags")
            .or_insert_with(|| Json::Object(serde_json::Map::new()));
    }
    p
}

/// Normalize a proto3 JSON schedule object: proto3 omits empty maps, empty
/// messages, and zero int64 fields that the wire types require.
fn normalize_schedule(mut s: Json) -> Json {
    if let Some(obj) = s.as_object_mut() {
        let v = obj
            .entry("promiseParam")
            .or_insert_with(|| Json::Object(serde_json::Map::new()));
        normalize_value_in_place(v);
        obj.entry("promiseTags")
            .or_insert_with(|| Json::Object(serde_json::Map::new()));
        for int_field in &["promiseTimeout", "createdAt", "nextRunAt", "lastRunAt"] {
            if let Some(v) = obj.get_mut(*int_field) {
                coerce_string_int64_in_place(v);
            }
        }
        obj.entry("promiseTimeout").or_insert(Json::from(0i64));
        obj.entry("createdAt").or_insert(Json::from(0i64));
        obj.entry("nextRunAt").or_insert(Json::from(0i64));
    }
    s
}

fn normalize_cancellation_record(mut record: Json) -> Json {
    if let Some(obj) = record.as_object_mut() {
        for field in [
            "acceptedAt",
            "workerObservedAt",
            "acknowledgedAt",
            "reconciledAt",
            "settledAt",
        ] {
            if let Some(value) = obj.get_mut(field) {
                coerce_string_int64_in_place(value);
            }
        }
        for field in ["children", "detached"] {
            obj.entry(field).or_insert_with(|| Json::Array(Vec::new()));
        }
        if let Some(reason) = obj.get_mut("reason").and_then(Json::as_object_mut) {
            if let Some(value) = reason.get_mut("requestedAt") {
                coerce_string_int64_in_place(value);
            }
        }
        if let Some(worker) = obj.get_mut("worker").and_then(Json::as_object_mut) {
            if let Some(value) = worker.get_mut("acknowledgedAt") {
                coerce_string_int64_in_place(value);
            }
        }
        if let Some(reconciliation) = obj.get_mut("reconciliation").and_then(Json::as_object_mut) {
            if let Some(value) = reconciliation.get_mut("reconciledAt") {
                coerce_string_int64_in_place(value);
            }
        }
    }
    record
}

fn normalize_cancellation_notice(mut notice: Json) -> Json {
    if let Some(obj) = notice.as_object_mut() {
        for field in ["acceptedAt", "workerObservedAt"] {
            if let Some(value) = obj.get_mut(field) {
                coerce_string_int64_in_place(value);
            }
        }
        if let Some(reason) = obj.get_mut("reason").and_then(Json::as_object_mut) {
            if let Some(value) = reason.get_mut("requestedAt") {
                coerce_string_int64_in_place(value);
            }
        }
    }
    notice
}

/// If `v` is a JSON string that can be parsed as an `i64`, replace it with
/// the numeric JSON value.  Proto3 JSON encodes `int64` as quoted strings.
fn coerce_string_int64_in_place(v: &mut Json) {
    if let Some(s) = v.as_str() {
        if let Ok(n) = s.parse::<i64>() {
            *v = Json::from(n);
        }
    }
}

/// If `v` is a JSON string that can be parsed as a `u64`, replace it with
/// the numeric JSON value. Proto3 JSON encodes `uint64` as quoted strings.
fn coerce_string_u64_in_place(v: &mut Json) {
    if let Some(s) = v.as_str() {
        if let Ok(n) = s.parse::<u64>() {
            *v = Json::from(n);
        }
    }
}

/// Strip proto3-default fields from a `Value` JSON object in place.
fn normalize_value_in_place(v: &mut Json) {
    if let Some(obj) = v.as_object_mut() {
        if obj.get("data").and_then(|d| d.as_str()) == Some("") {
            obj.remove("data");
        }
        if obj
            .get("headers")
            .and_then(|h| h.as_object())
            .map(|m| m.is_empty())
            .unwrap_or(false)
        {
            obj.remove("headers");
        }
    }
}

/// Normalize a proto3 JSON task object.
fn normalize_task(mut t: Json) -> Json {
    if let Some(obj) = t.as_object_mut() {
        obj.entry("version").or_insert(Json::from(0i32));
        obj.entry("resumes").or_insert(Json::Array(Vec::new()));
        for int_field in ["ttl", "attempt", "attemptCount", "nextRetryAt"] {
            if let Some(v) = obj.get_mut(int_field) {
                coerce_string_int64_in_place(v);
            }
        }
        if let Some(parked) = obj.get_mut("parked").and_then(Json::as_object_mut) {
            for int_field in ["dispatchCount", "lastDispatchAt"] {
                if let Some(v) = parked.get_mut(int_field) {
                    coerce_string_int64_in_place(v);
                }
            }
        }
    }
    t
}

/// Normalize a preload array of proto3 JSON promises.
fn normalize_preload(preload: Option<Json>) -> Vec<Json> {
    preload
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .map(normalize_promise)
        .collect()
}

/// Extract tags from a proto3 JSON promise, handling both camelCase and
/// snake_case field names the server may emit.
#[allow(dead_code)]
fn extract_tags(p: &Json) -> HashMap<String, String> {
    p.get("tags")
        .and_then(|t| t.as_object())
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

// ─── Unit tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::sync::Notify;

    async fn nats_stub() -> (String, Arc<Notify>, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind NATS stub");
        let address = listener.local_addr().expect("NATS stub address");
        let published = Arc::new(Notify::new());
        let published_by_server = published.clone();
        let task = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.expect("accept NATS client");
            let (read_half, mut write_half) = socket.into_split();
            let mut reader = BufReader::new(read_half);
            write_half
                .write_all(b"INFO {}\r\n")
                .await
                .expect("write NATS info");

            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).await.expect("read NATS op") == 0 {
                    break;
                }
                if line == "PING\r\n" {
                    write_half
                        .write_all(b"PONG\r\n")
                        .await
                        .expect("write NATS pong");
                } else if line.starts_with("HPUB ") {
                    published_by_server.notify_one();
                    break;
                }
            }
            std::future::pending::<()>().await;
        });
        (format!("nats://{address}"), published, task)
    }

    #[tokio::test]
    async fn connection_state_stays_connected_during_a_debug_request() {
        let (nats_url, published, server) = nats_stub().await;
        let network = Arc::new(ConnectNetwork::new(
            nats_url,
            "connection-state-test",
            "http://127.0.0.1:1",
        ));
        let request = serde_json::json!({
            "kind": "debug.slow",
            "head": {
                "corrId": "corr",
                "version": VERSION,
                "workflow:origin": "connection-state-test",
            },
            "data": {},
        })
        .to_string();
        let sending_network = network.clone();
        let send = tokio::spawn(async move { sending_network.send(request).await });

        tokio::time::timeout(Duration::from_secs(5), published.notified())
            .await
            .expect("debug request did not reach the NATS stub");
        assert_eq!(
            network.connection_state(),
            NetworkConnectionState::Connected
        );

        send.abort();
        server.abort();
    }

    // ── map_kind_to_endpoint ─────────────────────────────────────────────────

    #[test]
    fn endpoint_mapping_object() {
        for (kind, method) in [
            ("object.invoke", "InvokeObject"),
            ("object.get", "GetObject"),
            ("object.commit", "CommitObject"),
            ("object.turn", "TurnObject"),
            ("object.turn.commit", "CommitObjectTurn"),
        ] {
            assert_eq!(
                map_kind_to_endpoint(kind),
                Some(("ObjectService", method)),
                "{kind}"
            );
        }
    }

    #[test]
    fn endpoint_mapping_promise() {
        assert_eq!(
            map_kind_to_endpoint("promise.get"),
            Some(("PromiseService", "Get"))
        );
        assert_eq!(
            map_kind_to_endpoint("promise.create"),
            Some(("PromiseService", "Create"))
        );
        assert_eq!(
            map_kind_to_endpoint("promise.settle"),
            Some(("PromiseService", "Settle"))
        );
        assert_eq!(
            map_kind_to_endpoint("promise.register_callback"),
            Some(("PromiseService", "RegisterCallback"))
        );
        assert_eq!(
            map_kind_to_endpoint("promise.register_listener"),
            Some(("PromiseService", "RegisterListener"))
        );
    }

    #[test]
    fn endpoint_mapping_task() {
        assert_eq!(
            map_kind_to_endpoint("task.get"),
            Some(("TaskService", "Get"))
        );
        assert_eq!(
            map_kind_to_endpoint("task.create"),
            Some(("TaskService", "Create"))
        );
        assert_eq!(
            map_kind_to_endpoint("task.acquire"),
            Some(("TaskService", "Acquire"))
        );
        assert_eq!(
            map_kind_to_endpoint("task.release"),
            Some(("TaskService", "Release"))
        );
        assert_eq!(
            map_kind_to_endpoint("task.heartbeat"),
            Some(("TaskService", "Heartbeat"))
        );
        assert_eq!(
            map_kind_to_endpoint("task.fulfill"),
            Some(("TaskService", "Fulfill"))
        );
        assert_eq!(
            map_kind_to_endpoint("task.suspend"),
            Some(("TaskService", "Suspend"))
        );
        assert_eq!(
            map_kind_to_endpoint("task.fence"),
            Some(("TaskService", "Fence"))
        );
        assert_eq!(
            map_kind_to_endpoint("task.halt"),
            Some(("TaskService", "Halt"))
        );
        assert_eq!(
            map_kind_to_endpoint("task.continue"),
            Some(("TaskService", "Continue"))
        );
    }

    #[test]
    fn endpoint_mapping_schedule() {
        assert_eq!(
            map_kind_to_endpoint("schedule.get"),
            Some(("ScheduleService", "Get"))
        );
        assert_eq!(
            map_kind_to_endpoint("schedule.create"),
            Some(("ScheduleService", "Create"))
        );
        assert_eq!(
            map_kind_to_endpoint("schedule.delete"),
            Some(("ScheduleService", "Delete"))
        );
    }

    #[test]
    fn endpoint_mapping_worker() {
        assert_eq!(
            map_kind_to_endpoint("worker.announce"),
            Some(("WorkerService", "Announce"))
        );
    }

    #[test]
    fn endpoint_mapping_unknown_returns_none() {
        assert_eq!(map_kind_to_endpoint("debug.dump"), None);
        assert_eq!(map_kind_to_endpoint("unknown.thing"), None);
        assert_eq!(map_kind_to_endpoint(""), None);
    }

    // ── build_http_body ──────────────────────────────────────────────────────

    #[test]
    fn body_promise_get() {
        let data = serde_json::json!({ "id": "p-123" });
        let body = build_http_body("promise.get", "test-origin", data);
        assert_eq!(body["origin"], "test-origin");
        assert_eq!(body["id"], "p-123");
        assert!(body.get("journalLimit").is_none());
        let batch = build_http_body(
            "promise.get",
            "test-origin",
            serde_json::json!({"id": "root/0", "journalLimit": 32}),
        );
        assert_eq!(batch["journalLimit"], 32);
    }

    #[test]
    fn body_promise_create() {
        let data = serde_json::json!({
            "id": "p-1",
            "timeoutAt": 9999,
            "param": { "data": "abc" },
            "tags": { "k": "v" },
        });
        let body = build_http_body("promise.create", "o1", data);
        assert_eq!(body["id"], "p-1");
        assert_eq!(body["timeoutAt"], 9999);
        assert_eq!(body["param"]["data"], "abc");
        assert_eq!(body["tags"]["k"], "v");
        assert_eq!(body["origin"], "o1");
    }

    #[test]
    fn body_promise_settle() {
        let data = serde_json::json!({
            "id": "p-2",
            "state": "resolved",
            "value": { "data": "result" },
        });
        let body = build_http_body("promise.settle", "o1", data);
        assert_eq!(body["state"], "resolved");
        assert_eq!(body["value"]["data"], "result");
    }

    #[test]
    fn body_promise_register_callback() {
        let data = serde_json::json!({ "awaiter": "t-1", "awaited": "p-1" });
        let body = build_http_body("promise.register_callback", "o", data);
        assert_eq!(body["awaiter"], "t-1");
        assert_eq!(body["awaited"], "p-1");
    }

    #[test]
    fn body_promise_register_listener() {
        let data = serde_json::json!({ "awaited": "p-1", "address": "_INBOX.abc" });
        let body = build_http_body("promise.register_listener", "o", data);
        assert_eq!(body["awaited"], "p-1");
        assert_eq!(body["address"], "_INBOX.abc");
    }

    #[test]
    fn body_task_create_remaps_action() {
        let data = serde_json::json!({
            "pid": "pid1",
            "ttl": 30000,
            "action": {
                "kind": "promise.create",
                "head": { "corrId": "c1", "version": "2026-04-01", "workflow:origin": "o" },
                "data": {
                    "id": "p-1",
                    "timeoutAt": 12345,
                    "param": { "data": "x" },
                    "tags": { "workflow:fn": "step1" },
                },
            },
        });
        let body = build_http_body("task.create", "o", data);
        assert_eq!(body["pid"], "pid1");
        assert_eq!(body["ttl"], 30000);
        assert_eq!(body["action"]["promiseId"], "p-1");
        assert_eq!(body["action"]["promiseTimeoutAt"], 12345);
        assert_eq!(body["action"]["promiseParam"]["data"], "x");
        assert_eq!(body["action"]["promiseTags"]["workflow:fn"], "step1");
    }

    #[test]
    fn body_task_acquire() {
        let data = serde_json::json!({
            "id": "t-1",
            "version": 0,
            "pid": "pid1",
            "ttl": 30000,
        });
        let body = build_http_body("task.acquire", "o", data);
        assert_eq!(body["id"], "t-1");
        assert_eq!(body["version"], 0);
        assert_eq!(body["pid"], "pid1");
        assert_eq!(body["ttl"], 30000);
    }

    #[test]
    fn body_task_heartbeat_maps_tasks_array() {
        let data = serde_json::json!({
            "pid": "pid1",
            "tasks": [
                { "id": "t-1", "version": 1 },
                { "id": "t-2", "version": 2 },
            ],
        });
        let body = build_http_body("task.heartbeat", "o", data);
        assert_eq!(body["pid"], "pid1");
        let tasks = body["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0]["id"], "t-1");
        assert_eq!(tasks[1]["version"], 2);
    }

    #[test]
    fn body_task_fulfill_remaps_action() {
        let data = serde_json::json!({
            "id": "t-1",
            "version": 1,
            "action": {
                "kind": "promise.settle",
                "head": {},
                "data": {
                    "id": "t-1",
                    "state": "resolved",
                    "value": { "data": "result" },
                },
            },
        });
        let body = build_http_body("task.fulfill", "o", data);
        assert_eq!(body["id"], "t-1");
        assert_eq!(body["version"], 1);
        assert_eq!(body["action"]["promiseState"], "resolved");
        assert_eq!(body["action"]["promiseValue"]["data"], "result");
    }

    #[test]
    fn body_task_suspend_maps_callbacks() {
        let data = serde_json::json!({
            "id": "t-1",
            "version": 1,
            "actions": [
                {
                    "kind": "promise.register_callback",
                    "head": {},
                    "data": { "awaiter": "t-1", "awaited": "p-child" },
                },
            ],
        });
        let body = build_http_body("task.suspend", "o", data);
        assert_eq!(body["id"], "t-1");
        let callbacks = body["callbacks"].as_array().unwrap();
        assert_eq!(callbacks.len(), 1);
        assert_eq!(callbacks[0]["awaiter"], "t-1");
        assert_eq!(callbacks[0]["awaited"], "p-child");
    }

    #[test]
    fn safe_body_task_suspend_rejects_malformed_string_actions() {
        let data = serde_json::json!({
            "id": "t-1",
            "version": 1,
            "actions": ["not-json"],
        });

        assert!(build_http_body_safe("task.suspend", "o", data).is_err());
    }

    #[test]
    fn body_task_fence_promise_create() {
        let data = serde_json::json!({
            "id": "t-1",
            "version": 2,
            "action": {
                "kind": "promise.create",
                "head": {},
                "data": {
                    "id": "fence-p",
                    "timeoutAt": 5000,
                    "param": { "data": "q" },
                    "tags": {},
                },
            },
        });
        let body = build_http_body("task.fence", "o", data);
        assert_eq!(body["action"]["kind"], "TASK_FENCE_KIND_PROMISE_CREATE");
        assert_eq!(body["action"]["promiseId"], "fence-p");
        assert_eq!(body["action"]["promiseTimeoutAt"], 5000);
    }

    #[test]
    fn body_task_fence_promise_settle() {
        let data = serde_json::json!({
            "id": "t-1",
            "version": 2,
            "action": {
                "kind": "promise.settle",
                "head": {},
                "data": {
                    "id": "fence-p",
                    "state": "resolved",
                    "value": { "data": "r" },
                },
            },
        });
        let body = build_http_body("task.fence", "o", data);
        assert_eq!(body["action"]["kind"], "TASK_FENCE_KIND_PROMISE_SETTLE");
        assert_eq!(body["action"]["promiseId"], "fence-p");
        assert_eq!(body["action"]["promiseState"], "resolved");
    }

    // ── reconstruct_response ─────────────────────────────────────────────────

    fn make_promise_body(id: &str) -> Json {
        serde_json::json!({
            "id": id,
            "state": "pending",
            "param": { "data": "", "headers": {} },
            "value": { "data": "", "headers": {} },
            "tags": {},
            "timeoutAt": 0,
            "createdAt": 0,
        })
    }

    #[test]
    fn reconstruct_promise_get_200() {
        let body = serde_json::json!({ "promise": make_promise_body("p-1") });
        let env = reconstruct_response("promise.get", "corr-1", 200, body);
        assert_eq!(env["head"]["corrId"], "corr-1");
        assert_eq!(env["head"]["status"], 200);
        assert_eq!(env["data"]["promise"]["id"], "p-1");
        assert!(env["data"].get("journalTail").is_none());
        // empty data and headers should be normalized away
        assert!(env["data"]["promise"]["param"].get("data").is_none());
        assert!(env["data"]["promise"]["param"].get("headers").is_none());
    }

    #[test]
    fn reconstruct_journal_tail_normalizes_each_promise_without_dropping_entries() {
        let mut child = make_promise_body("root/10");
        child["createdAt"] = Json::from("123");
        let mut body = serde_json::json!({
            "promise": make_promise_body("root/9"),
            "journalTail": [child, null],
            "journalComplete": true
        });
        let data = build_response_data("promise.get", "c", &body);
        assert_eq!(data["journalTail"][0], normalize_promise(child));
        assert_eq!(data["journalTail"][0]["createdAt"], 123);
        assert_eq!(data["journalTail"].as_array().unwrap().len(), 2);
        assert!(data["journalTail"][1].is_null());
        assert_eq!(data["journalComplete"], true);
        body["journalTail"] = Json::from("invalid");
        let data = build_response_data("promise.get", "c", &body);
        assert_eq!(data["journalTail"], "invalid");
    }

    #[test]
    fn reconstruct_search_accepts_string_inventory_numbers() {
        let body = serde_json::json!({
            "promises": [],
            "inventoryToken": "token",
            "inventoryRevision": "7",
            "inventoryCount": "0",
            "inventoryComplete": true
        });
        let data = build_response_data("promise.search", "c", &body);
        assert_eq!(data["inventoryToken"], "token");
        assert_eq!(data["inventoryRevision"], "7");
        assert_eq!(data["inventoryCount"], "0");
        assert_eq!(data["inventoryComplete"], true);
    }

    #[test]
    fn reconstruct_error_not_found() {
        let body = serde_json::json!({ "code": "not_found", "message": "not found" });
        let env = reconstruct_response("promise.get", "corr-2", 404, body);
        assert_eq!(env["head"]["status"], 404);
        assert_eq!(env["data"], "not found");
    }

    #[test]
    fn connect_gone_detail_restores_410_on_http_400() {
        let mut body = serde_json::json!({
            "code": "failed_precondition",
            "message": "opaque",
            "details": [{"type": "durable_nats.v1.GoneErrorDetail", "value": ""}],
        });
        validate_connect_error(&body, 400).expect("Connect failed_precondition is HTTP 400");
        let env = reconstruct_response("promise.get", "c", 400, body.clone());
        assert_eq!(env["head"]["status"], 410);
        assert_eq!(env["data"], "opaque");

        body["details"][0]["value"] = serde_json::json!("bad");
        assert!(validate_connect_error(&body, 400).is_err());
        let env = reconstruct_response("promise.get", "c", 400, body);
        assert_eq!(env["head"]["status"], 422);
    }

    #[test]
    fn reconstruct_error_code_mapping() {
        let cases = vec![
            ("invalid_argument", 400),
            ("not_found", 404),
            ("already_exists", 409),
            ("failed_precondition", 422),
            ("permission_denied", 403),
            ("unimplemented", 501),
            ("unavailable", 503),
            ("internal", 500),
        ];
        for (code, expected_status) in cases {
            let body = serde_json::json!({ "code": code, "message": "err" });
            let env = reconstruct_response("promise.get", "c", 400, body);
            assert_eq!(env["head"]["status"], expected_status, "code={code}");
        }
    }

    #[test]
    fn reconstruct_task_acquire_includes_preload() {
        let body = serde_json::json!({
            "task": {
                "id": "t-1",
                "state": "acquired",
                "version": 1,
                "resumes": [],
            },
            "promise": make_promise_body("p-1"),
            "preload": [make_promise_body("p-child")],
        });
        let env = reconstruct_response("task.acquire", "c", 200, body);
        assert_eq!(env["data"]["task"]["id"], "t-1");
        assert_eq!(env["data"]["promise"]["id"], "p-1");
        let preload = env["data"]["preload"].as_array().unwrap();
        assert_eq!(preload.len(), 1);
        assert_eq!(preload[0]["id"], "p-child");
    }

    #[test]
    fn reconstruct_task_suspend_300_with_preload() {
        let body = serde_json::json!({
            "status": 300,
            "preload": [make_promise_body("sib-1")],
        });
        let env = reconstruct_response("task.suspend", "c", 200, body);
        assert_eq!(env["head"]["status"], 300);
        let preload = env["data"]["preload"].as_array().unwrap();
        assert_eq!(preload.len(), 1);
    }

    #[test]
    fn reconstruct_task_fence() {
        let body = serde_json::json!({
            "status": 200,
            "actionStatus": 200,
            "actionPromise": make_promise_body("fence-p"),
            "preload": [],
        });
        let env = reconstruct_response("task.fence", "c", 200, body);
        assert_eq!(env["head"]["status"], 200);
        let action = &env["data"]["action"];
        assert_eq!(action["head"]["status"], 200);
        assert_eq!(action["data"]["promise"]["id"], "fence-p");
    }

    #[test]
    fn reconstruct_task_release_empty_data() {
        let body = serde_json::json!({ "status": 200 });
        let env = reconstruct_response("task.release", "c", 200, body);
        assert_eq!(env["head"]["status"], 200);
        assert_eq!(env["data"], serde_json::json!({}));
    }

    #[test]
    fn reconstruct_schedule_create() {
        let body = serde_json::json!({
            "schedule": {
                "id": "s-1",
                "cron": "* * * * *",
                "promiseId": "p-{ts}",
                "promiseTimeout": 9999,
                "promiseParam": { "data": "", "headers": {} },
                "promiseTags": {},
                "createdAt": 0,
                "nextRunAt": 60000,
            }
        });
        let env = reconstruct_response("schedule.create", "c", 200, body);
        assert_eq!(env["data"]["schedule"]["id"], "s-1");
    }

    #[test]
    fn normalize_value_strips_empty_data_and_headers() {
        let mut v = serde_json::json!({ "data": "", "headers": {} });
        normalize_value_in_place(&mut v);
        assert!(v.get("data").is_none(), "data should be stripped");
        assert!(v.get("headers").is_none(), "headers should be stripped");
    }

    #[test]
    fn normalize_value_keeps_nonempty_data() {
        let mut v = serde_json::json!({ "data": "abc", "headers": {} });
        normalize_value_in_place(&mut v);
        assert_eq!(v["data"], "abc");
        assert!(v.get("headers").is_none());
    }

    #[test]
    fn normalize_task_defaults_version_and_resumes() {
        let t = serde_json::json!({ "id": "t", "state": "pending" });
        let nt = normalize_task(t);
        assert_eq!(nt["version"], 0);
        assert_eq!(nt["resumes"], serde_json::json!([]));
    }

    #[test]
    fn normalize_promise_coerces_string_int64_fields() {
        let p = serde_json::json!({
            "id": "p",
            "state": "pending",
            "param": { "data": "", "headers": {} },
            "value": { "data": "", "headers": {} },
            "tags": {},
            "timeoutAt": "9223372036854775807",
            "createdAt": "1783371283210",
        });
        let np = normalize_promise(p);
        assert_eq!(np["timeoutAt"], 9223372036854775807_i64);
        assert_eq!(np["createdAt"], 1783371283210_i64);
    }

    #[test]
    fn coerce_string_int64_converts_string_to_number() {
        let mut v = serde_json::json!("12345");
        coerce_string_int64_in_place(&mut v);
        assert_eq!(v, serde_json::json!(12345));
    }

    #[test]
    fn coerce_string_int64_leaves_number_unchanged() {
        let mut v = serde_json::json!(12345);
        coerce_string_int64_in_place(&mut v);
        assert_eq!(v, serde_json::json!(12345));
    }

    #[test]
    fn endpoint_mapping_signal() {
        assert_eq!(
            map_kind_to_endpoint("signal.send"),
            Some(("SignalService", "Send"))
        );
        assert_eq!(
            map_kind_to_endpoint("signal.receive"),
            Some(("SignalService", "Receive"))
        );
        assert_eq!(
            map_kind_to_endpoint("signal.bind"),
            Some(("SignalService", "Bind"))
        );
        assert_eq!(
            map_kind_to_endpoint("signal.receipt"),
            Some(("SignalService", "Receipt"))
        );
        assert_eq!(
            map_kind_to_endpoint("signal.close"),
            Some(("SignalService", "Close"))
        );
    }

    #[test]
    fn signal_http_bodies_cover_all_operations() {
        let send = build_http_body(
            "signal.send",
            "origin",
            serde_json::json!({
                "inbox": "inbox",
                "signal": "approval",
                "messageId": "m-1",
                "payload": {"data": "aGk="},
                "timeoutAt": 123,
                "generation": 2,
                "inboxCapacity": 16,
                "signalCapacity": 8,
            }),
        );
        assert_eq!(
            send,
            serde_json::json!({
                "origin": "origin",
                "inbox": "inbox",
                "signal": "approval",
                "messageId": "m-1",
                "payload": {"data": "aGk="},
                "timeoutAt": 123,
                "generation": 2,
                "inboxCapacity": 16,
                "signalCapacity": 8,
            })
        );

        let receive = build_http_body(
            "signal.receive",
            "origin",
            serde_json::json!({
                "inbox": "inbox",
                "signal": "approval",
                "taskId": "task-a",
                "version": 3,
                "generation": 2,
                "cursor": 7,
                "wait": true,
            }),
        );
        assert_eq!(
            receive,
            serde_json::json!({
                "origin": "origin",
                "inbox": "inbox",
                "signal": "approval",
                "taskId": "task-a",
                "version": 3,
                "generation": 2,
                "cursor": 7,
                "wait": true,
            })
        );

        assert_eq!(
            build_http_body(
                "signal.bind",
                "origin",
                serde_json::json!({"inbox": "inbox", "generation": 2, "taskId": "task-b"})
            ),
            serde_json::json!({
                "origin": "origin",
                "inbox": "inbox",
                "generation": 2,
                "taskId": "task-b",
            })
        );
        assert_eq!(
            build_http_body(
                "signal.receipt",
                "origin",
                serde_json::json!({"inbox": "inbox", "signal": "approval", "messageId": "m-1"})
            ),
            serde_json::json!({
                "origin": "origin",
                "inbox": "inbox",
                "signal": "approval",
                "messageId": "m-1",
            })
        );
        assert_eq!(
            build_http_body(
                "signal.close",
                "origin",
                serde_json::json!({"inbox": "inbox"})
            ),
            serde_json::json!({"origin": "origin", "inbox": "inbox"})
        );
    }

    #[test]
    fn signal_http_body_omits_absent_optional_fields() {
        let body = build_http_body(
            "signal.send",
            "origin",
            serde_json::json!({
                "inbox": "inbox",
                "signal": "approval",
                "messageId": "m-1",
                "payload": {},
            }),
        );
        assert!(body.get("timeoutAt").is_none());
        assert!(body.get("generation").is_none());
        assert!(body.get("inboxCapacity").is_none());
        assert!(body.get("signalCapacity").is_none());

        let body = build_http_body(
            "signal.receive",
            "origin",
            serde_json::json!({"inbox": "inbox", "signal": "approval"}),
        );
        assert_eq!(body["cursor"], 0);
        assert_eq!(body["wait"], false);
        assert!(body.get("taskId").is_none());
        assert!(body.get("version").is_none());
        assert!(body.get("generation").is_none());
    }

    #[test]
    fn signal_response_data_normalizes_proto_int64_fields() {
        let send = build_response_data(
            "signal.send",
            "c",
            &serde_json::json!({
                "receipt": {
                    "inbox": "inbox",
                    "signal": "approval",
                    "messageId": "m-1",
                    "sequence": "1",
                    "state": "accepted",
                    "payloadHash": "hash",
                    "timeoutAt": "1700",
                    "acceptedAt": "123",
                    "deliveryCount": "0",
                    "generation": "2",
                },
                "duplicate": false,
                "activeGeneration": "2",
            }),
        );
        assert_eq!(send["receipt"]["sequence"], 1);
        assert_eq!(send["receipt"]["timeoutAt"], 1700);
        assert_eq!(send["receipt"]["acceptedAt"], 123);
        assert_eq!(send["receipt"]["deliveryCount"], 0);
        assert_eq!(send["receipt"]["generation"], 2);
        assert_eq!(send["activeGeneration"], 2);

        let receive = build_response_data(
            "signal.receive",
            "c",
            &serde_json::json!({
                "message": {
                    "receipt": {
                        "inbox": "inbox",
                        "signal": "approval",
                        "messageId": "m-1",
                        "sequence": "1",
                        "state": "delivered",
                        "payloadHash": "hash",
                        "acceptedAt": "123",
                        "deliveredAt": "124",
                        "deliveryCount": "1",
                        "generation": "2",
                    },
                    "payload": {"data": "aGk=", "headers": {}},
                },
                "waiting": false,
                "replay": false,
                "activeGeneration": "2",
            }),
        );
        assert_eq!(receive["message"]["sequence"], 1);
        assert_eq!(receive["message"]["deliveredAt"], 124);
        assert_eq!(
            receive["message"]["payload"],
            serde_json::json!({"data": "aGk="})
        );
        assert_eq!(receive["activeGeneration"], 2);

        let compacted = build_response_data(
            "signal.receive",
            "c",
            &serde_json::json!({
                "message": null,
                "receipt": {
                    "inbox": "inbox",
                    "signal": "approval",
                    "messageId": "m-1",
                    "sequence": "1",
                    "state": "accepted",
                    "payloadHash": "hash",
                    "acceptedAt": "123",
                    "deliveryCount": "0",
                    "generation": "2",
                },
                "compacted": true,
                "replay": true,
                "activeGeneration": "2",
            }),
        );
        assert_eq!(compacted["compacted"], true);
        assert_eq!(compacted["receipt"]["sequence"], 1);
        assert!(compacted["message"].is_null());
    }

    #[test]
    fn signal_connect_errors_keep_the_engine_data_code() {
        let expired = reconstruct_response(
            "signal.send",
            "c",
            400,
            serde_json::json!({
                "code": "failed_precondition",
                "message": "signal.send failed: expired: deadline passed",
            }),
        );
        assert_eq!(expired["head"]["status"], 410);
        assert_eq!(expired["data"]["code"], "expired");

        let closed = reconstruct_response(
            "signal.bind",
            "c",
            409,
            serde_json::json!({
                "code": "already_exists",
                "message": "signal.bind failed: generation_closed: generation is not active",
            }),
        );
        assert_eq!(closed["head"]["status"], 409);
        assert_eq!(closed["data"]["code"], "generation_closed");

        let full = reconstruct_response(
            "signal.send",
            "c",
            429,
            serde_json::json!({
                "code": "resource_exhausted",
                "message": "signal.send failed: inbox_full: full",
            }),
        );
        assert_eq!(full["head"]["status"], 429);
        assert_eq!(full["data"]["code"], "inbox_full");
    }

    #[test]
    fn signal_connect_error_validation_uses_connect_http_statuses() {
        validate_signal_connect_error(
            &serde_json::json!({"code": "failed_precondition", "message": "expired"}),
            400,
        )
        .expect("failed_precondition is HTTP 400");
        validate_signal_connect_error(
            &serde_json::json!({"code": "resource_exhausted", "message": "full"}),
            429,
        )
        .expect("resource_exhausted is HTTP 429");
        assert!(validate_signal_connect_error(
            &serde_json::json!({"code": "failed_precondition", "message": "expired"}),
            422
        )
        .is_err());
    }

    #[test]
    fn endpoint_mapping_cancellation() {
        assert_eq!(
            map_kind_to_endpoint("cancel.request"),
            Some(("CancelService", "Request"))
        );
        assert_eq!(
            map_kind_to_endpoint("cancel.get"),
            Some(("CancelService", "Get"))
        );
        assert_eq!(
            map_kind_to_endpoint("cancel.ack"),
            Some(("CancelService", "Ack"))
        );
        assert_eq!(
            map_kind_to_endpoint("cancel.reconcile"),
            Some(("CancelService", "Reconcile"))
        );
    }

    #[test]
    fn cancel_http_bodies_cover_all_operations() {
        let request = build_http_body(
            "cancel.request",
            "origin",
            serde_json::json!({
                "id": "run",
                "cancelId": "cancel",
                "reason": {"version": 1, "code": "stop", "detail": "detail"},
                "requester": "alice",
            }),
        );
        assert_eq!(request["origin"], "origin");
        assert_eq!(request["cancelId"], "cancel");
        assert_eq!(request["reason"]["version"], 1);
        assert_eq!(request["requester"], "alice");

        let without_requester = build_http_body(
            "cancel.request",
            "origin",
            serde_json::json!({
                "id": "run",
                "cancelId": "cancel",
                "reason": {"version": 1, "code": "stop", "detail": ""},
            }),
        );
        assert!(without_requester.get("requester").is_none());

        let get = build_http_body("cancel.get", "origin", serde_json::json!({"id": "run"}));
        assert_eq!(get["id"], "run");

        let ack = build_http_body(
            "cancel.ack",
            "origin",
            serde_json::json!({
                "id": "run",
                "pid": "pid",
                "version": 1,
                "effect": {"certainty": "none"},
                "cleanup": {"outcome": "completed"},
            }),
        );
        assert_eq!(ack["cleanup"]["outcome"], "completed");

        let reconcile = build_http_body(
            "cancel.reconcile",
            "origin",
            serde_json::json!({
                "id": "run",
                "outcome": "no_effect",
                "evidence": "none",
            }),
        );
        assert_eq!(reconcile["outcome"], "no_effect");
    }

    #[test]
    fn cancel_response_data_normalizes_proto_int64_fields() {
        let body = serde_json::json!({
            "cancellation": {
                "id": "run",
                "cancelId": "cancel",
                "rootId": "run",
                "rootCancelId": "cancel",
                "stage": "accepted",
                "winner": "canceled",
                "reason": {
                    "version": 1,
                    "code": "stop",
                    "detail": "",
                    "requesterAuthenticated": false,
                    "requestedAt": "123",
                },
                "effect": {"certainty": "none"},
                "acceptedAt": "123",
                "rootState": "rejected_canceled",
                "intentDigest": "digest",
            },
            "promise": {
                "id": "run",
                "state": "rejected_canceled",
                "param": {},
                "value": {},
                "tags": {},
                "timeoutAt": "123",
                "createdAt": "123",
            },
            "created": true,
        });
        let data = build_response_data("cancel.request", "corr", &body);
        assert_eq!(data["created"], true);
        assert_eq!(data["cancellation"]["acceptedAt"], 123);
        assert_eq!(data["cancellation"]["reason"]["requestedAt"], 123);
        assert_eq!(data["promise"]["timeoutAt"], 123);

        let heartbeat = build_response_data(
            "task.heartbeat",
            "corr",
            &serde_json::json!({
                "cancellations": [{
                    "id": "run",
                    "cancelId": "cancel",
                    "stage": "worker_observed",
                    "reason": {"version": 1, "code": "stop", "detail": "", "requestedAt": "123"},
                    "lease": {"pid": "pid", "version": 1},
                    "effect": {"certainty": "unknown"},
                    "acceptedAt": "123",
                }],
            }),
        );
        assert_eq!(heartbeat["cancellations"][0]["acceptedAt"], 123);
        assert_eq!(heartbeat["cancellations"][0]["reason"]["requestedAt"], 123);
    }

    #[test]
    fn cancel_connect_errors_keep_the_engine_data_code() {
        for (kind, code, status) in [
            ("cancel.request", "cancel_id_conflict", 409),
            ("cancel.get", "not_found", 404),
            ("cancel.ack", "not_acquired", 409),
            ("cancel.reconcile", "reconcile_conflict", 409),
            ("promise.create", "parent_canceled", 409),
        ] {
            let response = reconstruct_response(
                kind,
                "corr",
                status,
                serde_json::json!({
                    "code": if status == 404 { "not_found" } else if status == 400 { "invalid_argument" } else { "already_exists" },
                    "message": format!("{kind} failed: {code}: detail"),
                }),
            );
            assert_eq!(response["head"]["status"], status);
            assert_eq!(response["data"]["code"], code);
        }
    }

    fn push_proto_varint(mut value: u64, out: &mut Vec<u8>) {
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if value == 0 {
                return;
            }
        }
    }

    fn push_proto_bytes(field: u32, value: &[u8], out: &mut Vec<u8>) {
        push_proto_varint(u64::from(field << 3 | 2), out);
        push_proto_varint(value.len() as u64, out);
        out.extend_from_slice(value);
    }

    fn push_proto_string(field: u32, value: &str, out: &mut Vec<u8>) {
        push_proto_bytes(field, value.as_bytes(), out);
    }

    fn push_proto_u64(field: u32, value: u64, out: &mut Vec<u8>) {
        push_proto_varint(u64::from(field << 3), out);
        push_proto_varint(value, out);
    }

    fn typed_signal_detail_value() -> String {
        use base64::Engine as _;

        let mut receipt = Vec::new();
        push_proto_string(1, "inbox", &mut receipt);
        push_proto_string(2, "approval", &mut receipt);
        push_proto_string(3, "m-1", &mut receipt);
        push_proto_u64(4, 7, &mut receipt);
        push_proto_string(5, "accepted", &mut receipt);
        push_proto_string(6, "hash", &mut receipt);
        push_proto_u64(7, 1700, &mut receipt);
        push_proto_u64(8, 123, &mut receipt);
        push_proto_u64(10, 0, &mut receipt);
        push_proto_u64(11, 2, &mut receipt);

        let mut detail = Vec::new();
        push_proto_string(1, "conflict", &mut detail);
        push_proto_string(2, "different payload", &mut detail);
        push_proto_bytes(3, &receipt, &mut detail);
        push_proto_u64(4, 1, &mut detail);
        push_proto_u64(5, 3, &mut detail);
        push_proto_string(6, "task-a", &mut detail);
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(detail)
    }

    #[test]
    fn signal_connect_error_prefers_typed_detail_value() {
        let response = reconstruct_response(
            "signal.send",
            "c",
            409,
            serde_json::json!({
                "code": "already_exists",
                "message": "this formatted message must not be needed",
                "details": [{
                    "type": "durable_nats.v1.SignalErrorDetail",
                    "value": typed_signal_detail_value(),
                }],
            }),
        );

        assert_eq!(response["head"]["status"], 409);
        assert_eq!(response["data"]["code"], "conflict");
        assert_eq!(response["data"]["message"], "different payload");
        assert_eq!(response["data"]["receipt"]["messageId"], "m-1");
        assert_eq!(response["data"]["receipt"]["sequence"], 7);
        assert_eq!(response["data"]["receipt"]["timeoutAt"], 1700);
        assert_eq!(response["data"]["receipt"]["acceptedAt"], 123);
        assert_eq!(response["data"]["retryable"], true);
        assert_eq!(response["data"]["activeGeneration"], 3);
        assert_eq!(response["data"]["taskId"], "task-a");
    }

    #[test]
    fn signal_connect_error_prefers_structured_debug_over_message() {
        let response = reconstruct_response(
            "signal.send",
            "c",
            429,
            serde_json::json!({
                "code": "resource_exhausted",
                "message": "this formatted message must not be needed",
                "details": [{
                    "type": "type.googleapis.com/durable_nats.v1.SignalErrorDetail",
                    "debug": {
                        "code": "inbox_full",
                        "message": "full",
                        "retryable": true,
                        "activeGeneration": 2,
                    },
                }],
            }),
        );

        assert_eq!(response["head"]["status"], 429);
        assert_eq!(
            response["data"],
            serde_json::json!({
                "code": "inbox_full",
                "message": "full",
                "retryable": true,
                "activeGeneration": 2,
            })
        );
    }

    #[test]
    fn signal_details_do_not_change_unrelated_error_mapping() {
        let response = reconstruct_response(
            "promise.get",
            "c",
            409,
            serde_json::json!({
                "code": "already_exists",
                "message": "plain error",
                "details": [{
                    "type": "durable_nats.v1.SignalErrorDetail",
                    "debug": {"code": "conflict", "message": "wrong operation"},
                }],
            }),
        );

        assert_eq!(response["head"]["status"], 409);
        assert_eq!(response["data"], "plain error");
    }

    #[test]
    fn signal_detail_code_must_match_the_connect_http_status() {
        let response = reconstruct_response(
            "signal.send",
            "c",
            500,
            serde_json::json!({
                "code": "internal",
                "message": "internal failure",
                "details": [{
                    "type": "durable_nats.v1.SignalErrorDetail",
                    "debug": {"code": "conflict", "message": "wrong status"},
                }],
            }),
        );

        assert_eq!(response["head"]["status"], 500);
        assert_eq!(response["data"], "internal failure");
    }
}
