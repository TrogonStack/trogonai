#[cfg(test)]
mod tests;

use base64::Engine as _;
use rmcp::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData, ListToolsResult,
    PaginatedRequestParams, ResourceContents, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{RequestContext, RoleServer};
use tracing::warn;
use trogon_channel::MimeType;
use trogon_channel::media_tool::OPEN_ATTACHMENT_TOOL;
use trogon_nats::jetstream::ObjectStoreGet;

use crate::opener::{Opened, Opener};

/// What the agent passes: the key from an `[attached …]` line of its prompt,
/// or from `_meta.attachments`.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct OpenAttachmentInput {
    /// The attachment's media key, as the prompt gave it
    /// (`channel.account.handle`).
    pub media_key: String,
}

/// The MCP server an agent runs for a channel session: one tool, which opens a
/// file the user sent.
pub struct MediaTool<S> {
    pub opener: Opener<S>,
}

fn tool() -> Tool {
    let mut tool = Tool::default().with_input_schema::<OpenAttachmentInput>();
    tool.name = OPEN_ATTACHMENT_TOOL.into();
    tool.description = Some(
        "Open a file the user sent in this chat, by the media key its `[attached ...]` line gives. \
         Waits briefly if the file is still being downloaded."
            .into(),
    );
    tool
}

/// The file as content the agent's model can take in: an image or audio as
/// itself, text as text, anything else as a blob.
fn content(key: &str, mime: &MimeType, bytes: Vec<u8>) -> ContentBlock {
    let encoded = || base64::engine::general_purpose::STANDARD.encode(&bytes);
    let uri = format!("trogon-media:{key}");
    let top_level = mime.top_level();
    let mime = mime.as_str();
    if top_level == "image" {
        ContentBlock::image(encoded(), mime)
    } else if top_level == "audio" {
        ContentBlock::audio(encoded(), mime)
    } else if let Some(text) = (top_level == "text")
        .then(|| std::str::from_utf8(&bytes).ok())
        .flatten()
    {
        ContentBlock::resource(ResourceContents::text(text, uri).with_mime_type(mime))
    } else {
        ContentBlock::resource(ResourceContents::blob(encoded(), uri).with_mime_type(mime))
    }
}

/// How an outcome is told to the agent. Only a file is a success; everything
/// else is an error result whose text says what the agent can do about it.
pub fn result(opened: Opened) -> CallToolResult {
    let explain = |text: String| CallToolResult::error(vec![ContentBlock::text(text)]);
    match opened {
        Opened::File { key, mime, bytes } => CallToolResult::success(vec![content(&key.to_string(), &mime, bytes)]),
        Opened::TooLarge { max } => explain(format!(
            "The file is larger than the {max} bytes that can be opened here."
        )),
        Opened::Failed { error } => explain(format!("The file could not be downloaded: {error}.")),
        Opened::Unavailable => explain(
            "The file is not available yet; it may still be downloading. Try again shortly, \
             or tell the user it could not be opened."
                .to_string(),
        ),
        Opened::NotAKey(e) => explain(format!("That is not a media key: {e}.")),
        Opened::OtherAccount => explain("That file was not sent to this chat's bot.".to_string()),
    }
}

impl<S: ObjectStoreGet> ServerHandler for MediaTool<S> {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        (name == OPEN_ATTACHMENT_TOOL).then(tool)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(vec![tool()]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name != OPEN_ATTACHMENT_TOOL {
            return Err(ErrorData::invalid_params(
                format!("no tool named {}", request.name),
                None,
            ));
        }
        let input: OpenAttachmentInput =
            serde_json::from_value(serde_json::Value::Object(request.arguments.unwrap_or_default()))
                .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        let opened = tokio::select! {
            biased;
            () = context.ct.cancelled() => return Err(ErrorData::internal_error("the call was cancelled", None)),
            opened = self.opener.open(&input.media_key) => opened,
        };
        let result = match opened {
            Ok(opened) => result(opened),
            Err(e) => {
                warn!(error = %e, "An attachment could not be opened");
                CallToolResult::error(vec![ContentBlock::text(
                    "The file could not be opened right now. Try again shortly.".to_string(),
                )])
            }
        };
        Ok(CallToolResponse::Complete(result))
    }
}
