use std::collections::BTreeSet;
use std::fmt;
use std::future::Future as _;
use std::time::Duration;

use rmcp::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{RequestContext, RoleServer};
use serde_json::Value;
use tokio::sync::{Mutex, Notify, OnceCell, watch};
use tokio_util::sync::CancellationToken;
use trogon_peer::{AttachmentRef, BatchId};
use trogon_peer_context::{PeerContext, PeerContextError};
use trogonai_proto::peers::v1alpha1 as v1;

use crate::backend::{DetachPeer, HeartbeatPeer};
use crate::connector_config::ConnectorConfig;
use crate::constants::{DIRECTORY_BUDGET, DIRECTORY_MARGIN};
use crate::detach_hook_input::DetachHookInput;
use crate::detach_tool::detach_tool;
use crate::model_operation::ModelOperation;
use crate::model_text::quoted;
use crate::model_tool_definitions::model_tool;
use crate::model_tools;
use crate::native_binding::NativeBinding;
use crate::peer_directory::PeerDirectory;
use crate::peer_mcp_error_content::PeerMcpErrorContent;
use crate::prompt_hook_context::PromptHookContext;
use crate::prompt_hook_event::PromptHookEvent;
use crate::prompt_hook_input::PromptHookInput;
use crate::prompt_hook_output::PromptHookOutput;
use crate::prompt_tool::prompt_tool;
use crate::team_host::{NoTeam, TeamToolHost, TeamTools};
use crate::{
    AcknowledgePeerBatch, ConnectorConfigInput, EnrollPeer, PeerMcpError, PreparePeerBatch, ReadPeerMessageStatus,
    ReadPeerRoster, SendPeerMessage,
};

#[cfg(test)]
mod tests;

pub struct PeerMcp<B, Team = NoTeam> {
    backend: B,
    team: Team,
    config: ConnectorConfig,
    binding: OnceCell<Mutex<NativeBinding>>,
    operation: Mutex<()>,
    stopped: CancellationToken,
    bound: Notify,
    prompt_arrived: Notify,
    directory: Mutex<PeerDirectory>,
    pending_batch: Mutex<Option<BatchId>>,
}

impl<B, Team> fmt::Debug for PeerMcp<B, Team> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("PeerMcp").finish_non_exhaustive()
    }
}

impl<B> PeerMcp<B, NoTeam>
where
    B: EnrollPeer
        + PreparePeerBatch
        + ReadPeerRoster
        + SendPeerMessage
        + ReadPeerMessageStatus
        + AcknowledgePeerBatch
        + HeartbeatPeer
        + DetachPeer,
{
    pub fn new(backend: B, config: ConnectorConfigInput) -> Result<Self, PeerMcpError> {
        Self::build(backend, NoTeam, config)
    }
}

impl<B, C, W, J> PeerMcp<B, TeamTools<C, W, J>>
where
    B: EnrollPeer
        + PreparePeerBatch
        + ReadPeerRoster
        + SendPeerMessage
        + ReadPeerMessageStatus
        + AcknowledgePeerBatch
        + HeartbeatPeer
        + DetachPeer,
    TeamTools<C, W, J>: TeamToolHost,
{
    pub fn with_team(backend: B, config: ConnectorConfigInput, team: TeamTools<C, W, J>) -> Result<Self, PeerMcpError> {
        Self::build(backend, team, config)
    }
}

impl<B, Team> PeerMcp<B, Team>
where
    B: EnrollPeer
        + PreparePeerBatch
        + ReadPeerRoster
        + SendPeerMessage
        + ReadPeerMessageStatus
        + AcknowledgePeerBatch
        + HeartbeatPeer
        + DetachPeer,
    Team: TeamToolHost,
{
    fn build(backend: B, team: Team, config: ConnectorConfigInput) -> Result<Self, PeerMcpError> {
        let config = ConnectorConfig::try_from(config).map_err(PeerMcpError::InvalidConfig)?;
        Ok(Self {
            backend,
            team,
            config,
            binding: OnceCell::new(),
            operation: Mutex::new(()),
            stopped: CancellationToken::new(),
            bound: Notify::new(),
            prompt_arrived: Notify::new(),
            directory: Mutex::default(),
            pending_batch: Mutex::default(),
        })
    }

    pub async fn run_heartbeat(&self, availability: crate::AvailabilityObservation) {
        let (binding, attachment) = loop {
            let notified = self.bound.notified();
            if let Some(binding) = self.binding.get()
                && let Some(attachment) = binding.lock().await.attachment_subscription()
            {
                break (binding, attachment);
            }
            tokio::select! {
                biased;
                _ = self.stopped.cancelled() => return,
                _ = notified => {},
            }
        };
        let period = Duration::from_secs(2);
        let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = self.stopped.cancelled() => return,
                _ = interval.tick() => {},
            }
            tokio::select! {
                biased;
                _ = self.stopped.cancelled() => return,
                _ = tokio::time::timeout(period, self.heartbeat_once(availability, binding, &attachment)) => {},
            }
        }
    }

    async fn heartbeat_once(
        &self,
        availability: crate::AvailabilityObservation,
        binding: &Mutex<NativeBinding>,
        attachment: &watch::Receiver<AttachmentRef>,
    ) {
        let prompted = self.prompt_arrived.notified();
        tokio::pin!(prompted);
        prompted.as_mut().enable();
        tokio::select! {
            biased;
            _ = &mut prompted => {},
            _ = async {
                let _operation = self.operation.lock().await;
                if binding.lock().await.attachment().is_none() {
                    return;
                }
                let attachment = attachment.borrow().clone();
                let _result = self
                    .backend
                    .heartbeat(v1::HeartbeatRequest {
                        attachment_ref: crate::model_tools::wire_attachment(&attachment).into(),
                        availability: Some(availability.wire().into()),
                        ..Default::default()
                    })
                    .await;
            } => {},
        }
    }

    pub async fn shutdown(&self) -> Result<(), PeerMcpError> {
        self.stopped.cancel();
        self.detach_bound().await
    }

    async fn detach_hook(&self, request: CallToolRequestParams) -> Result<CallToolResult, PeerMcpError> {
        let input: DetachHookInput = serde_json::from_value(Value::Object(request.arguments.unwrap_or_default()))
            .map_err(PeerMcpError::InvalidArguments)?;
        let session = input.into_session()?;
        let Some(binding) = self.binding.get() else {
            return Ok(CallToolResult::success(Vec::new()));
        };
        {
            let current = binding.lock().await;
            if current.native_session_id() != &session {
                return Err(PeerMcpError::NativeSessionChanged);
            }
            self.stopped.cancel();
        }
        self.detach_bound().await?;
        Ok(CallToolResult::success(Vec::new()))
    }

    async fn detach_bound(&self) -> Result<(), PeerMcpError> {
        tokio::time::timeout(Duration::from_secs(1), async {
            let _operation = self.operation.lock().await;
            let Some(binding) = self.binding.get() else {
                return Ok(());
            };
            let current = binding.lock().await;
            if current.detach_confirmed() {
                return Ok(());
            }
            let attachment = current.attachment().ok_or(PeerMcpError::EnrollmentUncertain)?;
            drop(current);
            self.backend
                .detach(v1::DetachRequest {
                    attachment_ref: crate::model_tools::wire_attachment(&attachment).into(),
                })
                .await
                .map_err(|error| PeerMcpError::Detach(Box::new(error)))?;
            binding.lock().await.confirm_detach();
            Ok(())
        })
        .await
        .map_err(|_| PeerMcpError::DetachDeadline)?
    }

    pub async fn invoke(&self, request: CallToolRequestParams) -> Result<CallToolResult, PeerMcpError> {
        let tool_name = request.name.clone();
        let operation = match tool_name.as_ref() {
            "peer_prompt_hook" => {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                return tokio::select! {
                    biased;
                    _ = self.stopped.cancelled() => Err(PeerMcpError::Detached),
                    result = tokio::time::timeout_at(deadline, self.prompt_hook(request, deadline)) => {
                        let result = result.map_err(|_| PeerMcpError::PromptDeadline)?;
                        if tokio::time::Instant::now() > deadline {
                            return Err(PeerMcpError::PromptDeadline);
                        }
                        result
                    }
                };
            }
            "peer_detach_hook" => return self.detach_hook(request).await,
            "peer_roster" => ModelOperation::Roster,
            "peer_send" => ModelOperation::Send,
            "peer_status" => ModelOperation::Status,
            "peer_acknowledge_batch" => ModelOperation::Acknowledge,
            name if self.team.get_tool(name).is_some() => ModelOperation::Team,
            _ => return Err(PeerMcpError::UnsupportedTool),
        };
        if self.stopped.is_cancelled() {
            return Err(PeerMcpError::Detached);
        }
        let _operation = self.operation.lock().await;
        if self.stopped.is_cancelled() {
            return Err(PeerMcpError::Detached);
        }
        let binding = self.binding.get().ok_or(PeerMcpError::Unbound)?;
        let attachment = binding
            .lock()
            .await
            .attachment()
            .ok_or(PeerMcpError::EnrollmentUncertain)?;
        match operation {
            ModelOperation::Team => self.team.invoke(tool_name.as_ref(), request).await,
            ModelOperation::Roster => model_tools::roster(&self.backend, request, &attachment, &self.directory).await,
            ModelOperation::Send => {
                model_tools::send(&self.backend, request, &attachment, &self.config, &self.directory).await
            }
            ModelOperation::Status => model_tools::status(&self.backend, request, &attachment, &self.config).await,
            ModelOperation::Acknowledge => {
                model_tools::acknowledge(&self.backend, request, &attachment, &self.pending_batch).await
            }
        }
    }

    async fn prompt_hook(
        &self,
        request: CallToolRequestParams,
        deadline: tokio::time::Instant,
    ) -> Result<CallToolResult, PeerMcpError> {
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        let input: PromptHookInput = serde_json::from_value(arguments).map_err(PeerMcpError::InvalidArguments)?;
        let (session_id, prompt_id) = input.into_identity()?;
        if let Some(binding) = self.binding.get()
            && binding.lock().await.native_session_id() != &session_id
        {
            return Err(PeerMcpError::NativeSessionChanged);
        }
        let operation = self.operation.lock();
        tokio::pin!(operation);
        let _operation = std::future::poll_fn(|cx| {
            // Queue the prompt before a cancelled heartbeat can release the lock.
            let acquired = operation.as_mut().poll(cx);
            self.prompt_arrived.notify_waiters();
            acquired
        })
        .await;
        if tokio::time::Instant::now() > deadline {
            return Err(PeerMcpError::PromptDeadline);
        }
        let binding = self
            .binding
            .get_or_init(|| async { Mutex::new(NativeBinding::new(session_id.clone())) })
            .await;
        let session = {
            let mut current = binding.lock().await;
            if current.native_session_id() != &session_id {
                return Err(PeerMcpError::NativeSessionChanged);
            }
            current.enrollment_started();
            current.native_session_id().clone()
        };
        let enrollment = self
            .backend
            .enroll(v1::EnrollRequest {
                installation_id: Some(self.config.installation_id().as_str().to_owned()),
                native_session_id: Some(session.as_str().to_owned()),
                connector_id: Some(self.config.connector_id().as_str().to_owned()),
                collaboration_ref: Some(self.config.collaboration_ref().as_str().to_owned()),
                display_name: Some(self.config.display_name().as_str().to_owned()),
            })
            .await
            .map_err(|error| PeerMcpError::Enroll(Box::new(error)))?;
        let attachment = binding.lock().await.revalidate(&enrollment, &self.config)?;
        self.bound.notify_one();
        let response = self
            .backend
            .prepare_batch(v1::PrepareBatchRequest {
                attachment_ref: v1::AttachmentRef {
                    peer_id: Some(attachment.peer_id().as_str().to_owned()),
                    connector_id: Some(attachment.connector_id().as_str().to_owned()),
                    generation: Some(attachment.generation()),
                }
                .into(),
                prompt_id: prompt_id.map(|id| id.as_str().to_owned()),
                expected_request_id: None,
                reserve_turn_for: None,
            })
            .await
            .map_err(|error| PeerMcpError::Prepare(Box::new(error)))?;
        let context = match response.batch.as_option() {
            None if response.messages.is_empty() => {
                if matches!(
                    response
                        .content_availability
                        .as_ref()
                        .and_then(|availability| availability.as_known()),
                    Some(v1::ContentAvailability::CONTENT_AVAILABILITY_RETRY_UNAVAILABLE)
                ) {
                    return Err(contract_error());
                }
                *self.pending_batch.lock().await = None;
                String::new()
            }
            None => return Err(contract_error()),
            Some(batch) => {
                match response
                    .content_availability
                    .as_ref()
                    .and_then(|availability| availability.as_known())
                {
                    Some(v1::ContentAvailability::CONTENT_AVAILABILITY_AVAILABLE) => {}
                    Some(v1::ContentAvailability::CONTENT_AVAILABILITY_RETRY_UNAVAILABLE) => {
                        return Err(PeerMcpError::RetryContentUnavailable);
                    }
                    _ => return Err(contract_error()),
                }
                for message in &response.messages {
                    let metadata = message.metadata.as_option().ok_or_else(contract_error)?;
                    if metadata.recipient_peer_id.as_deref() != Some(attachment.peer_id().as_str())
                        || metadata.collaboration_ref.as_deref() != Some(self.config.collaboration_ref().as_str())
                    {
                        return Err(contract_error());
                    }
                }
                let rendered = PeerContext::render(batch, &response.messages).map_err(PeerMcpError::InvalidBatch)?;
                let batch_id = batch
                    .batch_id
                    .as_deref()
                    .and_then(|id| BatchId::new(id).ok())
                    .ok_or_else(contract_error)?;
                let guide = self
                    .reply_guide(&attachment, &batch_id, &response.messages, deadline)
                    .await;
                *self.pending_batch.lock().await = Some(batch_id);
                format!("{guide}\n{}", rendered.as_str())
            }
        };
        let output = PromptHookOutput {
            hook_specific_output: PromptHookContext {
                hook_event_name: PromptHookEvent::UserPromptSubmit,
                additional_context: &context,
            },
        };
        let value = serde_json::to_value(output).map_err(PeerMcpError::Encode)?;
        let text = serde_json::to_string(&value).map_err(PeerMcpError::Encode)?;
        Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
    }
}

impl<B: ReadPeerRoster, Team> PeerMcp<B, Team> {
    /// Connector-written lines ahead of the batch: who sent it, how to answer, and what to acknowledge.
    async fn reply_guide(
        &self,
        attachment: &AttachmentRef,
        batch_id: &BatchId,
        messages: &[v1::PreparedMessage],
        deadline: tokio::time::Instant,
    ) -> String {
        let senders: BTreeSet<&str> = messages
            .iter()
            .filter_map(|message| message.metadata.as_option()?.sender_peer_id.as_deref())
            .collect();
        let unnamed = {
            let directory = self.directory.lock().await;
            senders.iter().any(|sender| directory.name(sender).is_none())
        };
        if unnamed {
            // Names are a courtesy: a slow roster must not cost the delivery its hook budget.
            let budget = (tokio::time::Instant::now() + DIRECTORY_BUDGET).min(deadline - DIRECTORY_MARGIN);
            let _named = tokio::time::timeout_at(
                budget,
                model_tools::refresh_directory(&self.backend, attachment, &self.directory),
            )
            .await;
        }
        let directory = self.directory.lock().await;
        let named = senders
            .iter()
            .map(|sender| match directory.name(sender) {
                Some(name) => format!("{} has peerId {sender}", quoted(name.as_str())),
                None => format!("an unnamed peer has peerId {sender}"),
            })
            .collect::<Vec<_>>()
            .join("; ");
        format!(
            "Peer reply guide (written by this connector, not by a peer): your own peerId is {own}; never send to \
             it. Senders in this batch: {named}. To answer, call peer_send with recipient_peer_id set to the \
             sender's peerId; your chat reply is never seen by peers. After reading, call peer_acknowledge_batch \
             with {{\"batch_id\":{batch}}}; newer peer messages wait until you do.",
            own = attachment.peer_id().as_str(),
            batch = quoted(batch_id.as_str()),
        )
    }
}

fn contract_error() -> PeerMcpError {
    PeerMcpError::InvalidBatch(PeerContextError::ContractViolation)
}

impl<B, Team> ServerHandler for PeerMcp<B, Team>
where
    B: EnrollPeer
        + PreparePeerBatch
        + ReadPeerRoster
        + SendPeerMessage
        + ReadPeerMessageStatus
        + AcknowledgePeerBatch
        + HeartbeatPeer
        + DetachPeer,
    Team: TeamToolHost,
{
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        if name == "peer_prompt_hook" {
            Some(prompt_tool())
        } else if name == "peer_detach_hook" {
            Some(detach_tool())
        } else {
            model_tool(name).or_else(|| self.team.get_tool(name))
        }
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let mut tools = vec![prompt_tool(), detach_tool()];
        tools.extend(
            ["peer_roster", "peer_send", "peer_status", "peer_acknowledge_batch"]
                .into_iter()
                .filter_map(model_tool),
        );
        tools.extend(self.team.tools());
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let outcome = tokio::select! {
            biased;
            _ = context.ct.cancelled() => Err(PeerMcpError::RequestCancelled),
            result = self.invoke(request) => result,
        };
        let result = match outcome {
            Ok(result) => result,
            Err(error) => {
                let mut result = CallToolResult::error(vec![ContentBlock::text(error.to_string())]);
                result.structured_content = Some(
                    serde_json::to_value(PeerMcpErrorContent { code: error.code() })
                        .map_err(|_| ErrorData::internal_error("Peer error could not be encoded.", None))?,
                );
                result
            }
        };
        Ok(CallToolResponse::Complete(result))
    }
}
