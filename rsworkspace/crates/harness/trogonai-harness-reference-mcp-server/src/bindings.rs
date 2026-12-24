wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-mcp/mcp-server-next",
    generate_all,
});
use exports::trogonstack::trogonai_mcp::server_next::{Answer, CallOutcome, Continuation, Guest, GuestContinuation};
use std::cell::Cell;
use trogonstack::trogonai_mcp::{
    client::{CatalogKind, Change, ChangeEvent, FeatureRequest, Response, ServerId, WatchFilter},
    server_callbacks::{RequestContext, SubscriptionContext},
    types::*,
};
use wit_bindgen::rt::async_support::{StreamReader, spawn_local};

struct Component;
struct Pending {
    used: Cell<bool>,
}
fn result(text: &str) -> CallOutcome {
    CallOutcome::Settled(Response::Tool(ToolCallResult {
        status: CallStatus::Success,
        content: vec![Content {
            value: ContentValue::Text(text.to_owned()),
            annotations_json: None,
            metadata_json: None,
        }],
        structured_json: None,
        metadata_json: None,
        is_error: false,
    }))
}
fn question() -> ElicitationRequest {
    ElicitationRequest {
        id: "confirm".to_owned(),
        message: "Continue?".to_owned(),
        input: ElicitationInput::Form(r#"{"type":"object","properties":{}}"#.to_owned()),
    }
}
impl GuestContinuation for Pending {
    fn requests(&self) -> Vec<ElicitationRequest> {
        vec![question()]
    }
    async fn resume(&self, answers: Vec<Answer>) -> Result<CallOutcome, McpError> {
        if self.used.replace(true) {
            return Err(McpError::InvalidRequest("settled continuation".to_owned()));
        }
        if answers.len() != 1 || answers[0].id != "confirm" {
            return Err(McpError::InvalidRequest("wrong answer identity".to_owned()));
        }
        Ok(result("resumed"))
    }
    async fn abandon(&self) -> Result<(), McpError> {
        if self.used.replace(true) {
            return Err(McpError::Cancelled);
        }
        Ok(())
    }
}
impl Guest for Component {
    type Continuation = Pending;
    async fn initialize(request: InitializeRequest) -> Result<InitializeResult, McpError> {
        Ok(InitializeResult {
            protocol: request.protocol,
            server: ServerInfo {
                name: "reference-server".to_owned(),
                version: "1".to_owned(),
                instructions: None,
            },
            capabilities: Capabilities {
                tools: true,
                resources: true,
                resource_templates: false,
                prompts: false,
                completion: false,
                elicitation_form: true,
                elicitation_url: false,
                tools_list_changed: true,
                resources_list_changed: false,
                prompts_list_changed: false,
                resources_subscribe: false,
            },
        })
    }
    async fn shutdown() -> Result<(), McpError> {
        Ok(())
    }
    async fn list_tools(cursor: Option<String>) -> Result<ToolPage, McpError> {
        if cursor.is_some() {
            return Err(McpError::InvalidRequest("invalid cursor".to_owned()));
        }
        Ok(ToolPage {
            tools: ["echo", "ask", "elicit"]
                .map(|name| McpTool {
                    name: name.to_owned(),
                    title: None,
                    description: "Offline reference".to_owned(),
                    input_schema_json: r#"{"type":"object"}"#.to_owned(),
                    output_schema_json: None,
                    icons_json: None,
                    annotations_json: None,
                    metadata_json: None,
                })
                .into(),
            next_cursor: None,
        })
    }
    async fn call_tool(request: ToolCall, context: RequestContext) -> Result<CallOutcome, McpError> {
        context
            .report_progress(ProgressEvent {
                token: "reference".to_owned(),
                progress: 1.0,
                total: Some(1.0),
                message: None,
            })
            .await?;
        match request.name.as_str() {
            "echo" => Ok(result(&request.arguments_json)),
            "ask" => Ok(CallOutcome::InputRequired(Continuation::new(Pending {
                used: Cell::new(false),
            }))),
            "elicit" => {
                let _ = context.elicit(question()).await?;
                Ok(result("elicited"))
            }
            _ => Err(McpError::Unsupported),
        }
    }
    async fn feature(request: FeatureRequest, context: RequestContext) -> Result<CallOutcome, McpError> {
        context
            .report_progress(ProgressEvent {
                token: "resource".to_owned(),
                progress: 1.0,
                total: Some(1.0),
                message: None,
            })
            .await?;
        match request {
            FeatureRequest::ListResources(None) => Ok(CallOutcome::Settled(Response::Resources(ResourcePage {
                items: vec![ResourceDescriptor {
                    uri: "reference://value".to_owned(),
                    name: "value".to_owned(),
                    title: None,
                    description: None,
                    mime_type: Some("text/plain".to_owned()),
                    size: None,
                    icons_json: None,
                    annotations_json: None,
                    metadata_json: None,
                }],
                next_cursor: None,
            }))),
            FeatureRequest::ReadResource(uri) if uri == "reference://value" => {
                Ok(CallOutcome::Settled(Response::ResourceContents(vec![
                    ResourceContent {
                        uri,
                        mime_type: Some("text/plain".to_owned()),
                        annotations_json: None,
                        metadata_json: None,
                        data: ResourceData::Text("offline resource".to_owned()),
                    },
                ])))
            }
            _ => Err(McpError::Unsupported),
        }
    }
    async fn subscribe(
        filter: WatchFilter,
        context: SubscriptionContext,
    ) -> Result<StreamReader<Result<ChangeEvent, McpError>>, McpError> {
        if !filter.resource_uris.is_empty() {
            return Err(McpError::Unsupported);
        }
        let (mut writer, reader) = wit_stream::new();
        spawn_local(async move {
            if !context.cancelled() {
                let _ = writer
                    .write_one(Ok(ChangeEvent {
                        server: ServerId {
                            value: "reference".to_owned(),
                        },
                        sequence: 1,
                        connection_generation: 1,
                        catalog_generation: 1,
                        auth_generation: 1,
                        value: Change::Catalog(CatalogKind::Tools),
                    }))
                    .await;
            }
        });
        Ok(reader)
    }
}
export!(Component);
