use connectrpc::{ConnectError, ErrorCode, RequestContext, Response, ServiceRequest};

use super::{cas_dispatch, status_to_rpc_error, RouterState};
use crate::connectrpc::bridge::{
    extract_error_message, extract_status, internal_to_proto_value, make_req,
    proto_to_internal_value,
};
use crate::connectrpc::proto::durable_nats::v1::{
    ActorChild, ActorInspectionEntry, ActorInstruction, CommitObjectRequest, CommitObjectResponse,
    CommitObjectTurnRequest, CommitObjectTurnResponse, GetObjectRequest, GetObjectResponse,
    InvokeObjectRequest, InvokeObjectResponse, ObjectReceipt, ObjectService, TurnObjectRequest,
    TurnObjectResponse,
};
use crate::protocol::{
    self, ObjectCommitData, ObjectCommitResponse, ObjectGetData, ObjectGetResponse,
};

pub(super) struct ObjectServiceImpl(pub(super) std::sync::Arc<RouterState>);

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
    child: Option<ActorChild>,
    #[serde(default)]
    instructions: Vec<ActorInstruction>,
    #[serde(default)]
    entries: Vec<ActorInspectionEntry>,
    next_sequence: Option<u32>,
}

#[allow(refining_impl_trait, clippy::needless_lifetimes)]
impl ObjectService for ObjectServiceImpl {
    async fn invoke_object<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, InvokeObjectRequest>,
    ) -> connectrpc::ServiceResult<InvokeObjectResponse> {
        let req = request.to_owned_message();
        let value = |v| proto_to_internal_value(Some(v));
        let action = req.action.clone();
        let mut data = serde_json::json!({
            "name": req.name, "action": action, "key": req.key, "method": req.method,
            "invocationId": req.invocation_id, "leaseMs": req.lease_ms, "maxAttempts": req.max_attempts,
            "turnToken": req.turn_token, "checkpointIndex": req.checkpoint_index,
            "retryable": req.retryable, "input": req.input.into_option().map(value),
            "state": req.state.into_option().map(value), "progress": req.progress.into_option().map(value),
            "result": req.result.into_option().map(value),
            "waitId": req.wait_id, "value": req.value.into_option().map(value),
            "instruction": req.instruction.into_option().map(value),
            "messageId": req.message_id, "targetName": req.target_name, "targetKey": req.target_key,
            "payload": req.payload.into_option().map(value),
            "childInvocationId": req.child_invocation_id, "instructionId": req.instruction_id,
            "ackSteeringThrough": req.ack_steering_through,
            "afterSequence": req.after_sequence, "limit": req.limit,
        });
        // Empty batches are omitted. Non-empty batches remain visible to the
        // strict invocation parser, which rejects them on other actions.
        if !req.messages.is_empty() {
            data["messages"] = serde_json::Value::Array(
                req.messages
                    .into_iter()
                    .map(|m| {
                        serde_json::json!({
                            "messageId": m.message_id, "targetName": m.target_name,
                            "targetKey": m.target_key, "payload": m.payload.into_option().map(value)
                        })
                    })
                    .collect(),
            );
        }
        data.as_object_mut()
            .expect("invocation object")
            .retain(|_, v| !v.is_null());
        let r: InvocationReply = self.dispatch(&req.origin, "object.invoke", data).await?;
        Response::ok(InvokeObjectResponse {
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
            child: r.child.into(),
            instructions: r.instructions,
            entries: r.entries,
            next_sequence: r.next_sequence,
            ..Default::default()
        })
    }

    async fn get_object<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, GetObjectRequest>,
    ) -> connectrpc::ServiceResult<GetObjectResponse> {
        let req = request.to_owned_message();
        let data = ObjectGetData {
            name: req.name,
            key: req.key,
            command_id: req.command_id,
        };
        let response: ObjectGetResponse = self.dispatch(&req.origin, "object.get", data).await?;
        Response::ok(GetObjectResponse {
            version: Some(response.version),
            state: response.state.as_ref().map(internal_to_proto_value).into(),
            receipt: response.receipt.map(receipt_to_proto).into(),
            ..Default::default()
        })
    }

    async fn turn_object<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, TurnObjectRequest>,
    ) -> connectrpc::ServiceResult<TurnObjectResponse> {
        let req = request.to_owned_message();
        let data = serde_json::json!({
            "name": req.name, "key": req.key, "action": req.action,
            "leaseMs": req.lease_ms, "turnToken": req.turn_token, "waiterId": req.waiter_id
        });
        let response: protocol::ObjectTurnResponse =
            self.dispatch(&req.origin, "object.turn", data).await?;
        Response::ok(TurnObjectResponse {
            granted: Some(response.granted),
            turn_token: response.turn_token,
            position: response.position,
            ..Default::default()
        })
    }

    async fn commit_object<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CommitObjectRequest>,
    ) -> connectrpc::ServiceResult<CommitObjectResponse> {
        let req = request.to_owned_message();
        let response = self.commit_object(req, None).await?;
        Response::ok(CommitObjectResponse {
            version: Some(response.version),
            committed: Some(response.committed),
            duplicate: Some(response.duplicate),
            receipt: response.receipt.map(receipt_to_proto).into(),
            ..Default::default()
        })
    }

    async fn commit_object_turn<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CommitObjectTurnRequest>,
    ) -> connectrpc::ServiceResult<CommitObjectTurnResponse> {
        let req = request.to_owned_message();
        let write = CommitObjectRequest {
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
        let turn_token = (!req.turn_token.is_empty()).then_some(req.turn_token);
        let response = self.commit_object(write, turn_token).await?;
        Response::ok(CommitObjectTurnResponse {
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
        req: CommitObjectRequest,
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
