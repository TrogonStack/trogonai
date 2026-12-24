//! Message-passing boundary between a Send Wasmtime store and its MCP owner.
//!
//! Native MCP protocol state remains on the task that owns its connections.
//! The component host holds only [`McpBrokerHandle`], sends typed commands, and
//! receives bounded event streams whose lifetime cancels the native operation.

use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::Pin;

use tokio::sync::{mpsc, oneshot};

use crate::mcp_client_component::trogonstack::trogonai_mcp::{client, types};
use crate::mcp_events::{
    BrokerEpoch, EventByteBudget, EventSink, EventStream, OperationIdentity, byte_bounded_event_channel,
};

mod constants;
use constants::{MAX_MCP_EVENT_BYTES, MAX_MCP_QUEUED_EVENT_BYTES};

/// A host-minted reference to one retained selected tool snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SelectionId(u64);

impl SelectionId {
    /// Retains an id minted by the MCP owner.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// The owner-local id.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// A selected tool snapshot retained by its native owner.
pub struct OwnerSelectedTool {
    /// Opaque owner-local identity used by later validate and call commands.
    pub id: SelectionId,
    /// Alias, original definition, and native authority epochs.
    pub info: client::SelectedToolInfo,
    /// Bounded model-facing projection from the same retained snapshot.
    pub advertisement: client::Advertisement,
}

/// Search output plus selected snapshots retained by the owner.
pub struct OwnerSearchResult {
    /// Bounded human or model-facing listing.
    pub model_output: String,
    /// A truncation or policy notice.
    pub notice: Option<String>,
    /// Retained selections that may be advertised and called.
    pub selected_tools: Vec<OwnerSelectedTool>,
}

/// The host-owned continuation attached to one input-required event.
pub struct PendingInputData {
    /// The operation whose continuation is retained.
    pub operation: OperationIdentity,
    /// Every native generation that must still match at answer time.
    pub epoch: BrokerEpoch,
    /// Supported typed questions presented to the guest.
    pub requests: Vec<types::ElicitationRequest>,
}

/// An event emitted by the native operation owner before WIT resource wrapping.
pub enum OwnerOperationEvent {
    /// Bounded progress from the server.
    Progress(types::ProgressEvent),
    /// The engine handle the operation runs under.
    EngineRequest(u64),
    /// A single-use continuation retained by the owner.
    InputRequired(PendingInputData),
    /// An interactive request advanced without settling the operation.
    InputProgress(client::InputProgress),
    /// A legacy URL interaction reached server-confirmed completion.
    UrlCompletion,
    /// Exactly one terminal response.
    Completed(client::Response),
}

/// A server change before the host assigns stream order.
pub struct OwnerChangeEvent {
    /// Configured server that produced the change.
    pub server: client::ServerId,
    /// Connection generation current at publication.
    pub connection_generation: u64,
    /// Catalog generation current at publication.
    pub catalog_generation: u64,
    /// Authentication generation current at publication.
    pub auth_generation: u64,
    /// Closed typed change set.
    pub value: client::Change,
}

/// One operation stream returned to the host adapter.
pub type OperationStream = EventStream<Result<OwnerOperationEvent, client::BrokerError>>;

/// One subscription stream returned to the host adapter.
pub type ChangeStream = EventStream<Result<OwnerChangeEvent, client::BrokerError>>;

/// Typed commands sent to the native MCP owner task.
pub enum BrokerRequest {
    /// Snapshot configured servers and their current state.
    Configured,
    /// Read one validated tool-catalog page.
    ListTools {
        /// Host-resolved configured server.
        server: client::ServerId,
        /// Validated native cursor.
        cursor: Option<String>,
    },
    /// Search across authorized server catalogs.
    SearchTools {
        /// Search query.
        query: String,
        /// Requested result bound.
        limit: u32,
    },
    /// Retain one selected tool snapshot.
    SelectTool {
        /// Host-resolved configured server.
        server: client::ServerId,
        /// Original or advertised tool name resolved by the owner.
        name: String,
    },
    /// Validate arguments against the retained selected snapshot.
    Validate {
        /// Retained selection.
        selection: SelectionId,
        /// JSON object supplied by the guest.
        arguments_json: String,
    },
    /// Start a selected tool call.
    Call {
        /// Retained selection.
        selection: SelectionId,
        /// Host-minted operation identity.
        operation: OperationIdentity,
        /// JSON object supplied by the guest.
        arguments_json: String,
        /// What the owner sends in the request's `_meta`: the calling tool
        /// call's trace context and idempotency key.
        meta: client::CallMeta,
        /// Bounded event sink. Its cancellation changes when the guest drops.
        events: EventSink<Result<OwnerOperationEvent, client::BrokerError>>,
    },
    /// Start one resource, prompt, or completion operation.
    Feature {
        /// Host-resolved configured server.
        server: client::ServerId,
        /// Typed feature request.
        request: client::FeatureRequest,
        /// Host-minted operation identity.
        operation: OperationIdentity,
        /// Bounded event sink. Its cancellation changes when the guest drops.
        events: EventSink<Result<OwnerOperationEvent, client::BrokerError>>,
    },
    /// Start one catalog/resource subscription.
    Watch {
        /// Host-resolved configured server.
        server: client::ServerId,
        /// Typed subscription filter.
        filter: client::WatchFilter,
        /// Bounded event sink. Its cancellation changes when the guest drops.
        events: EventSink<Result<OwnerChangeEvent, client::BrokerError>>,
    },
    /// Resume an input-required operation after native freshness validation.
    Respond {
        /// Operation that owns the retained continuation.
        operation: OperationIdentity,
        /// Epoch captured with the question.
        expected_epoch: BrokerEpoch,
        /// Typed answers keyed by request id.
        answers: Vec<client::InputAnswer>,
    },
}

/// Typed replies returned by the native MCP owner task.
pub enum BrokerReply {
    /// Configured server snapshot.
    Configured(Vec<client::ConfiguredServer>),
    /// One validated tool page.
    Tools(types::ToolPage),
    /// Search result with retained selections.
    Search(OwnerSearchResult),
    /// Optional retained selection.
    Selected(Box<Option<OwnerSelectedTool>>),
    /// Argument validation result.
    Validation(client::Validation),
    /// An operation, subscription, or answer was accepted.
    Accepted,
}

/// One command plus the private completion path back to its host caller.
pub struct BrokerEnvelope {
    request: BrokerRequest,
    reply: oneshot::Sender<Result<BrokerReply, client::BrokerError>>,
}

impl BrokerEnvelope {
    /// Borrows the typed request for dispatch.
    #[must_use]
    pub const fn request(&self) -> &BrokerRequest {
        &self.request
    }

    /// Completes the command exactly once.
    pub fn respond(self, result: Result<BrokerReply, client::BrokerError>) {
        let _ = self.reply.send(result);
    }

    /// Splits the envelope when the owner must move both halves independently.
    pub fn into_parts(self) -> (BrokerRequest, oneshot::Sender<Result<BrokerReply, client::BrokerError>>) {
        (self.request, self.reply)
    }
}

/// Receiver retained by the task that owns native MCP protocol state.
pub struct McpBrokerOwner {
    receiver: mpsc::Receiver<BrokerEnvelope>,
}

impl McpBrokerOwner {
    /// Waits for the next host command.
    pub async fn recv(&mut self) -> Option<BrokerEnvelope> {
        self.receiver.recv().await
    }
}

/// Send-safe injection handle held by a Wasmtime host store.
#[derive(Clone)]
pub struct McpBrokerHandle {
    sender: mpsc::Sender<BrokerEnvelope>,
    event_capacity: NonZeroUsize,
    event_bytes: EventByteBudget,
}

impl McpBrokerHandle {
    /// Creates a bounded command channel and its single native owner.
    ///
    /// Event queues retain at most 16 MiB per event and 64 MiB across this handle
    /// and its clones. Charges include inline queue envelopes, shared payload
    /// slots, and owned String and Vec capacities. Reference-count bookkeeping,
    /// allocator overhead, and channel-block overhead are excluded.
    #[must_use]
    #[expect(clippy::expect_used, reason = "the event byte limits are non-zero constants")]
    pub fn channel(command_capacity: NonZeroUsize, event_capacity: NonZeroUsize) -> (Self, McpBrokerOwner) {
        let (sender, receiver) = mpsc::channel(command_capacity.get());
        (
            Self {
                sender,
                event_capacity,
                event_bytes: EventByteBudget::new(
                    NonZeroUsize::new(MAX_MCP_QUEUED_EVENT_BYTES).expect("non-zero event byte limit"),
                ),
            },
            McpBrokerOwner { receiver },
        )
    }

    /// Sends one typed command to the native owner.
    pub fn request(
        &self,
        request: BrokerRequest,
    ) -> Pin<Box<dyn Future<Output = Result<BrokerReply, client::BrokerError>> + Send + 'static>> {
        let sender = self.sender.clone();
        Box::pin(async move {
            let (reply, response) = oneshot::channel();
            sender
                .send(BrokerEnvelope { request, reply })
                .await
                .map_err(|_| client::BrokerError::Unavailable)?;
            response.await.unwrap_or(Err(client::BrokerError::Unavailable))
        })
    }

    /// Starts a call with a bounded stream owned by the eventual guest handle.
    #[expect(clippy::expect_used, reason = "the event byte limits are non-zero constants")]
    pub async fn call(
        &self,
        selection: SelectionId,
        operation: OperationIdentity,
        arguments_json: String,
        meta: client::CallMeta,
    ) -> Result<OperationStream, client::BrokerError> {
        let (events, stream) = byte_bounded_event_channel(
            self.event_capacity,
            self.event_bytes.clone(),
            NonZeroUsize::new(MAX_MCP_EVENT_BYTES).expect("non-zero event byte limit"),
            operation_event_bytes,
        );
        match self
            .request(BrokerRequest::Call {
                selection,
                operation,
                arguments_json,
                meta,
                events,
            })
            .await?
        {
            BrokerReply::Accepted => Ok(stream),
            _ => Err(client::BrokerError::Conflict),
        }
    }

    /// Starts a typed feature operation with the same lifecycle rules as a call.
    #[expect(clippy::expect_used, reason = "the event byte limits are non-zero constants")]
    pub async fn feature(
        &self,
        server: client::ServerId,
        request: client::FeatureRequest,
        operation: OperationIdentity,
    ) -> Result<OperationStream, client::BrokerError> {
        let (events, stream) = byte_bounded_event_channel(
            self.event_capacity,
            self.event_bytes.clone(),
            NonZeroUsize::new(MAX_MCP_EVENT_BYTES).expect("non-zero event byte limit"),
            operation_event_bytes,
        );
        match self
            .request(BrokerRequest::Feature {
                server,
                request,
                operation,
                events,
            })
            .await?
        {
            BrokerReply::Accepted => Ok(stream),
            _ => Err(client::BrokerError::Conflict),
        }
    }

    /// Starts a typed catalog/resource subscription.
    #[expect(clippy::expect_used, reason = "the event byte limits are non-zero constants")]
    pub async fn watch(
        &self,
        server: client::ServerId,
        filter: client::WatchFilter,
    ) -> Result<ChangeStream, client::BrokerError> {
        let (events, stream) = byte_bounded_event_channel(
            self.event_capacity,
            self.event_bytes.clone(),
            NonZeroUsize::new(MAX_MCP_EVENT_BYTES).expect("non-zero event byte limit"),
            change_event_bytes,
        );
        match self.request(BrokerRequest::Watch { server, filter, events }).await? {
            BrokerReply::Accepted => Ok(stream),
            _ => Err(client::BrokerError::Conflict),
        }
    }
}

fn queued_add_bytes(parts: impl IntoIterator<Item = Option<usize>>) -> Option<usize> {
    parts.into_iter().try_fold(0usize, |total, part| {
        total.checked_add(part?).filter(|next| *next <= MAX_MCP_EVENT_BYTES)
    })
}

fn queued_string_bytes(value: &String) -> Option<usize> {
    Some(value.capacity())
}

fn queued_optional_string_bytes(value: &Option<String>) -> Option<usize> {
    Some(value.as_ref().map_or(0, String::capacity))
}

fn queued_list_bytes<T>(values: &Vec<T>, element: fn(&T) -> Option<usize>) -> Option<usize> {
    let backing = values.capacity().checked_mul(std::mem::size_of::<T>())?;
    if backing > MAX_MCP_EVENT_BYTES {
        return None;
    }
    values.iter().try_fold(backing, |total, value| {
        total
            .checked_add(element(value)?)
            .filter(|next| *next <= MAX_MCP_EVENT_BYTES)
    })
}

fn operation_event_bytes(value: &Result<OwnerOperationEvent, client::BrokerError>) -> Option<usize> {
    match value {
        Ok(OwnerOperationEvent::Progress(types::ProgressEvent {
            token,
            progress: _,
            total: _,
            message,
        })) => queued_add_bytes([queued_string_bytes(token), queued_optional_string_bytes(message)]),
        Ok(OwnerOperationEvent::EngineRequest(_)) | Ok(OwnerOperationEvent::UrlCompletion) => Some(0),
        Ok(OwnerOperationEvent::InputRequired(PendingInputData {
            operation: OperationIdentity { server, request: _ },
            epoch: _,
            requests,
        })) => queued_add_bytes([
            Some(server.retained_capacity_bytes()),
            queued_list_bytes(requests, queued_elicitation_bytes),
        ]),
        Ok(OwnerOperationEvent::InputProgress(client::InputProgress { id, phase: _ })) => Some(id.capacity()),
        Ok(OwnerOperationEvent::Completed(response)) => queued_response_bytes(response),
        Err(error) => queued_broker_error_bytes(error),
    }
}

fn change_event_bytes(value: &Result<OwnerChangeEvent, client::BrokerError>) -> Option<usize> {
    match value {
        Ok(OwnerChangeEvent {
            server: client::ServerId { value: server },
            connection_generation: _,
            catalog_generation: _,
            auth_generation: _,
            value,
        }) => queued_add_bytes([
            Some(server.capacity()),
            Some(match value {
                client::Change::ResourceUpdated(uri) => uri.capacity(),
                client::Change::Catalog(_)
                | client::Change::State(_)
                | client::Change::Authentication(_)
                | client::Change::Invalidated => 0,
            }),
        ]),
        Err(error) => queued_broker_error_bytes(error),
    }
}

fn queued_broker_error_bytes(error: &client::BrokerError) -> Option<usize> {
    Some(match error {
        client::BrokerError::Protocol(error) => match error {
            types::McpError::InvalidRequest(value)
            | types::McpError::ProtocolFailure(value)
            | types::McpError::Failed(value) => value.capacity(),
            types::McpError::Unsupported | types::McpError::Cancelled => 0,
        },
        client::BrokerError::Stale
        | client::BrokerError::Conflict
        | client::BrokerError::Overflow
        | client::BrokerError::Denied
        | client::BrokerError::Cancelled
        | client::BrokerError::Unavailable => 0,
    })
}

fn queued_elicitation_bytes(value: &types::ElicitationRequest) -> Option<usize> {
    let types::ElicitationRequest { id, message, input } = value;
    queued_add_bytes([
        queued_string_bytes(id),
        queued_string_bytes(message),
        Some(match input {
            types::ElicitationInput::Form(value) | types::ElicitationInput::Url(value) => value.capacity(),
        }),
    ])
}

fn queued_resource_data_bytes(value: &types::ResourceData) -> Option<usize> {
    Some(match value {
        types::ResourceData::Text(text) => text.capacity(),
        types::ResourceData::Blob(blob) => blob.capacity(),
    })
}

fn queued_binary_bytes(value: &types::BinaryContent) -> Option<usize> {
    let types::BinaryContent { media_type, data } = value;
    media_type.capacity().checked_add(data.capacity())
}

fn queued_resource_link_bytes(value: &types::ResourceLink) -> Option<usize> {
    let types::ResourceLink {
        uri,
        name,
        title,
        description,
        mime_type,
        size: _,
        icons_json,
    } = value;
    queued_add_bytes([
        queued_string_bytes(uri),
        queued_string_bytes(name),
        queued_optional_string_bytes(title),
        queued_optional_string_bytes(description),
        queued_optional_string_bytes(mime_type),
        queued_optional_string_bytes(icons_json),
    ])
}

fn queued_embedded_bytes(value: &types::EmbeddedResource) -> Option<usize> {
    let types::EmbeddedResource {
        uri,
        media_type,
        annotations_json,
        metadata_json,
        data,
    } = value;
    queued_add_bytes([
        queued_string_bytes(uri),
        queued_optional_string_bytes(media_type),
        queued_optional_string_bytes(annotations_json),
        queued_optional_string_bytes(metadata_json),
        queued_resource_data_bytes(data),
    ])
}

fn queued_content_bytes(value: &types::Content) -> Option<usize> {
    let types::Content {
        value,
        annotations_json,
        metadata_json,
    } = value;
    queued_add_bytes([
        queued_optional_string_bytes(annotations_json),
        queued_optional_string_bytes(metadata_json),
        match value {
            types::ContentValue::Text(text) => queued_string_bytes(text),
            types::ContentValue::Image(binary) | types::ContentValue::Audio(binary) => queued_binary_bytes(binary),
            types::ContentValue::ResourceLink(link) => queued_resource_link_bytes(link),
            types::ContentValue::Embedded(resource) => queued_embedded_bytes(resource),
        },
    ])
}

fn queued_resource_descriptor_bytes(value: &types::ResourceDescriptor) -> Option<usize> {
    let types::ResourceDescriptor {
        uri,
        name,
        title,
        description,
        mime_type,
        size: _,
        icons_json,
        annotations_json,
        metadata_json,
    } = value;
    queued_add_bytes([
        queued_string_bytes(uri),
        queued_string_bytes(name),
        queued_optional_string_bytes(title),
        queued_optional_string_bytes(description),
        queued_optional_string_bytes(mime_type),
        queued_optional_string_bytes(icons_json),
        queued_optional_string_bytes(annotations_json),
        queued_optional_string_bytes(metadata_json),
    ])
}

fn queued_template_bytes(value: &types::ResourceTemplate) -> Option<usize> {
    let types::ResourceTemplate {
        uri_template,
        name,
        title,
        description,
        mime_type,
        icons_json,
        annotations_json,
        metadata_json,
    } = value;
    queued_add_bytes([
        queued_string_bytes(uri_template),
        queued_string_bytes(name),
        queued_optional_string_bytes(title),
        queued_optional_string_bytes(description),
        queued_optional_string_bytes(mime_type),
        queued_optional_string_bytes(icons_json),
        queued_optional_string_bytes(annotations_json),
        queued_optional_string_bytes(metadata_json),
    ])
}

fn queued_resource_content_bytes(value: &types::ResourceContent) -> Option<usize> {
    let types::ResourceContent {
        uri,
        mime_type,
        annotations_json,
        metadata_json,
        data,
    } = value;
    queued_add_bytes([
        queued_string_bytes(uri),
        queued_optional_string_bytes(mime_type),
        queued_optional_string_bytes(annotations_json),
        queued_optional_string_bytes(metadata_json),
        queued_resource_data_bytes(data),
    ])
}

fn queued_prompt_argument_bytes(value: &types::PromptArgument) -> Option<usize> {
    let types::PromptArgument {
        name,
        description,
        required: _,
    } = value;
    queued_add_bytes([queued_string_bytes(name), queued_optional_string_bytes(description)])
}

fn queued_prompt_bytes(value: &types::Prompt) -> Option<usize> {
    let types::Prompt {
        name,
        title,
        description,
        arguments,
        icons_json,
        metadata_json,
    } = value;
    queued_add_bytes([
        queued_string_bytes(name),
        queued_optional_string_bytes(title),
        queued_optional_string_bytes(description),
        queued_list_bytes(arguments, queued_prompt_argument_bytes),
        queued_optional_string_bytes(icons_json),
        queued_optional_string_bytes(metadata_json),
    ])
}

fn queued_prompt_message_bytes(value: &types::PromptMessage) -> Option<usize> {
    let types::PromptMessage { role: _, content } = value;
    queued_list_bytes(content, queued_content_bytes)
}

fn queued_response_bytes(value: &client::Response) -> Option<usize> {
    match value {
        client::Response::Tool(types::ToolCallResult {
            status: _,
            content,
            structured_json,
            metadata_json,
            is_error: _,
        }) => queued_add_bytes([
            queued_list_bytes(content, queued_content_bytes),
            queued_optional_string_bytes(structured_json),
            queued_optional_string_bytes(metadata_json),
        ]),
        client::Response::Resources(types::ResourcePage { items, next_cursor }) => queued_add_bytes([
            queued_list_bytes(items, queued_resource_descriptor_bytes),
            queued_optional_string_bytes(next_cursor),
        ]),
        client::Response::Templates(types::TemplatePage { items, next_cursor }) => queued_add_bytes([
            queued_list_bytes(items, queued_template_bytes),
            queued_optional_string_bytes(next_cursor),
        ]),
        client::Response::ResourceContents(items) => queued_list_bytes(items, queued_resource_content_bytes),
        client::Response::Prompts(types::PromptPage { prompts, next_cursor }) => queued_add_bytes([
            queued_list_bytes(prompts, queued_prompt_bytes),
            queued_optional_string_bytes(next_cursor),
        ]),
        client::Response::Prompt(types::PromptResult { description, messages }) => queued_add_bytes([
            queued_optional_string_bytes(description),
            queued_list_bytes(messages, queued_prompt_message_bytes),
        ]),
        client::Response::Completion(types::CompleteResult {
            values,
            total: _,
            has_more: _,
        }) => queued_list_bytes(values, queued_string_bytes),
    }
}
