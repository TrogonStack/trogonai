//! Connect-RPC HTTP adapter for the shared durable request executor.
use std::net::SocketAddr;
use std::sync::Arc;

use connectrpc::{
    ConnectError, ErrorCode, ErrorDetail, RequestContext, Response, Router, ServiceRequest,
};

use crate::pipeline::{NatsIo, RequestExecutor};

mod objects;

use super::bridge::{
    cancellation_notice_to_proto, cancellation_to_proto, compensation_to_proto, extract_cursor,
    extract_data, extract_error_message, extract_inventory_complete, extract_inventory_count,
    extract_inventory_revision, extract_inventory_token, extract_preload, extract_promise,
    extract_promises, extract_schedules, extract_status, extract_tasks, make_req,
    proto_to_internal_tags, proto_to_internal_value, signal_delivery_to_proto,
    signal_receipt_to_proto, stored_promise_to_proto, stored_schedule_to_proto,
    stored_task_to_proto,
};
use super::proto::durable_nats::v1::{
    CancelService, CancelServiceAckRequest, CancelServiceAckResponse, CancelServiceExt,
    CancelServiceGetRequest, CancelServiceGetResponse, CancelServiceReconcileRequest,
    CancelServiceReconcileResponse, CancelServiceRequestRequest, CancelServiceRequestResponse,
    CancellationNotice, CompensationService, CompensationServiceBeginRequest,
    CompensationServiceBeginResponse, CompensationServiceExt, CompensationServiceGetRequest,
    CompensationServiceGetResponse, CompensationServiceOpenInterventionRequest,
    CompensationServiceOpenInterventionResponse, CompensationServiceReportActionRequest,
    CompensationServiceReportActionResponse, CompensationServiceResolveRequest,
    CompensationServiceResolveResponse, EngineService, EngineServiceExt, EngineServiceInfoRequest,
    EngineServiceInfoResponse, HeartbeatItem, PromiseService, PromiseServiceCreateRequest,
    PromiseServiceCreateResponse, PromiseServiceExt, PromiseServiceGetRequest,
    PromiseServiceGetResponse, PromiseServiceRegisterCallbackRequest,
    PromiseServiceRegisterCallbackResponse, PromiseServiceRegisterListenerRequest,
    PromiseServiceRegisterListenerResponse, PromiseServiceSearchRequest,
    PromiseServiceSearchResponse, PromiseServiceSettleRequest, PromiseServiceSettleResponse,
    ScheduleService, ScheduleServiceCreateRequest, ScheduleServiceCreateResponse,
    ScheduleServiceDeleteRequest, ScheduleServiceDeleteResponse, ScheduleServiceExt,
    ScheduleServiceGetRequest, ScheduleServiceGetResponse, ScheduleServiceSearchRequest,
    ScheduleServiceSearchResponse, SignalDelivery, SignalErrorDetail, SignalReceipt, SignalService,
    SignalServiceBindRequest, SignalServiceBindResponse, SignalServiceCloseRequest,
    SignalServiceCloseResponse, SignalServiceExt, SignalServiceReceiptRequest,
    SignalServiceReceiptResponse, SignalServiceReceiveRequest, SignalServiceReceiveResponse,
    SignalServiceSendRequest, SignalServiceSendResponse, TaskCreateAction, TaskFenceKind,
    TaskService, TaskServiceAcquireRequest, TaskServiceAcquireResponse, TaskServiceContinueRequest,
    TaskServiceContinueResponse, TaskServiceCreateRequest, TaskServiceCreateResponse,
    TaskServiceExt, TaskServiceFenceRequest, TaskServiceFenceResponse, TaskServiceFulfillRequest,
    TaskServiceFulfillResponse, TaskServiceGetRequest, TaskServiceGetResponse,
    TaskServiceHaltRequest, TaskServiceHaltResponse, TaskServiceHeartbeatRequest,
    TaskServiceHeartbeatResponse, TaskServiceReleaseRequest, TaskServiceReleaseResponse,
    TaskServiceSearchRequest, TaskServiceSearchResponse, TaskServiceSuspendRequest,
    TaskServiceSuspendResponse, WorkerService, WorkerServiceAnnounceRequest,
    WorkerServiceAnnounceResponse, WorkerServiceExt,
};
use super::proto::durable_nats::v1::{GoneErrorDetail, ObjectServiceExt};

// ---- Shared application state ----

#[derive(Clone)]
pub struct ConnectState {
    pub nc: async_nats::Client,
    pub js: async_nats::jetstream::Context,
    pub kv: async_nats::jetstream::kv::Store,
    /// Shared with the NATS transport so both doors defer outbox publishing
    /// while debug mode is active.
    pub debug_mode: crate::debug::DebugMode,
    /// Task retry interval in milliseconds, shared with the NATS transport
    /// via the same `--retry-ttl` CLI flag.
    pub retry_ttl: i64,
    /// Maximum time one task acquisition may keep ownership through
    /// heartbeats, shared with the NATS transport via the same CLI flag.
    pub task_execution_limit: Option<i64>,
}

struct RouterState {
    config: ConnectState,
    executor: RequestExecutor,
}

/// Runs the shared execution pipeline with the HTTP transport's options and
/// maps its outcome to Connect-RPC errors.
async fn cas_dispatch(
    router: &RouterState,
    origin: &str,
    req: &crate::protocol::RawRequest,
) -> Result<Vec<u8>, ConnectError> {
    let state = &router.config;
    let clock = crate::clock::ServerClock::process();
    let recovery = crate::recovery::OutboxRecovery::process();
    let resp = router
        .executor
        .execute(
            NatsIo {
                nc: &state.nc,
                js: &state.js,
                kv: &state.kv,
            },
            origin,
            req,
            crate::pipeline::ExecuteOptions {
                now: 0,
                headers: None,
                debug: false,
                publish_outbox: !state.debug_mode.is_active(),
                server_url: "",
                retry_ttl: state.retry_ttl,
                clock: &clock,
                recovery: &recovery,
            },
            state.task_execution_limit,
            crate::events::Transport::ConnectRpc,
        )
        .await
        .map_err(|e| match e {
            crate::pipeline::ExecuteError::CasExhausted
            | crate::pipeline::ExecuteError::ClockUnavailable => {
                ConnectError::new(ErrorCode::Unavailable, e.to_string())
            }
            crate::pipeline::ExecuteError::StateTooLarge { .. } => {
                ConnectError::new(ErrorCode::InvalidArgument, e.to_string())
            }
            _ => ConnectError::new(ErrorCode::Internal, e.to_string()),
        })?;

    resp.ok_or_else(|| ConnectError::new(ErrorCode::Internal, "no response".to_owned()))
}

fn rpc_error_code(status: i32) -> ErrorCode {
    match status {
        400 => ErrorCode::InvalidArgument,
        404 => ErrorCode::NotFound,
        409 => ErrorCode::AlreadyExists,
        410 | 422 => ErrorCode::FailedPrecondition,
        403 => ErrorCode::PermissionDenied,
        501 => ErrorCode::Unimplemented,
        429 => ErrorCode::ResourceExhausted,
        _ => ErrorCode::Internal,
    }
}

fn status_to_rpc_error(status: i32, msg: &str) -> ConnectError {
    let error = ConnectError::new(rpc_error_code(status), msg.to_owned());
    if status == 410 {
        return error.with_detail(ErrorDetail::from_message(
            "durable_nats.v1.GoneErrorDetail",
            &GoneErrorDetail::default(),
        ));
    }
    error
}

const SIGNAL_ERROR_DETAIL_TYPE: &str = "durable_nats.v1.SignalErrorDetail";

/// Maps a signal refusal to a Connect error. The message keeps the historical
/// `"{operation} failed: {code}: {message}"` form for older SDKs, while the
/// typed detail carries the same structured fields as the NATS reply.
fn signal_to_rpc_error(resp: &[u8], operation: &str) -> ConnectError {
    let status = extract_status(resp);
    let mut error = ConnectError::new(
        rpc_error_code(status),
        extract_error_message(resp, &format!("{operation} failed")),
    );
    if let Some(detail) = signal_error_detail(resp) {
        error = error.with_detail(detail);
    }
    error
}

fn signal_error_detail(resp: &[u8]) -> Option<ErrorDetail> {
    let response: serde_json::Value = serde_json::from_slice(resp).ok()?;
    let data = response.get("data")?.as_object()?;
    let code = data.get("code")?.as_str()?;
    if code.is_empty() {
        return None;
    }

    let mut detail = SignalErrorDetail {
        code: code.to_owned(),
        message: data
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        ..Default::default()
    };
    if let Some(receipt) = data
        .get("receipt")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
    {
        detail.receipt = buffa::MessageField::some(signal_receipt_to_proto(&receipt));
    }
    if let Some(retryable) = data.get("retryable").and_then(serde_json::Value::as_bool) {
        detail.retryable = Some(retryable);
    }
    if let Some(active_generation) = data
        .get("activeGeneration")
        .and_then(serde_json::Value::as_u64)
    {
        detail.active_generation = Some(active_generation);
    }
    if let Some(task_id) = data.get("taskId").and_then(serde_json::Value::as_str) {
        detail.task_id = task_id.to_owned();
    }

    let mut error_detail = ErrorDetail::from_message(SIGNAL_ERROR_DETAIL_TYPE, &detail);
    error_detail.debug = Some(serde_json::Value::Object(data.clone()));
    Some(error_detail)
}

// ---- Service impls ----

struct PromiseServiceImpl {
    state: Arc<RouterState>,
}

struct TaskServiceImpl {
    state: Arc<RouterState>,
}

struct ScheduleServiceImpl {
    state: Arc<RouterState>,
}

struct EngineServiceImpl;

// ---- PromiseService implementation ----

#[allow(refining_impl_trait, clippy::needless_lifetimes)]
impl PromiseService for PromiseServiceImpl {
    async fn get<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, PromiseServiceGetRequest>,
    ) -> connectrpc::ServiceResult<PromiseServiceGetResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let mut data = serde_json::json!({ "id": req.id });
        if req.journal_limit != 0 {
            data["journalLimit"] = req.journal_limit.into();
        }
        let raw = make_req("promise.get", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "promise.get failed"),
            ));
        }
        let reply = super::bridge::promise_get_response(&resp).map_err(|_| {
            ConnectError::new(
                ErrorCode::Internal,
                "invalid promise.get response".to_owned(),
            )
        })?;
        Response::ok(reply)
    }

    async fn create<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, PromiseServiceCreateRequest>,
    ) -> connectrpc::ServiceResult<PromiseServiceCreateResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let param = proto_to_internal_value(req.param.into_option());
        let tags = proto_to_internal_tags(req.tags);
        let data = serde_json::json!({
            "id": req.id,
            "timeoutAt": req.timeout_at,
            "param": param,
            "tags": tags,
        });
        let raw = make_req("promise.create", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "promise.create failed"),
            ));
        }
        let promise_json: Option<serde_json::Value> = extract_data(&resp, "promise");
        let promise = promise_json.and_then(|v| {
            let sp: crate::store::StoredPromise = serde_json::from_value(v).ok()?;
            Some(stored_promise_to_proto(&sp))
        });
        Response::ok(PromiseServiceCreateResponse {
            promise: buffa::MessageField::from(promise),
            status,
            ..Default::default()
        })
    }

    async fn settle<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, PromiseServiceSettleRequest>,
    ) -> connectrpc::ServiceResult<PromiseServiceSettleResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let value = proto_to_internal_value(req.value.into_option());
        let data = serde_json::json!({
            "id": req.id,
            "state": req.state,
            "value": value,
        });
        let raw = make_req("promise.settle", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "promise.settle failed"),
            ));
        }
        let promise_json: Option<serde_json::Value> = extract_data(&resp, "promise");
        let promise = promise_json.and_then(|v| {
            let sp: crate::store::StoredPromise = serde_json::from_value(v).ok()?;
            Some(stored_promise_to_proto(&sp))
        });
        Response::ok(PromiseServiceSettleResponse {
            promise: buffa::MessageField::from(promise),
            status,
            ..Default::default()
        })
    }

    async fn register_callback<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, PromiseServiceRegisterCallbackRequest>,
    ) -> connectrpc::ServiceResult<PromiseServiceRegisterCallbackResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let data = serde_json::json!({ "awaiter": req.awaiter, "awaited": req.awaited });
        let raw = make_req("promise.register_callback", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "promise.register_callback failed"),
            ));
        }
        Response::ok(PromiseServiceRegisterCallbackResponse {
            status,
            promise: buffa::MessageField::from(extract_promise(&resp)),
            ..Default::default()
        })
    }

    async fn register_listener<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, PromiseServiceRegisterListenerRequest>,
    ) -> connectrpc::ServiceResult<PromiseServiceRegisterListenerResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let data = serde_json::json!({ "awaited": req.awaited, "address": req.address });
        let raw = make_req("promise.register_listener", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "promise.register_listener failed"),
            ));
        }
        Response::ok(PromiseServiceRegisterListenerResponse {
            status,
            promise: buffa::MessageField::from(extract_promise(&resp)),
            ..Default::default()
        })
    }

    async fn search<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, PromiseServiceSearchRequest>,
    ) -> connectrpc::ServiceResult<PromiseServiceSearchResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let data = serde_json::json!({
            "state": req.state,
            "tags": req.tags,
            "limit": req.limit,
            "cursor": req.cursor,
            "inventoryToken": req.inventory_token,
        });
        let raw = make_req("promise.search", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "promise.search failed"),
            ));
        }
        Response::ok(PromiseServiceSearchResponse {
            promises: extract_promises(&resp),
            cursor: extract_cursor(&resp),
            inventory_token: extract_inventory_token(&resp),
            inventory_revision: extract_inventory_revision(&resp),
            inventory_count: extract_inventory_count(&resp),
            inventory_complete: extract_inventory_complete(&resp),
            ..Default::default()
        })
    }
}

// ---- EngineService implementation ----

#[allow(refining_impl_trait, clippy::needless_lifetimes)]
impl EngineService for EngineServiceImpl {
    async fn info<'a>(
        &'a self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, EngineServiceInfoRequest>,
    ) -> connectrpc::ServiceResult<EngineServiceInfoResponse> {
        let info = crate::engine::EngineInfo::current();
        Response::ok(EngineServiceInfoResponse {
            protocol_version: info.protocol_version,
            engine_version: info.engine_version,
            instance_id: info.instance_id,
            capabilities: info.capabilities,
            scope: info.scope,
            ..Default::default()
        })
    }
}

// ---- TaskService implementation ----

/// Builds the nested action JSON envelope that task.create requires.
fn build_task_create_action_envelope(
    action: &TaskCreateAction,
    origin: &str,
) -> anyhow::Result<serde_json::Value> {
    let param = proto_to_internal_value(action.promise_param.as_option().cloned());
    let tags = proto_to_internal_tags(action.promise_tags.clone());
    let inner_data = serde_json::json!({
        "id": action.promise_id,
        "timeoutAt": action.promise_timeout_at,
        "param": param,
        "tags": tags,
    });
    Ok(serde_json::json!({
        "kind": "promise.create",
        "head": {
            "corrId": crate::protocol::new_corr_id(),
            "version": crate::protocol::VERSION,
            "workflow:origin": origin,
        },
        "data": inner_data,
    }))
}

#[allow(refining_impl_trait, clippy::needless_lifetimes)]
impl TaskService for TaskServiceImpl {
    async fn get<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, TaskServiceGetRequest>,
    ) -> connectrpc::ServiceResult<TaskServiceGetResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let raw = make_req("task.get", &req.origin, serde_json::json!({ "id": req.id }))
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "task.get failed"),
            ));
        }
        let task_json: Option<serde_json::Value> = extract_data(&resp, "task");
        let task = task_json.and_then(|v| {
            let st: crate::store::StoredTask = serde_json::from_value(v).ok()?;
            Some(stored_task_to_proto(&st))
        });
        Response::ok(TaskServiceGetResponse {
            task: buffa::MessageField::from(task),
            ..Default::default()
        })
    }

    async fn create<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, TaskServiceCreateRequest>,
    ) -> connectrpc::ServiceResult<TaskServiceCreateResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let action = req.action.into_option().unwrap_or_default();
        let action_envelope = build_task_create_action_envelope(&action, &req.origin)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let data = serde_json::json!({
            "pid": req.pid,
            "ttl": req.ttl,
            "action": action_envelope,
        });
        let raw = make_req("task.create", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "task.create failed"),
            ));
        }
        let task_json: Option<serde_json::Value> = extract_data(&resp, "task");
        let task = task_json.and_then(|v| {
            let st: crate::store::StoredTask = serde_json::from_value(v).ok()?;
            Some(stored_task_to_proto(&st))
        });
        Response::ok(TaskServiceCreateResponse {
            task: buffa::MessageField::from(task),
            status,
            promise: buffa::MessageField::from(extract_promise(&resp)),
            preload: extract_preload(&resp),
            ..Default::default()
        })
    }

    async fn acquire<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, TaskServiceAcquireRequest>,
    ) -> connectrpc::ServiceResult<TaskServiceAcquireResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let declaration: Vec<serde_json::Value> = req
            .declaration
            .iter()
            .map(|pair| {
                let mut value = serde_json::json!({ "function": pair.function });
                if let Some(version) = pair.version.as_deref() {
                    value["version"] = serde_json::json!(version);
                }
                value
            })
            .collect();
        let mut data = serde_json::json!({
            "id": req.id,
            "version": req.version,
            "pid": req.pid,
            "ttl": req.ttl,
        });
        if !declaration.is_empty() {
            data["declaration"] = serde_json::json!(declaration);
        }
        let raw = make_req("task.acquire", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "task.acquire failed"),
            ));
        }
        let task_json: Option<serde_json::Value> = extract_data(&resp, "task");
        let task = task_json.and_then(|v| {
            let st: crate::store::StoredTask = serde_json::from_value(v).ok()?;
            Some(stored_task_to_proto(&st))
        });
        Response::ok(TaskServiceAcquireResponse {
            task: buffa::MessageField::from(task),
            status,
            promise: buffa::MessageField::from(extract_promise(&resp)),
            preload: extract_preload(&resp),
            ..Default::default()
        })
    }

    async fn release<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, TaskServiceReleaseRequest>,
    ) -> connectrpc::ServiceResult<TaskServiceReleaseResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let mut data = serde_json::json!({ "id": req.id, "version": req.version });
        if let Some(retry) = req.retry.into_option() {
            data["retry"] = serde_json::json!({
                "policyId": retry.policy_id,
                "failureClass": retry.failure_class,
                "retryAfter": retry.retry_after,
            });
        }
        let raw = make_req("task.release", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "task.release failed"),
            ));
        }
        Response::ok(TaskServiceReleaseResponse {
            status,
            ..Default::default()
        })
    }

    async fn heartbeat<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, TaskServiceHeartbeatRequest>,
    ) -> connectrpc::ServiceResult<TaskServiceHeartbeatResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let tasks: Vec<serde_json::Value> = req
            .tasks
            .iter()
            .map(|t: &HeartbeatItem| serde_json::json!({ "id": t.id, "version": t.version }))
            .collect();
        let data = serde_json::json!({ "pid": req.pid, "tasks": tasks });
        let raw = make_req("task.heartbeat", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "task.heartbeat failed"),
            ));
        }
        Response::ok(TaskServiceHeartbeatResponse {
            status,
            cancellations: extract_data::<Vec<crate::store::CancellationNotice>>(
                &resp,
                "cancellations",
            )
            .unwrap_or_default()
            .iter()
            .map(cancellation_notice_to_proto)
            .collect::<Vec<CancellationNotice>>(),
            ..Default::default()
        })
    }

    async fn fulfill<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, TaskServiceFulfillRequest>,
    ) -> connectrpc::ServiceResult<TaskServiceFulfillResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let action = req.action.into_option().unwrap_or_default();
        if action.promise_state.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "action.promise_state is required (resolved, rejected, or rejected_canceled)"
                    .to_owned(),
            ));
        }
        let value = proto_to_internal_value(action.promise_value.into_option());
        let action_envelope = serde_json::json!({
            "kind": "promise.settle",
            "head": {
                "corrId": crate::protocol::new_corr_id(),
                "version": crate::protocol::VERSION,
                "workflow:origin": req.origin,
            },
            "data": {
                "id": req.id,
                "state": action.promise_state,
                "value": value,
            },
        });
        let data = serde_json::json!({
            "id": req.id,
            "version": req.version,
            "action": action_envelope,
        });
        let raw = make_req("task.fulfill", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "task.fulfill failed"),
            ));
        }
        Response::ok(TaskServiceFulfillResponse {
            status,
            promise: buffa::MessageField::from(extract_promise(&resp)),
            ..Default::default()
        })
    }

    async fn suspend<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, TaskServiceSuspendRequest>,
    ) -> connectrpc::ServiceResult<TaskServiceSuspendResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let actions: Vec<serde_json::Value> = req
            .callbacks
            .iter()
            .map(|cb| {
                serde_json::json!({
                    "kind": "promise.register_callback",
                    "head": {
                        "corrId": crate::protocol::new_corr_id(),
                        "version": crate::protocol::VERSION,
                        "workflow:origin": req.origin,
                    },
                    "data": { "awaiter": cb.awaiter, "awaited": cb.awaited },
                })
            })
            .collect();
        let data = serde_json::json!({
            "id": req.id,
            "version": req.version,
            "actions": actions,
        });
        let raw = make_req("task.suspend", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        // 300 is the protocol's "resume immediately" signal, not an error.
        if status != 200 && status != 300 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "task.suspend failed"),
            ));
        }
        Response::ok(TaskServiceSuspendResponse {
            status,
            preload: extract_preload(&resp),
            ..Default::default()
        })
    }

    async fn fence<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, TaskServiceFenceRequest>,
    ) -> connectrpc::ServiceResult<TaskServiceFenceResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let fa = req.action.into_option().unwrap_or_default();
        let action_envelope = match fa.kind {
            buffa::EnumValue::Known(TaskFenceKind::PromiseCreate) => {
                let param = proto_to_internal_value(fa.promise_param.into_option());
                let tags = proto_to_internal_tags(fa.promise_tags);
                serde_json::json!({
                    "kind": "promise.create",
                    "head": {
                        "corrId": crate::protocol::new_corr_id(),
                        "version": crate::protocol::VERSION,
                        "workflow:origin": req.origin,
                    },
                    "data": {
                        "id": fa.promise_id,
                        "timeoutAt": fa.promise_timeout_at,
                        "param": param,
                        "tags": tags,
                    },
                })
            }
            buffa::EnumValue::Known(TaskFenceKind::PromiseSettle) => {
                let value = proto_to_internal_value(fa.promise_value.into_option());
                serde_json::json!({
                    "kind": "promise.settle",
                    "head": {
                        "corrId": crate::protocol::new_corr_id(),
                        "version": crate::protocol::VERSION,
                        "workflow:origin": req.origin,
                    },
                    "data": {
                        "id": fa.promise_id,
                        "state": fa.promise_state,
                        "value": value,
                    },
                })
            }
            _ => {
                return Err(ConnectError::new(
                    ErrorCode::InvalidArgument,
                    "unsupported fence action kind".to_owned(),
                ));
            }
        };
        let data = serde_json::json!({
            "id": req.id,
            "version": req.version,
            "action": action_envelope,
        });
        let raw = make_req("task.fence", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "task.fence failed"),
            ));
        }
        let action_json: Option<serde_json::Value> = extract_data(&resp, "action");
        let (action_status, action_promise) = action_json
            .map(|a| {
                let action_status = a["head"]["status"].as_i64().unwrap_or(0) as i32;
                let action_promise = serde_json::from_value::<crate::store::StoredPromise>(
                    a["data"]["promise"].clone(),
                )
                .ok()
                .map(|sp| stored_promise_to_proto(&sp));
                (action_status, action_promise)
            })
            .unwrap_or((0, None));
        Response::ok(TaskServiceFenceResponse {
            status,
            action_status,
            action_promise: buffa::MessageField::from(action_promise),
            preload: extract_preload(&resp),
            ..Default::default()
        })
    }

    async fn halt<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, TaskServiceHaltRequest>,
    ) -> connectrpc::ServiceResult<TaskServiceHaltResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let raw = make_req(
            "task.halt",
            &req.origin,
            serde_json::json!({ "id": req.id }),
        )
        .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "task.halt failed"),
            ));
        }
        Response::ok(TaskServiceHaltResponse {
            status,
            ..Default::default()
        })
    }

    async fn r#continue<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, TaskServiceContinueRequest>,
    ) -> connectrpc::ServiceResult<TaskServiceContinueResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let raw = make_req(
            "task.continue",
            &req.origin,
            serde_json::json!({ "id": req.id }),
        )
        .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "task.continue failed"),
            ));
        }
        Response::ok(TaskServiceContinueResponse {
            status,
            ..Default::default()
        })
    }

    async fn search<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, TaskServiceSearchRequest>,
    ) -> connectrpc::ServiceResult<TaskServiceSearchResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let data = serde_json::json!({
            "state": req.state,
            "limit": req.limit,
            "cursor": req.cursor,
        });
        let raw = make_req("task.search", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "task.search failed"),
            ));
        }
        Response::ok(TaskServiceSearchResponse {
            tasks: extract_tasks(&resp),
            cursor: extract_cursor(&resp),
            ..Default::default()
        })
    }
}

// ---- ScheduleService implementation ----

#[allow(refining_impl_trait, clippy::needless_lifetimes)]
impl ScheduleService for ScheduleServiceImpl {
    async fn get<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ScheduleServiceGetRequest>,
    ) -> connectrpc::ServiceResult<ScheduleServiceGetResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let raw = make_req(
            "schedule.get",
            &req.origin,
            serde_json::json!({ "id": req.id }),
        )
        .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "schedule.get failed"),
            ));
        }
        let sched_json: Option<serde_json::Value> = extract_data(&resp, "schedule");
        let schedule = sched_json.and_then(|v| {
            let ss: crate::store::StoredSchedule = serde_json::from_value(v).ok()?;
            Some(stored_schedule_to_proto(&ss))
        });
        Response::ok(ScheduleServiceGetResponse {
            schedule: buffa::MessageField::from(schedule),
            ..Default::default()
        })
    }

    async fn create<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ScheduleServiceCreateRequest>,
    ) -> connectrpc::ServiceResult<ScheduleServiceCreateResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let param = proto_to_internal_value(req.promise_param.into_option());
        let tags = proto_to_internal_tags(req.promise_tags);
        let data = serde_json::json!({
            "id": req.id,
            "cron": req.cron,
            "promiseId": req.promise_id,
            "promiseTimeout": req.promise_timeout,
            "promiseParam": param,
            "promiseTags": tags,
        });
        let raw = make_req("schedule.create", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "schedule.create failed"),
            ));
        }
        let sched_json: Option<serde_json::Value> = extract_data(&resp, "schedule");
        let schedule = sched_json.and_then(|v| {
            let ss: crate::store::StoredSchedule = serde_json::from_value(v).ok()?;
            Some(stored_schedule_to_proto(&ss))
        });
        Response::ok(ScheduleServiceCreateResponse {
            schedule: buffa::MessageField::from(schedule),
            status,
            ..Default::default()
        })
    }

    async fn delete<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ScheduleServiceDeleteRequest>,
    ) -> connectrpc::ServiceResult<ScheduleServiceDeleteResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let raw = make_req(
            "schedule.delete",
            &req.origin,
            serde_json::json!({ "id": req.id }),
        )
        .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "schedule.delete failed"),
            ));
        }
        Response::ok(ScheduleServiceDeleteResponse {
            status,
            ..Default::default()
        })
    }

    async fn search<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ScheduleServiceSearchRequest>,
    ) -> connectrpc::ServiceResult<ScheduleServiceSearchResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let data = serde_json::json!({
            "limit": req.limit,
            "cursor": req.cursor,
        });
        let raw = make_req("schedule.search", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "schedule.search failed"),
            ));
        }
        Response::ok(ScheduleServiceSearchResponse {
            schedules: extract_schedules(&resp),
            cursor: extract_cursor(&resp),
            ..Default::default()
        })
    }
}

// ---- SignalService implementation ----

struct SignalServiceImpl {
    state: Arc<RouterState>,
}

#[derive(serde::Deserialize)]
struct WireSignalDelivery {
    #[serde(flatten)]
    receipt: crate::protocol::SignalReceipt,
    #[serde(default)]
    payload: crate::protocol::Value,
}

fn signal_receipt_from(resp: &[u8]) -> Option<SignalReceipt> {
    let receipt: crate::protocol::SignalReceipt = extract_data(resp, "receipt")?;
    Some(signal_receipt_to_proto(&receipt))
}

fn signal_delivery_from(resp: &[u8]) -> Option<SignalDelivery> {
    let delivery: WireSignalDelivery = extract_data(resp, "message")?;
    Some(signal_delivery_to_proto(
        &delivery.receipt,
        &delivery.payload,
    ))
}

#[allow(refining_impl_trait, clippy::needless_lifetimes)]
impl SignalService for SignalServiceImpl {
    async fn send<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, SignalServiceSendRequest>,
    ) -> connectrpc::ServiceResult<SignalServiceSendResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let mut data = serde_json::json!({
            "inbox": req.inbox,
            "signal": req.signal,
            "messageId": req.message_id,
            "payload": proto_to_internal_value(req.payload.into_option()),
        });
        if let Some(timeout_at) = req.timeout_at {
            data["timeoutAt"] = serde_json::json!(timeout_at);
        }
        if let Some(generation) = req.generation {
            data["generation"] = serde_json::json!(generation);
        }
        if let Some(capacity) = req.inbox_capacity {
            data["inboxCapacity"] = serde_json::json!(capacity);
        }
        if let Some(capacity) = req.signal_capacity {
            data["signalCapacity"] = serde_json::json!(capacity);
        }
        let raw = make_req("signal.send", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(signal_to_rpc_error(&resp, "signal.send"));
        }
        Response::ok(SignalServiceSendResponse {
            receipt: buffa::MessageField::from(signal_receipt_from(&resp)),
            duplicate: extract_data(&resp, "duplicate").unwrap_or(false),
            active_generation: extract_data(&resp, "activeGeneration").unwrap_or(0),
            ..Default::default()
        })
    }

    async fn receive<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, SignalServiceReceiveRequest>,
    ) -> connectrpc::ServiceResult<SignalServiceReceiveResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let mut data = serde_json::json!({
            "inbox": req.inbox,
            "signal": req.signal,
            "cursor": req.cursor,
            "wait": req.wait,
        });
        if !req.task_id.is_empty() {
            data["taskId"] = serde_json::json!(req.task_id);
        }
        if let Some(version) = req.version {
            data["version"] = serde_json::json!(version);
        }
        if let Some(generation) = req.generation {
            data["generation"] = serde_json::json!(generation);
        }
        let raw = make_req("signal.receive", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(signal_to_rpc_error(&resp, "signal.receive"));
        }
        Response::ok(SignalServiceReceiveResponse {
            message: buffa::MessageField::from(signal_delivery_from(&resp)),
            waiting: extract_data(&resp, "waiting").unwrap_or(false),
            replay: extract_data(&resp, "replay").unwrap_or(false),
            active_generation: extract_data(&resp, "activeGeneration").unwrap_or(0),
            compacted: extract_data(&resp, "compacted").unwrap_or(false),
            receipt: buffa::MessageField::from(signal_receipt_from(&resp)),
            ..Default::default()
        })
    }

    async fn receipt<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, SignalServiceReceiptRequest>,
    ) -> connectrpc::ServiceResult<SignalServiceReceiptResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let data = serde_json::json!({
            "inbox": req.inbox,
            "signal": req.signal,
            "messageId": req.message_id,
        });
        let raw = make_req("signal.receipt", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(signal_to_rpc_error(&resp, "signal.receipt"));
        }
        Response::ok(SignalServiceReceiptResponse {
            receipt: buffa::MessageField::from(signal_receipt_from(&resp)),
            active_generation: extract_data(&resp, "activeGeneration").unwrap_or(0),
            ..Default::default()
        })
    }

    async fn bind<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, SignalServiceBindRequest>,
    ) -> connectrpc::ServiceResult<SignalServiceBindResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let data = serde_json::json!({
            "inbox": req.inbox,
            "generation": req.generation,
            "taskId": req.task_id,
        });
        let raw = make_req("signal.bind", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(signal_to_rpc_error(&resp, "signal.bind"));
        }
        Response::ok(SignalServiceBindResponse {
            inbox: extract_data(&resp, "inbox").unwrap_or_default(),
            active_generation: extract_data(&resp, "activeGeneration").unwrap_or(0),
            task_id: extract_data(&resp, "taskId").unwrap_or_default(),
            ..Default::default()
        })
    }

    async fn close<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, SignalServiceCloseRequest>,
    ) -> connectrpc::ServiceResult<SignalServiceCloseResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let data = serde_json::json!({"inbox": req.inbox});
        let raw = make_req("signal.close", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(signal_to_rpc_error(&resp, "signal.close"));
        }
        Response::ok(SignalServiceCloseResponse {
            inbox: extract_data(&resp, "inbox").unwrap_or_default(),
            state: extract_data(&resp, "state").unwrap_or_default(),
            ..Default::default()
        })
    }
}

// ---- CancelService implementation ----

struct CancelServiceImpl {
    state: Arc<RouterState>,
}

fn cancellation_parts(
    resp: &[u8],
) -> (
    Option<super::proto::durable_nats::v1::CancellationRecord>,
    Option<super::proto::durable_nats::v1::Promise>,
) {
    let cancellation = extract_data::<crate::store::CancellationRecord>(resp, "cancellation")
        .map(|record| cancellation_to_proto(&record));
    (cancellation, extract_promise(resp))
}

#[allow(refining_impl_trait, clippy::needless_lifetimes)]
impl CancelService for CancelServiceImpl {
    async fn request<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CancelServiceRequestRequest>,
    ) -> connectrpc::ServiceResult<CancelServiceRequestResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let mut data = serde_json::json!({
            "id": req.id,
            "cancelId": req.cancel_id,
        });
        if let Some(reason) = req.reason.into_option() {
            data["reason"] = serde_json::json!({
                "version": reason.version,
                "code": reason.code,
                "detail": reason.detail,
            });
        }
        if let Some(requester) = req.requester {
            data["requester"] = serde_json::json!(requester);
        }
        let raw = make_req("cancel.request", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "cancel.request failed"),
            ));
        }
        let (cancellation, promise) = cancellation_parts(&resp);
        Response::ok(CancelServiceRequestResponse {
            cancellation: buffa::MessageField::from(cancellation),
            promise: buffa::MessageField::from(promise),
            created: extract_data(&resp, "created").unwrap_or(false),
            ..Default::default()
        })
    }

    async fn get<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CancelServiceGetRequest>,
    ) -> connectrpc::ServiceResult<CancelServiceGetResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let raw = make_req(
            "cancel.get",
            &req.origin,
            serde_json::json!({ "id": req.id }),
        )
        .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "cancel.get failed"),
            ));
        }
        let (cancellation, promise) = cancellation_parts(&resp);
        Response::ok(CancelServiceGetResponse {
            cancellation: buffa::MessageField::from(cancellation),
            promise: buffa::MessageField::from(promise),
            ..Default::default()
        })
    }

    async fn ack<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CancelServiceAckRequest>,
    ) -> connectrpc::ServiceResult<CancelServiceAckResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let mut data = serde_json::json!({
            "id": req.id,
            "pid": req.pid,
            "version": req.version,
        });
        if let Some(effect) = req.effect.into_option() {
            data["effect"] = serde_json::json!({
                "certainty": effect.certainty,
                "evidence": effect.evidence,
            });
        }
        if let Some(cleanup) = req.cleanup.into_option() {
            data["cleanup"] = serde_json::json!({ "outcome": cleanup.outcome });
        }
        let raw = make_req("cancel.ack", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "cancel.ack failed"),
            ));
        }
        let (cancellation, promise) = cancellation_parts(&resp);
        Response::ok(CancelServiceAckResponse {
            cancellation: buffa::MessageField::from(cancellation),
            promise: buffa::MessageField::from(promise),
            ..Default::default()
        })
    }

    async fn reconcile<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CancelServiceReconcileRequest>,
    ) -> connectrpc::ServiceResult<CancelServiceReconcileResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let data = serde_json::json!({
            "id": req.id,
            "outcome": req.outcome,
            "evidence": req.evidence,
        });
        let raw = make_req("cancel.reconcile", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "cancel.reconcile failed"),
            ));
        }
        let (cancellation, promise) = cancellation_parts(&resp);
        Response::ok(CancelServiceReconcileResponse {
            cancellation: buffa::MessageField::from(cancellation),
            promise: buffa::MessageField::from(promise),
            ..Default::default()
        })
    }
}

// ---- CompensationService implementation ----

struct CompensationServiceImpl {
    state: Arc<RouterState>,
}

fn compensation_parts(
    resp: &[u8],
) -> (
    Option<super::proto::durable_nats::v1::CompensationRecord>,
    Option<super::proto::durable_nats::v1::Promise>,
) {
    let compensation = extract_data::<crate::store::CompensationRecord>(resp, "compensation")
        .map(|record| compensation_to_proto(&record));
    (compensation, extract_promise(resp))
}

fn compensation_failure_json(
    child_id: Option<String>,
    value: Option<super::proto::durable_nats::v1::Value>,
) -> serde_json::Value {
    let mut failure = serde_json::json!({
        "value": proto_to_internal_value(value),
    });
    if let Some(child_id) = child_id {
        failure["childId"] = serde_json::json!(child_id);
    }
    failure
}

#[allow(refining_impl_trait, clippy::needless_lifetimes)]
impl CompensationService for CompensationServiceImpl {
    async fn begin<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CompensationServiceBeginRequest>,
    ) -> connectrpc::ServiceResult<CompensationServiceBeginResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let actions: Vec<serde_json::Value> = req
            .actions
            .into_iter()
            .map(|action| {
                let mut value = serde_json::json!({
                    "actionId": action.action_id,
                    "targetChildId": action.target_child_id,
                });
                if let Some(order) = action.order {
                    value["order"] = serde_json::json!(order);
                }
                if let Some(group) = action.group {
                    value["group"] = serde_json::json!(group);
                }
                value
            })
            .collect();
        let original_failure = req
            .original_failure
            .into_option()
            .map(|failure| compensation_failure_json(failure.child_id, failure.value.into_option()))
            .ok_or_else(|| {
                ConnectError::new(
                    ErrorCode::InvalidArgument,
                    "originalFailure required".to_owned(),
                )
            })?;
        let data = serde_json::json!({
            "id": req.id,
            "pid": req.pid,
            "version": req.version,
            "recordVersion": req.record_version,
            "originalFailure": original_failure,
            "actions": actions,
        });
        let raw = make_req("compensation.begin", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "compensation.begin failed"),
            ));
        }
        let (compensation, promise) = compensation_parts(&resp);
        Response::ok(CompensationServiceBeginResponse {
            compensation: buffa::MessageField::from(compensation),
            promise: buffa::MessageField::from(promise),
            created: extract_data(&resp, "created").unwrap_or(false),
            ..Default::default()
        })
    }

    async fn report_action<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CompensationServiceReportActionRequest>,
    ) -> connectrpc::ServiceResult<CompensationServiceReportActionResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let mut data = serde_json::json!({
            "id": req.id,
            "pid": req.pid,
            "version": req.version,
            "actionId": req.action_id,
            "failure": req
                .failure
                .into_option()
                .map(|failure| {
                    compensation_failure_json(failure.child_id, failure.value.into_option())
                })
                .unwrap_or_else(|| compensation_failure_json(None, None)),
            "allowedResolutions": req.allowed_resolutions,
        });
        if let Some(outcome) = req.outcome {
            data["outcome"] = serde_json::json!(outcome);
        }
        if let Some(evidence) = req.evidence {
            data["evidence"] = serde_json::json!(evidence);
        }
        if let Some(wait_id) = req.external_wait_id {
            data["externalWaitId"] = serde_json::json!(wait_id);
        }
        if let Some(reason) = req.wait_reason {
            data["waitReason"] = serde_json::json!(reason);
        }
        let raw = make_req("compensation.action_report", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "compensation.action_report failed"),
            ));
        }
        let (compensation, promise) = compensation_parts(&resp);
        Response::ok(CompensationServiceReportActionResponse {
            compensation: buffa::MessageField::from(compensation),
            promise: buffa::MessageField::from(promise),
            ..Default::default()
        })
    }

    async fn open_intervention<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CompensationServiceOpenInterventionRequest>,
    ) -> connectrpc::ServiceResult<CompensationServiceOpenInterventionResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let mut data = serde_json::json!({
            "id": req.id,
            "pid": req.pid,
            "version": req.version,
            "actionId": req.action_id,
            "failure": req
                .failure
                .into_option()
                .map(|failure| {
                    compensation_failure_json(failure.child_id, failure.value.into_option())
                })
                .unwrap_or_else(|| compensation_failure_json(None, None)),
            "allowedResolutions": req.allowed_resolutions,
        });
        if let Some(evidence) = req.evidence {
            data["evidence"] = serde_json::json!(evidence);
        }
        if let Some(wait_id) = req.external_wait_id {
            data["externalWaitId"] = serde_json::json!(wait_id);
        }
        let raw = make_req("compensation.intervention_open", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "compensation.intervention_open failed"),
            ));
        }
        let (compensation, promise) = compensation_parts(&resp);
        Response::ok(CompensationServiceOpenInterventionResponse {
            compensation: buffa::MessageField::from(compensation),
            promise: buffa::MessageField::from(promise),
            ..Default::default()
        })
    }

    async fn resolve<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CompensationServiceResolveRequest>,
    ) -> connectrpc::ServiceResult<CompensationServiceResolveResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let mut data = serde_json::json!({
            "id": req.id,
            "actionId": req.action_id,
            "resolution": req.resolution,
        });
        if let Some(evidence) = req.evidence {
            data["evidence"] = serde_json::json!(evidence);
        }
        if let Some(outcome) = req.action_outcome {
            data["actionOutcome"] = serde_json::json!(outcome);
        }
        let raw = make_req("compensation.resolve", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "compensation.resolve failed"),
            ));
        }
        let (compensation, promise) = compensation_parts(&resp);
        Response::ok(CompensationServiceResolveResponse {
            compensation: buffa::MessageField::from(compensation),
            promise: buffa::MessageField::from(promise),
            ..Default::default()
        })
    }

    async fn get<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CompensationServiceGetRequest>,
    ) -> connectrpc::ServiceResult<CompensationServiceGetResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let raw = make_req(
            "compensation.get",
            &req.origin,
            serde_json::json!({ "id": req.id }),
        )
        .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "compensation.get failed"),
            ));
        }
        let (compensation, promise) = compensation_parts(&resp);
        Response::ok(CompensationServiceGetResponse {
            compensation: buffa::MessageField::from(compensation),
            promise: buffa::MessageField::from(promise),
            ..Default::default()
        })
    }
}

// ---- Router assembly ----

pub fn build_router(config: ConnectState) -> axum::Router {
    let state = Arc::new(RouterState {
        config,
        executor: RequestExecutor::default(),
    });
    let connect_router = Arc::new(PromiseServiceImpl {
        state: state.clone(),
    })
    .register(Router::new());
    let connect_router = Arc::new(EngineServiceImpl).register(connect_router);
    let connect_router =
        Arc::new(objects::ObjectServiceImpl(state.clone())).register(connect_router);
    let connect_router = Arc::new(SignalServiceImpl {
        state: state.clone(),
    })
    .register(connect_router);
    let connect_router = Arc::new(CancelServiceImpl {
        state: state.clone(),
    })
    .register(connect_router);
    let connect_router = Arc::new(CompensationServiceImpl {
        state: state.clone(),
    })
    .register(connect_router);
    let connect_router = Arc::new(TaskServiceImpl {
        state: state.clone(),
    })
    .register(connect_router);
    let connect_router = Arc::new(ScheduleServiceImpl {
        state: state.clone(),
    })
    .register(connect_router);
    let connect_router = Arc::new(WorkerServiceImpl { state }).register(connect_router);

    axum::Router::new()
        .fallback_service(connect_router.into_axum_service())
        .layer(axum::middleware::from_fn(trace_request))
}

fn trace_request(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> impl std::future::Future<Output = axum::response::Response> + Send {
    let header = |name: &'static str| {
        let mut values = request.headers().get_all(name).iter();
        let value = values.next()?;
        values.next().is_none().then(|| value.clone())
    };
    let parent = header("traceparent");
    let state = header("tracestate");
    durable_nats_tracing::server(
        "connect",
        parent.as_ref().and_then(|v| v.to_str().ok()),
        state.as_ref().and_then(|v| v.to_str().ok()),
        async move {
            let response = next.run(request).await;
            if response.status().is_server_error() {
                durable_nats_tracing::error();
            }
            response
        },
    )
}

// ---- WorkerService implementation ----

struct WorkerServiceImpl {
    state: Arc<RouterState>,
}

#[allow(refining_impl_trait, clippy::needless_lifetimes)]
impl WorkerService for WorkerServiceImpl {
    async fn announce<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, WorkerServiceAnnounceRequest>,
    ) -> connectrpc::ServiceResult<WorkerServiceAnnounceResponse> {
        let req = request.to_owned_message();
        if req.origin.is_empty() {
            return Err(ConnectError::new(
                ErrorCode::InvalidArgument,
                "origin required".to_owned(),
            ));
        }
        let declaration: Vec<serde_json::Value> = req
            .declaration
            .iter()
            .map(|pair| {
                let mut value = serde_json::json!({ "function": pair.function });
                if let Some(version) = pair.version.as_deref() {
                    value["version"] = serde_json::json!(version);
                }
                value
            })
            .collect();
        let data = serde_json::json!({
            "group": req.group,
            "declaration": declaration,
        });
        let raw = make_req("worker.announce", &req.origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        let resp = cas_dispatch(&self.state, &req.origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, "worker.announce failed"),
            ));
        }
        Response::ok(WorkerServiceAnnounceResponse {
            status,
            reoffered: extract_data(&resp, "reoffered").unwrap_or_default(),
            truncated: extract_data(&resp, "truncated").unwrap_or_default(),
            ..Default::default()
        })
    }
}

/// Starts the Connect-RPC HTTP server.  Returns when the shutdown watch fires.
pub async fn serve_connectrpc(
    listen_addr: SocketAddr,
    nc: async_nats::Client,
    js: async_nats::jetstream::Context,
    kv: async_nats::jetstream::kv::Store,
    ctx: tokio::sync::watch::Receiver<bool>,
    retry_ttl: i64,
) -> anyhow::Result<()> {
    serve_connectrpc_with_debug_flag(
        listen_addr,
        nc,
        js,
        kv,
        ctx,
        crate::debug::DebugMode::default(),
        retry_ttl,
        None,
    )
    .await
}

/// Like [`serve_connectrpc`], but shares the caller's debug-mode flag with
/// the NATS transport so both doors agree on outbox deferral.
#[allow(clippy::too_many_arguments)]
pub async fn serve_connectrpc_with_debug_flag(
    listen_addr: SocketAddr,
    nc: async_nats::Client,
    js: async_nats::jetstream::Context,
    kv: async_nats::jetstream::kv::Store,
    ctx: tokio::sync::watch::Receiver<bool>,
    debug_mode: crate::debug::DebugMode,
    retry_ttl: i64,
    ready: Option<crate::server::Ready>,
) -> anyhow::Result<()> {
    serve_connectrpc_with_debug_flag_and_limit(
        listen_addr,
        nc,
        js,
        kv,
        ctx,
        debug_mode,
        retry_ttl,
        ready,
        None,
    )
    .await
}

/// Like [`serve_connectrpc_with_debug_flag`], with an optional upper bound on
/// how long one task acquisition may keep ownership.
#[allow(clippy::too_many_arguments)]
pub async fn serve_connectrpc_with_debug_flag_and_limit(
    listen_addr: SocketAddr,
    nc: async_nats::Client,
    js: async_nats::jetstream::Context,
    kv: async_nats::jetstream::kv::Store,
    mut ctx: tokio::sync::watch::Receiver<bool>,
    debug_mode: crate::debug::DebugMode,
    retry_ttl: i64,
    ready: Option<crate::server::Ready>,
    task_execution_limit: Option<i64>,
) -> anyhow::Result<()> {
    crate::blob_gc::start(
        nc.clone(),
        kv.clone(),
        crate::clock::ServerClock::process(),
        ctx.clone(),
    );
    crate::clock_sync::start(
        kv.clone(),
        crate::clock::ServerClock::process(),
        ctx.clone(),
    )
    .await;
    crate::recovery::start(
        nc.clone(),
        js.clone(),
        kv.clone(),
        debug_mode.clone(),
        ctx.clone(),
    );
    let state = ConnectState {
        nc,
        js,
        kv,
        debug_mode,
        retry_ttl,
        task_execution_limit,
    };
    let router = build_router(state);

    let listener = tokio::net::TcpListener::bind(listen_addr).await?;
    tracing::info!(addr = %listen_addr, "Connect-RPC server listening");
    if let Some(ready) = ready {
        let _ = ready.send(());
    }

    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            loop {
                if ctx.changed().await.is_err() {
                    break;
                }
                if !*ctx.borrow() {
                    break;
                }
            }
        })
        .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::SignalReceipt as WireSignalReceipt;
    use base64::Engine as _;
    use buffa::Message as _;
    use serde_json::json;

    fn receipt() -> serde_json::Value {
        json!({
            "inbox": "inbox",
            "signal": "approval",
            "messageId": "m-1",
            "sequence": 7,
            "state": "accepted",
            "payloadHash": "hash",
            "timeoutAt": 1700,
            "acceptedAt": 123,
            "deliveryCount": 0,
            "generation": 2,
        })
    }

    fn decode_detail(error: &ConnectError) -> SignalErrorDetail {
        assert_eq!(error.details.len(), 1, "{:?}", error.details);
        let detail = &error.details[0];
        assert_eq!(detail.type_url, SIGNAL_ERROR_DETAIL_TYPE);
        assert!(detail.debug.is_some(), "structured JSON must be present");
        let value = detail.value.as_deref().expect("protobuf detail value");
        let bytes = base64::engine::general_purpose::STANDARD_NO_PAD
            .decode(value)
            .or_else(|_| base64::engine::general_purpose::STANDARD.decode(value))
            .expect("base64 detail");
        SignalErrorDetail::decode_from_slice(&bytes).expect("typed signal detail")
    }

    #[test]
    fn signal_connect_error_carries_nats_code_receipt_and_message() {
        let data = json!({
            "code": "conflict",
            "message": "different payload",
            "receipt": receipt(),
        });
        let response = crate::protocol::response("signal.send", "corr", 409, data.clone());

        let error = signal_to_rpc_error(&response, "signal.send");

        assert_eq!(error.code, ErrorCode::AlreadyExists);
        assert_eq!(
            error.message.as_deref(),
            Some("signal.send failed: conflict: different payload")
        );
        let decoded = decode_detail(&error);
        assert_eq!(decoded.code, "conflict");
        assert_eq!(decoded.message, "different payload");
        let decoded_receipt = decoded.receipt.into_option().expect("receipt");
        assert_eq!(decoded_receipt.sequence, 7);
        assert_eq!(decoded_receipt.message_id, "m-1");
        assert_eq!(
            error.details[0].debug.as_ref().unwrap(),
            &data,
            "debug mirrors the NATS data object"
        );

        let wire: serde_json::Value =
            serde_json::from_slice(&error.to_json()).expect("Connect error JSON");
        assert_eq!(
            wire["details"][0]["type"], SIGNAL_ERROR_DETAIL_TYPE,
            "{wire}"
        );
        assert_eq!(wire["details"][0]["debug"]["code"], "conflict");
        assert!(wire["details"][0]["value"].is_string(), "{wire}");
    }

    #[test]
    fn signal_connect_error_carries_retryable_and_active_generation() {
        let full = crate::protocol::response(
            "signal.send",
            "corr",
            429,
            json!({
                "code": "inbox_full",
                "message": "full",
                "retryable": true,
                "activeGeneration": 3,
            }),
        );
        let error = signal_to_rpc_error(&full, "signal.send");
        assert_eq!(error.code, ErrorCode::ResourceExhausted);
        let decoded = decode_detail(&error);
        assert_eq!(decoded.code, "inbox_full");
        assert_eq!(decoded.retryable, Some(true));
        assert_eq!(decoded.active_generation, Some(3));

        let closed = crate::protocol::response(
            "signal.bind",
            "corr",
            409,
            json!({
                "code": "generation_closed",
                "message": "closed",
                "activeGeneration": 4,
                "taskId": "task-a",
            }),
        );
        let decoded = decode_detail(&signal_to_rpc_error(&closed, "signal.bind"));
        assert_eq!(decoded.code, "generation_closed");
        assert_eq!(decoded.retryable, None);
        assert_eq!(decoded.active_generation, Some(4));
        assert_eq!(decoded.task_id, "task-a");
    }

    #[test]
    fn status_only_signal_errors_keep_their_existing_shape() {
        let response = crate::protocol::response("signal.receipt", "corr", 404, json!("not found"));
        let error = signal_to_rpc_error(&response, "signal.receipt");
        assert_eq!(error.code, ErrorCode::NotFound);
        assert_eq!(
            error.message.as_deref(),
            Some("signal.receipt failed: not found")
        );
        assert!(error.details.is_empty());
    }

    #[test]
    fn connect_distinguishes_gone_from_other_failed_preconditions() {
        let gone = status_to_rpc_error(410, "opaque");
        assert_eq!(gone.http_status().as_u16(), 400);
        let wire: serde_json::Value = serde_json::from_slice(&gone.to_json()).unwrap();
        assert_eq!(wire["code"], "failed_precondition");
        assert_eq!(wire["message"], "opaque");
        assert_eq!(
            wire["details"],
            json!([{"type": "durable_nats.v1.GoneErrorDetail", "value": ""}])
        );

        let other = status_to_rpc_error(422, "opaque");
        assert_eq!(other.code, ErrorCode::FailedPrecondition);
        assert!(other.details.is_empty());

        let response = crate::protocol::response(
            "signal.send",
            "corr",
            410,
            json!({"code": "expired", "message": "opaque"}),
        );
        let signal = signal_to_rpc_error(&response, "signal.send");
        assert_eq!(decode_detail(&signal).code, "expired");
    }

    #[test]
    fn signal_detail_mapping_does_not_change_generic_status_mapping() {
        assert_eq!(
            status_to_rpc_error(410, "expired").code,
            ErrorCode::FailedPrecondition
        );
        assert_eq!(
            status_to_rpc_error(404, "missing").code,
            ErrorCode::NotFound
        );
        assert_eq!(
            status_to_rpc_error(429, "full").code,
            ErrorCode::ResourceExhausted
        );
    }

    #[test]
    fn signal_detail_receipt_matches_the_nats_wire_shape() {
        let wire_receipt = WireSignalReceipt {
            inbox: "inbox".to_owned(),
            signal: "approval".to_owned(),
            message_id: "m-1".to_owned(),
            sequence: 1,
            state: "accepted".to_owned(),
            payload_hash: "hash".to_owned(),
            timeout_at: Some(1700),
            accepted_at: 123,
            delivered_at: None,
            delivery_count: 0,
            generation: 2,
        };
        let response = crate::protocol::response(
            "signal.send",
            "corr",
            409,
            json!({
                "code": "conflict",
                "message": "different payload",
                "receipt": wire_receipt,
            }),
        );
        let error = signal_to_rpc_error(&response, "signal.send");
        let decoded = decode_detail(&error);
        let receipt = decoded.receipt.into_option().expect("receipt");
        assert_eq!(receipt.inbox, "inbox");
        assert_eq!(receipt.timeout_at, Some(1700));
        assert_eq!(receipt.delivered_at, None);
        assert_eq!(receipt.accepted_at, 123);
        assert_eq!(receipt.delivery_count, 0);
        assert_eq!(receipt.generation, 2);
    }
}
