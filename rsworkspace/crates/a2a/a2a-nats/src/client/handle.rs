//! `A2aClient` — JSON-RPC client facade over NATS request/reply + JetStream.
//!
//! The struct holds the request/reply path (prefix + agent id + caller principal +
//! NATS + JetStream) plus the ingress overlay (talk to the agent directly, or route
//! via a gateway with a minted caller JWT). Per-operation methods (`message_send`,
//! `tasks_get`, `message_stream`, …) land in their dedicated PRs so each operation's
//! wire contract is reviewed on its own.
//!
//! Every subject the client publishes or consumes embeds the caller principal at
//! the position ADR#0082 fixes, so the client can only speak for the principal its
//! connection's allow list names.

use std::time::Duration;

use a2a::agent_card::AgentCard;
use a2a::event::StreamResponse;
use a2a::jsonrpc::methods;
use a2a::types::{
    CancelTaskRequest, DeleteTaskPushNotificationConfigRequest, GetExtendedAgentCardRequest,
    GetTaskPushNotificationConfigRequest, GetTaskRequest, ListTaskPushNotificationConfigsRequest,
    ListTaskPushNotificationConfigsResponse, ListTasksRequest, ListTasksResponse, SendMessageRequest,
    SendMessageResponse, SubscribeToTaskRequest, Task, TaskPushNotificationConfig,
};
use a2a_identity_types::MintedUserJwt;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::RequestClient;
use trogon_nats::jetstream::{JetStreamCreateConsumer, JetStreamGetStream, JsAck, JsMessageOf, JsMessageRef};

use crate::a2a_prefix::A2aPrefix;
use crate::agent_id::A2aAgentId;
use crate::constants::{DEFAULT_OPERATION_TIMEOUT, MIN_TIMEOUT_SECS};
use crate::gateway_ingress::gateway_ingress_subject_from_agent_subject;
use crate::nats::subjects::agents::{
    AgentCardSubject, MessageSendSubject, MessageStreamSubject, PushDeleteSubject, PushGetSubject, PushListSubject,
    PushSetSubject, TasksCancelSubject, TasksGetSubject, TasksListSubject, TasksResubscribeSubject,
};
use crate::req_id::ReqId;
use crate::task_id::A2aTaskId;

use super::error::ClientError;
use super::event_stream::TypedEventStream;
use super::resubscribe::open_resubscribe_stream;
use super::streaming::{StreamingRequest, send_streaming_validated};
use super::unary::send_unary_validated;
use super::validated::ValidatedRpc;

/// Whether `A2aClient` publishes to `{prefix}.v1.agents.{agent_id}.{kind}.{id}.…`
/// (talking to the agent directly on a trusted NATS connection) or to
/// `{prefix}.v1.gateway.{agent_id}.{kind}.{id}.…` with a minted caller JWT (going
/// through the policy edge).
#[derive(Clone, Debug)]
#[allow(dead_code)] // GatewayIngress JWT is unwrapped by per-operation methods that land afterward
enum ClientIngressTarget {
    AgentSubjects,
    GatewayIngress(MintedUserJwt),
}

#[derive(Clone)]
#[allow(dead_code)] // js is read by per-operation methods that land afterward
pub struct A2aClient<N, J> {
    prefix: A2aPrefix,
    agent_id: A2aAgentId,
    caller: SubjectPrincipal,
    operation_timeout: Duration,
    nats: N,
    js: J,
    ingress: ClientIngressTarget,
}

impl<N, J> A2aClient<N, J> {
    /// `caller` is the principal every subject of this client embeds; it must be the
    /// one the connection's allow list names, which an adapter reads from its minted
    /// caller JWT with [`MintedUserJwt::subject_principal`].
    pub fn new(prefix: A2aPrefix, agent_id: A2aAgentId, caller: SubjectPrincipal, nats: N, js: J) -> Self {
        Self {
            prefix,
            agent_id,
            caller,
            operation_timeout: DEFAULT_OPERATION_TIMEOUT,
            nats,
            js,
            ingress: ClientIngressTarget::AgentSubjects,
        }
    }

    #[must_use]
    pub fn with_operation_timeout(mut self, timeout: Duration) -> Self {
        self.operation_timeout = timeout.max(Duration::from_secs(MIN_TIMEOUT_SECS));
        self
    }

    /// Routes unary / bootstrap RPCs through `a2a-gateway`: subjects become
    /// `{prefix}.v1.gateway.{agent_id}.{kind}.{id}.{method…}` (see
    /// [`gateway_ingress_subject_from_agent_subject`]), with `caller_jwt`
    /// attached as the caller-JWT header on every gateway publish.
    ///
    /// Refresh and replace the JWT on the client when a per-operation call
    /// returns [`ClientError::GatewayCallerJwtExpired`].
    #[must_use]
    pub fn routing_via_gateway_ingress(mut self, caller_jwt: MintedUserJwt) -> Self {
        self.ingress = ClientIngressTarget::GatewayIngress(caller_jwt);
        self
    }

    /// Default (direct) routing to `{prefix}.v1.agents.{agent_id}.{kind}.{id}.{method…}`.
    #[must_use]
    pub fn routing_to_agent(mut self) -> Self {
        self.ingress = ClientIngressTarget::AgentSubjects;
        self
    }

    pub fn agent_id(&self) -> &A2aAgentId {
        &self.agent_id
    }

    pub fn caller(&self) -> &SubjectPrincipal {
        &self.caller
    }

    pub(super) fn prefix(&self) -> &A2aPrefix {
        &self.prefix
    }

    pub(super) fn operation_timeout(&self) -> Duration {
        self.operation_timeout
    }

    pub(super) fn gateway_caller_jwt(&self) -> Option<&MintedUserJwt> {
        match &self.ingress {
            ClientIngressTarget::AgentSubjects => None,
            ClientIngressTarget::GatewayIngress(jwt) => Some(jwt),
        }
    }

    pub(super) fn outbound_rpc_subject(&self, agent_subject: String) -> Result<String, ClientError> {
        match &self.ingress {
            ClientIngressTarget::AgentSubjects => Ok(agent_subject),
            ClientIngressTarget::GatewayIngress(_) => {
                gateway_ingress_subject_from_agent_subject(&agent_subject, &self.prefix)
                    .ok_or(ClientError::InvalidRpcSubjectOverlay)
            }
        }
    }
}

impl<N, J> A2aClient<N, J>
where
    N: RequestClient,
{
    pub async fn tasks_cancel_validated(&self, req: &CancelTaskRequest) -> Result<ValidatedRpc<Task>, ClientError> {
        let subject = self
            .outbound_rpc_subject(TasksCancelSubject::new(self.prefix(), &self.agent_id, &self.caller).to_string())?;
        let req_id = ReqId::new();
        send_unary_validated(
            &self.nats,
            &subject,
            methods::CANCEL_TASK,
            req,
            &req_id,
            self.operation_timeout(),
            self.gateway_caller_jwt(),
        )
        .await
    }

    pub async fn tasks_cancel(&self, req: &CancelTaskRequest) -> Result<Task, ClientError> {
        Ok(self.tasks_cancel_validated(req).await?.value)
    }

    pub async fn tasks_list_validated(
        &self,
        req: &ListTasksRequest,
    ) -> Result<ValidatedRpc<ListTasksResponse>, ClientError> {
        let subject =
            self.outbound_rpc_subject(TasksListSubject::new(self.prefix(), &self.agent_id, &self.caller).to_string())?;
        let req_id = ReqId::new();
        send_unary_validated(
            &self.nats,
            &subject,
            methods::LIST_TASKS,
            req,
            &req_id,
            self.operation_timeout(),
            self.gateway_caller_jwt(),
        )
        .await
    }

    pub async fn tasks_list(&self, req: &ListTasksRequest) -> Result<ListTasksResponse, ClientError> {
        Ok(self.tasks_list_validated(req).await?.value)
    }

    pub async fn tasks_get_validated(&self, req: &GetTaskRequest) -> Result<ValidatedRpc<Task>, ClientError> {
        let subject =
            self.outbound_rpc_subject(TasksGetSubject::new(self.prefix(), &self.agent_id, &self.caller).to_string())?;
        let req_id = ReqId::new();
        send_unary_validated(
            &self.nats,
            &subject,
            methods::GET_TASK,
            req,
            &req_id,
            self.operation_timeout(),
            self.gateway_caller_jwt(),
        )
        .await
    }

    pub async fn tasks_get(&self, req: &GetTaskRequest) -> Result<Task, ClientError> {
        Ok(self.tasks_get_validated(req).await?.value)
    }

    pub async fn message_send_validated(
        &self,
        req: &SendMessageRequest,
    ) -> Result<ValidatedRpc<SendMessageResponse>, ClientError> {
        let subject = self
            .outbound_rpc_subject(MessageSendSubject::new(self.prefix(), &self.agent_id, &self.caller).to_string())?;
        let req_id = ReqId::new();
        send_unary_validated(
            &self.nats,
            &subject,
            methods::SEND_MESSAGE,
            req,
            &req_id,
            self.operation_timeout(),
            self.gateway_caller_jwt(),
        )
        .await
    }

    pub async fn message_send(&self, req: &SendMessageRequest) -> Result<SendMessageResponse, ClientError> {
        Ok(self.message_send_validated(req).await?.value)
    }

    pub async fn push_delete_validated(
        &self,
        req: &DeleteTaskPushNotificationConfigRequest,
    ) -> Result<ValidatedRpc<()>, ClientError> {
        let subject =
            self.outbound_rpc_subject(PushDeleteSubject::new(self.prefix(), &self.agent_id, &self.caller).to_string())?;
        let req_id = ReqId::new();
        send_unary_validated(
            &self.nats,
            &subject,
            methods::DELETE_PUSH_CONFIG,
            req,
            &req_id,
            self.operation_timeout(),
            self.gateway_caller_jwt(),
        )
        .await
    }

    pub async fn push_delete(&self, req: &DeleteTaskPushNotificationConfigRequest) -> Result<(), ClientError> {
        self.push_delete_validated(req).await?;
        Ok(())
    }

    pub async fn push_list_validated(
        &self,
        req: &ListTaskPushNotificationConfigsRequest,
    ) -> Result<ValidatedRpc<ListTaskPushNotificationConfigsResponse>, ClientError> {
        let subject =
            self.outbound_rpc_subject(PushListSubject::new(self.prefix(), &self.agent_id, &self.caller).to_string())?;
        let req_id = ReqId::new();
        send_unary_validated(
            &self.nats,
            &subject,
            methods::LIST_PUSH_CONFIGS,
            req,
            &req_id,
            self.operation_timeout(),
            self.gateway_caller_jwt(),
        )
        .await
    }

    pub async fn push_list(
        &self,
        req: &ListTaskPushNotificationConfigsRequest,
    ) -> Result<ListTaskPushNotificationConfigsResponse, ClientError> {
        Ok(self.push_list_validated(req).await?.value)
    }

    pub async fn push_get_validated(
        &self,
        req: &GetTaskPushNotificationConfigRequest,
    ) -> Result<ValidatedRpc<TaskPushNotificationConfig>, ClientError> {
        let subject =
            self.outbound_rpc_subject(PushGetSubject::new(self.prefix(), &self.agent_id, &self.caller).to_string())?;
        let req_id = ReqId::new();
        send_unary_validated(
            &self.nats,
            &subject,
            methods::GET_PUSH_CONFIG,
            req,
            &req_id,
            self.operation_timeout(),
            self.gateway_caller_jwt(),
        )
        .await
    }

    pub async fn push_get(
        &self,
        req: &GetTaskPushNotificationConfigRequest,
    ) -> Result<TaskPushNotificationConfig, ClientError> {
        Ok(self.push_get_validated(req).await?.value)
    }

    pub async fn push_set_validated(
        &self,
        req: &TaskPushNotificationConfig,
    ) -> Result<ValidatedRpc<TaskPushNotificationConfig>, ClientError> {
        let subject =
            self.outbound_rpc_subject(PushSetSubject::new(self.prefix(), &self.agent_id, &self.caller).to_string())?;
        let req_id = ReqId::new();
        send_unary_validated(
            &self.nats,
            &subject,
            methods::CREATE_PUSH_CONFIG,
            req,
            &req_id,
            self.operation_timeout(),
            self.gateway_caller_jwt(),
        )
        .await
    }

    pub async fn push_set(&self, req: &TaskPushNotificationConfig) -> Result<TaskPushNotificationConfig, ClientError> {
        Ok(self.push_set_validated(req).await?.value)
    }

    pub async fn agent_card_validated(&self) -> Result<ValidatedRpc<AgentCard>, ClientError> {
        let subject =
            self.outbound_rpc_subject(AgentCardSubject::new(self.prefix(), &self.agent_id, &self.caller).to_string())?;
        let req_id = ReqId::new();
        let req = GetExtendedAgentCardRequest { tenant: None };
        send_unary_validated(
            &self.nats,
            &subject,
            methods::GET_EXTENDED_AGENT_CARD,
            &req,
            &req_id,
            self.operation_timeout(),
            self.gateway_caller_jwt(),
        )
        .await
    }

    pub async fn agent_card(&self) -> Result<AgentCard, ClientError> {
        Ok(self.agent_card_validated().await?.value)
    }
}

impl<N, J> A2aClient<N, J>
where
    N: RequestClient,
    J: JetStreamGetStream,
    JsMessageOf<J>: JsMessageRef + JsAck<Error: std::fmt::Display + Send + 'static> + Send + 'static,
    <J as JetStreamGetStream>::Stream: Send + 'static,
    <<J as JetStreamGetStream>::Stream as JetStreamCreateConsumer>::Consumer: Send + 'static,
    <<<J as JetStreamGetStream>::Stream as JetStreamCreateConsumer>::Consumer as trogon_nats::jetstream::JetStreamConsumer>::Messages: Send + 'static,
    <<<J as JetStreamGetStream>::Stream as JetStreamCreateConsumer>::Consumer as trogon_nats::jetstream::JetStreamConsumer>::MessagesError: std::fmt::Display + Send + 'static,
    <<<J as JetStreamGetStream>::Stream as JetStreamCreateConsumer>::Consumer as trogon_nats::jetstream::JetStreamConsumer>::StreamError: std::fmt::Display + Send + 'static,
{
    pub async fn tasks_resubscribe_validated(
        &self,
        task_id: &A2aTaskId,
        last_seq: u64,
    ) -> Result<(ValidatedRpc<StreamResponse>, TypedEventStream), ClientError> {
        let subject =
            self.outbound_rpc_subject(TasksResubscribeSubject::new(self.prefix(), &self.agent_id, &self.caller).to_string())?;
        let req_id = ReqId::new();
        let req = SubscribeToTaskRequest {
            id: task_id.as_str().to_owned(),
            tenant: None,
        };
        let snapshot = send_unary_validated(
            &self.nats,
            &subject,
            methods::SUBSCRIBE_TO_TASK,
            &req,
            &req_id,
            self.operation_timeout(),
            self.gateway_caller_jwt(),
        )
        .await?;
        let stream = open_resubscribe_stream(&self.js, self.prefix(), task_id, &self.caller, last_seq).await?;
        Ok((snapshot, stream))
    }

    pub async fn tasks_resubscribe(
        &self,
        task_id: &A2aTaskId,
        last_seq: u64,
    ) -> Result<(StreamResponse, TypedEventStream), ClientError> {
        let (snapshot, stream) = self.tasks_resubscribe_validated(task_id, last_seq).await?;
        Ok((snapshot.value, stream))
    }

    pub async fn message_stream_validated(
        &self,
        req: &SendMessageRequest,
    ) -> Result<(ValidatedRpc<SendMessageResponse>, TypedEventStream), ClientError> {
        let subject = self.outbound_rpc_subject(MessageStreamSubject::new(self.prefix(), &self.agent_id, &self.caller).to_string())?;
        let req_id = ReqId::new();
        let ctx = StreamingRequest {
            nats: &self.nats,
            js: &self.js,
            subject: subject.as_str(),
            method: methods::SEND_STREAMING_MESSAGE,
            req_id: &req_id,
            prefix: self.prefix(),
            caller: &self.caller,
            op_timeout: self.operation_timeout(),
            gateway_caller_jwt: self.gateway_caller_jwt(),
        };
        send_streaming_validated(ctx, req).await
    }

    pub async fn message_stream(
        &self,
        req: &SendMessageRequest,
    ) -> Result<(SendMessageResponse, TypedEventStream), ClientError> {
        let (bootstrap, stream) = self.message_stream_validated(req).await?;
        Ok((bootstrap.value, stream))
    }
}

#[cfg(test)]
mod tests;
