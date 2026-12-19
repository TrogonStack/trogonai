use connectrpc::{ConnectError, ErrorCode, RequestContext, Response, ServiceRequest};

use super::{cas_dispatch, status_to_rpc_error, ConnectState};
use crate::connectrpc::bridge::{
    extract_error_message, extract_status, internal_to_proto_value, make_req,
    proto_to_internal_value,
};
use crate::connectrpc::proto::durable_nats::v1::{
    ObjectReceipt, ObjectService, ObjectServiceCommitRequest, ObjectServiceCommitResponse,
    ObjectServiceCommitTurnRequest, ObjectServiceCommitTurnResponse, ObjectServiceGetRequest,
    ObjectServiceGetResponse, ObjectServiceInvokeRequest, ObjectServiceInvokeResponse,
    ObjectServiceTurnRequest, ObjectServiceTurnResponse,
};
use crate::protocol::{
    self, ObjectCommitData, ObjectCommitResponse, ObjectGetData, ObjectGetResponse,
};

pub(super) struct ObjectServiceImpl(pub(super) ConnectState);

#[derive(serde::Deserialize)]
struct Reply<T> {
    data: T,
}

impl ObjectServiceImpl {
    async fn dispatch<T: serde::de::DeserializeOwned>(
        &self,
        origin: &str,
        kind: &str,
        data: impl serde::Serialize,
    ) -> Result<T, ConnectError> {
        let raw = make_req(kind, origin, data)
            .map_err(|e| ConnectError::new(ErrorCode::InvalidArgument, e.to_string()))?;
        crate::validate::validate_nats_request_head(origin, &raw.head.corr_id, &raw.head.version)
            .map_err(|()| ConnectError::new(ErrorCode::InvalidArgument, "invalid origin"))?;
        let resp = cas_dispatch(&self.0, origin, &raw).await?;
        let status = extract_status(&resp);
        if status != 200 {
            return Err(status_to_rpc_error(
                status,
                &extract_error_message(&resp, kind),
            ));
        }
        serde_json::from_slice::<Reply<T>>(&resp)
            .map(|reply| reply.data)
            .map_err(|_| ConnectError::new(ErrorCode::Internal, "invalid object response"))
    }
}

fn receipt_to_proto(receipt: protocol::ObjectReceipt) -> ObjectReceipt {
    ObjectReceipt {
        version: receipt.version,
        fingerprint: receipt.fingerprint,
        result: receipt.result.as_ref().map(internal_to_proto_value).into(),
        ..Default::default()
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct InvocationReply {
    status: String,
    name: Option<String>,
    key: Option<String>,
    invocation_id: Option<String>,
    method: Option<String>,
    sequence: Option<u32>,
    attempt: Option<u32>,
    max_attempts: Option<u32>,
    checkpoint_index: Option<u32>,
    input: Option<protocol::Value>,
    progress: Option<protocol::Value>,
    result: Option<protocol::Value>,
    turn_token: Option<String>,
    state: Option<protocol::Value>,
    wait_id: Option<String>,
    steering: Option<protocol::Value>,
    resume_value: Option<protocol::Value>,
}

#[allow(refining_impl_trait, clippy::needless_lifetimes)]
impl ObjectService for ObjectServiceImpl {
    async fn invoke<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ObjectServiceInvokeRequest>,
    ) -> connectrpc::ServiceResult<ObjectServiceInvokeResponse> {
        let req = request.to_owned_message();
        let value = |v| proto_to_internal_value(Some(v));
        let mut data = serde_json::json!({
            "name": req.name, "action": req.action, "key": req.key, "method": req.method,
            "invocationId": req.invocation_id, "leaseMs": req.lease_ms, "maxAttempts": req.max_attempts,
            "turnToken": req.turn_token, "checkpointIndex": req.checkpoint_index,
            "retryable": req.retryable, "input": req.input.into_option().map(value),
            "state": req.state.into_option().map(value), "progress": req.progress.into_option().map(value),
            "result": req.result.into_option().map(value),
            "waitId": req.wait_id, "value": req.value.into_option().map(value),
            "instruction": req.instruction.into_option().map(value),
            "messageId": req.message_id, "targetName": req.target_name, "targetKey": req.target_key,
            "payload": req.payload.into_option().map(value),
            "messages": req.messages.into_iter().map(|m| serde_json::json!({
                "messageId": m.message_id, "targetName": m.target_name,
                "targetKey": m.target_key, "payload": m.payload.into_option().map(value)
            })).collect::<Vec<_>>(),
        });
        data.as_object_mut()
            .expect("invocation object")
            .retain(|_, v| !v.is_null());
        let r: InvocationReply = self.dispatch(&req.origin, "object.invoke", data).await?;
        Response::ok(ObjectServiceInvokeResponse {
            status: r.status,
            name: r.name,
            key: r.key,
            invocation_id: r.invocation_id,
            method: r.method,
            sequence: r.sequence,
            attempt: r.attempt,
            max_attempts: r.max_attempts,
            checkpoint_index: r.checkpoint_index,
            turn_token: r.turn_token,
            input: r.input.as_ref().map(internal_to_proto_value).into(),
            state: r.state.as_ref().map(internal_to_proto_value).into(),
            progress: r.progress.as_ref().map(internal_to_proto_value).into(),
            result: r.result.as_ref().map(internal_to_proto_value).into(),
            wait_id: r.wait_id,
            steering: r.steering.as_ref().map(internal_to_proto_value).into(),
            resume_value: r.resume_value.as_ref().map(internal_to_proto_value).into(),
            ..Default::default()
        })
    }

    async fn get<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ObjectServiceGetRequest>,
    ) -> connectrpc::ServiceResult<ObjectServiceGetResponse> {
        let req = request.to_owned_message();
        let data = ObjectGetData {
            name: req.name,
            key: req.key,
            command_id: req.command_id,
        };
        let response: ObjectGetResponse = self.dispatch(&req.origin, "object.get", data).await?;
        Response::ok(ObjectServiceGetResponse {
            version: Some(response.version),
            state: response.state.as_ref().map(internal_to_proto_value).into(),
            receipt: response.receipt.map(receipt_to_proto).into(),
            ..Default::default()
        })
    }

    async fn turn<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ObjectServiceTurnRequest>,
    ) -> connectrpc::ServiceResult<ObjectServiceTurnResponse> {
        let req = request.to_owned_message();
        let data = serde_json::json!({
            "name": req.name, "key": req.key, "action": req.action,
            "leaseMs": req.lease_ms, "turnToken": req.turn_token, "waiterId": req.waiter_id
        });
        let response: protocol::ObjectTurnResponse =
            self.dispatch(&req.origin, "object.turn", data).await?;
        Response::ok(ObjectServiceTurnResponse {
            granted: Some(response.granted),
            turn_token: response.turn_token,
            position: response.position,
            ..Default::default()
        })
    }

    async fn commit<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ObjectServiceCommitRequest>,
    ) -> connectrpc::ServiceResult<ObjectServiceCommitResponse> {
        let req = request.to_owned_message();
        let response = self.commit_object(req, None).await?;
        Response::ok(ObjectServiceCommitResponse {
            version: Some(response.version),
            committed: Some(response.committed),
            duplicate: Some(response.duplicate),
            receipt: response.receipt.map(receipt_to_proto).into(),
            ..Default::default()
        })
    }

    async fn commit_turn<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ObjectServiceCommitTurnRequest>,
    ) -> connectrpc::ServiceResult<ObjectServiceCommitTurnResponse> {
        let req = request.to_owned_message();
        let write = ObjectServiceCommitRequest {
            origin: req.origin,
            name: req.name,
            key: req.key,
            expected_version: req.expected_version,
            state: req.state,
            command_id: req.command_id,
            fingerprint: req.fingerprint,
            result: req.result,
            ..Default::default()
        };
        let response = self.commit_object(write, Some(req.turn_token)).await?;
        Response::ok(ObjectServiceCommitTurnResponse {
            version: Some(response.version),
            committed: Some(response.committed),
            duplicate: Some(response.duplicate),
            receipt: response.receipt.map(receipt_to_proto).into(),
            ..Default::default()
        })
    }
}

impl ObjectServiceImpl {
    async fn commit_object(
        &self,
        req: ObjectServiceCommitRequest,
        turn_token: Option<String>,
    ) -> Result<ObjectCommitResponse, ConnectError> {
        let expected_version = req.expected_version.ok_or_else(|| {
            ConnectError::new(ErrorCode::InvalidArgument, "expectedVersion required")
        })?;
        let state = req
            .state
            .into_option()
            .ok_or_else(|| ConnectError::new(ErrorCode::InvalidArgument, "state required"))?;
        let data = ObjectCommitData {
            turn_token,
            name: req.name,
            key: req.key,
            expected_version,
            state: proto_to_internal_value(Some(state)),
            command_id: req.command_id,
            fingerprint: req.fingerprint,
            result: req
                .result
                .into_option()
                .map(|v| proto_to_internal_value(Some(v))),
        };
        let kind = if data.turn_token.is_some() {
            "object.turn.commit"
        } else {
            "object.commit"
        };
        self.dispatch(&req.origin, kind, data).await
    }
}
