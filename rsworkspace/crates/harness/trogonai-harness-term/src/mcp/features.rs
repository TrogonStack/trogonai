//! Resources, prompts and completions for `/mcp`, read through the host broker.
//!
//! The host keeps the connection, the credentials and the decision to answer.
//! This side names a configured server, asks one typed question and renders the
//! answer with the same envelope the native client uses. Every request is
//! dropped, which cancels it on the host, once its time is up.

use std::collections::BTreeSet;
use std::future::Future;
use std::time::Duration;

use futures_util::future::{Either, select};
use serde_json::{Map, Value};
use trogonai_harness_host::Timer;
use trogonai_harness_mcp::command_provider::{ProviderError, ServerFeatures};
use trogonai_harness_mcp::features::{common, prompts, resources};
use trogonai_harness_mcp::runtime::{FeatureAction, FeatureRequest};
use trogonai_harness_mcp::server_runtime::catalog::{
    CompletionResult, PromptCatalogResult, PromptGetResult, PromptSummary, ResourceCatalogResult, ResourceReadResult,
    ResourceSummary,
};
use trogonai_harness_mcp::server_runtime::feature_rendering::{
    render_completion, render_prompt_catalog, render_prompt_get, render_resource_catalog, render_resource_read,
};
use trogonai_harness_mcp::server_runtime::limits::MCP_FEATURE_RESPONSE_FRAME_CAP_BYTES;
use trogonai_harness_text::{TerminalSafe, base64};
use wit_bindgen::rt::async_support::{StreamResult, block_on};

use super::{broker_error, granted, safe};
use crate::WasiTimer;
use crate::bindings::trogonstack::trogonai_mcp::{client, types};

mod constants;
use constants::{FEATURE_DEADLINE, MAX_COMPLETION_BYTES, MAX_COMPLETION_VALUE_BYTES, MAX_COMPLETION_VALUES};

/// The host broker's non-tool features, asked for one command at a time.
pub(super) struct HostFeatures;

impl ServerFeatures for HostFeatures {
    fn list_resources(&self, server_name: &str, include_templates: bool) -> Result<String, ProviderError> {
        block_on(within(FEATURE_DEADLINE, list_resources(server_name, include_templates)))
    }

    fn read_resource(&self, server_name: &str, uri: &str) -> Result<String, ProviderError> {
        block_on(within(FEATURE_DEADLINE, read_resource(server_name, uri)))
    }

    fn list_prompts(&self, server_name: &str) -> Result<String, ProviderError> {
        block_on(within(FEATURE_DEADLINE, list_prompts(server_name)))
    }

    fn get_prompt(&self, server_name: &str, prompt_name: &str, arguments_json: &str) -> Result<String, ProviderError> {
        check_prompt_arguments(arguments_json)?;
        block_on(within(
            FEATURE_DEADLINE,
            get_prompt(server_name, prompt_name, arguments_json),
        ))
    }

    fn complete_prompt(
        &self,
        server_name: &str,
        prompt_name: &str,
        argument_name: &str,
        value: &str,
    ) -> Result<String, ProviderError> {
        let request = FeatureRequest {
            identity: prompt_name,
            argument_name,
            value,
            ..FeatureRequest::new(FeatureAction::PromptComplete, server_name)
        };
        block_on(within(FEATURE_DEADLINE, complete(types::CompleteRef::Prompt, request)))
    }

    fn complete_resource(
        &self,
        server_name: &str,
        uri_template: &str,
        variable_name: &str,
        value: &str,
    ) -> Result<String, ProviderError> {
        let request = FeatureRequest {
            identity: uri_template,
            argument_name: variable_name,
            value,
            ..FeatureRequest::new(FeatureAction::ResourceComplete, server_name)
        };
        block_on(within(
            FEATURE_DEADLINE,
            complete(types::CompleteRef::ResourceTemplate, request),
        ))
    }
}

/// Runs `work`, dropping it once `deadline` has passed.
async fn within<Answer>(
    deadline: Duration,
    work: impl Future<Output = Result<Answer, ProviderError>>,
) -> Result<Answer, ProviderError> {
    match select(Box::pin(work), WasiTimer.sleep(deadline)).await {
        Either::Left((answer, _)) => answer,
        Either::Right(_) => Err(ProviderError::failed("the MCP server did not answer in time")),
    }
}

/// One configured server that offers what is about to be asked of it.
struct Connected {
    broker: client::Broker,
    server: client::ServerId,
}

impl Connected {
    async fn open(name: &str, offers: fn(&types::Capabilities) -> bool) -> Result<Self, ProviderError> {
        if !granted() {
            return Err(ProviderError::Unsupported);
        }
        let broker = client::open().await.map_err(broker_error)?;
        let configured = broker.configured().await.map_err(broker_error)?;
        let server = offering(configured, name, offers)?;
        Ok(Self { broker, server })
    }

    async fn ask(&self, request: client::FeatureRequest) -> Result<client::Response, ProviderError> {
        let mut stream = self
            .broker
            .feature(self.server.clone(), request)
            .await
            .map_err(broker_error)?;
        loop {
            let (status, events) = stream.read(Vec::with_capacity(8)).await;
            for event in events {
                if let Some(response) = settled(event)? {
                    return Ok(response);
                }
            }
            if !matches!(status, StreamResult::Complete(_)) {
                return Err(ProviderError::failed("the MCP request ended without an answer"));
            }
        }
    }
}

/// The configured server called `name`, when it offers what was asked for.
fn offering(
    configured: Vec<client::ConfiguredServer>,
    name: &str,
    offers: fn(&types::Capabilities) -> bool,
) -> Result<client::ServerId, ProviderError> {
    let server = configured
        .into_iter()
        .find(|server| server.id.value == name)
        .ok_or_else(|| ProviderError::failed(format!("no MCP server is named '{}'", safe(name))))?;
    if !offers(&server.capabilities) {
        return Err(ProviderError::Unsupported);
    }
    Ok(server.id)
}

/// The answer `event` carries, or `None` while the operation is still going.
fn settled(
    event: Result<client::OperationEvent, client::BrokerError>,
) -> Result<Option<client::Response>, ProviderError> {
    match event.map_err(broker_error)? {
        client::OperationEvent::Completed(response) => Ok(Some(response)),
        client::OperationEvent::InputRequired(pending) => {
            pending.cancel();
            Err(ProviderError::failed(
                "the MCP server asked for input, which /mcp cannot collect here",
            ))
        }
        client::OperationEvent::Progress(_)
        | client::OperationEvent::InputProgress(_)
        | client::OperationEvent::EngineRequest(_) => Ok(None),
    }
}

async fn list_resources(server_name: &str, templates: bool) -> Result<String, ProviderError> {
    let connected = Connected::open(server_name, if templates { offers_templates } else { offers_resources }).await?;
    let mut listing = Listing::default();
    let mut items = Vec::new();
    let mut cursor = None;
    loop {
        let next = if templates {
            let client::Response::Templates(page) = connected
                .ask(client::FeatureRequest::ListResourceTemplates(cursor))
                .await?
            else {
                return Err(another_feature());
            };
            let page_items = page.items.into_iter().map(|item| template_summary(server_name, item));
            listing.extend(&mut items, page_items, resource_bytes)?;
            page.next_cursor
        } else {
            let client::Response::Resources(page) =
                connected.ask(client::FeatureRequest::ListResources(cursor)).await?
            else {
                return Err(another_feature());
            };
            let page_items = page.items.into_iter().map(|item| resource_summary(server_name, item));
            listing.extend(&mut items, page_items, resource_bytes)?;
            page.next_cursor
        };
        cursor = listing.turn_page(next)?;
        if cursor.is_none() {
            break;
        }
    }
    let action = if templates {
        FeatureAction::ResourceTemplates
    } else {
        FeatureAction::ResourceList
    };
    shown(&render_resource_catalog(
        action,
        server_name,
        &ResourceCatalogResult { items },
    ))
}

async fn read_resource(server_name: &str, uri: &str) -> Result<String, ProviderError> {
    let connected = Connected::open(server_name, offers_resources).await?;
    let client::Response::ResourceContents(contents) = connected
        .ask(client::FeatureRequest::ReadResource(uri.to_owned()))
        .await?
    else {
        return Err(another_feature());
    };
    shown(&render_resource_read(&ResourceReadResult {
        server_name: server_name.to_owned(),
        uri: uri.to_owned(),
        contents: contents.into_iter().map(resource_content).collect::<Result<_, _>>()?,
        untrusted: true,
        protocol_diagnostic: None,
    }))
}

async fn list_prompts(server_name: &str) -> Result<String, ProviderError> {
    let connected = Connected::open(server_name, offers_prompts).await?;
    let mut listing = Listing::default();
    let mut items = Vec::new();
    let mut cursor = None;
    loop {
        let client::Response::Prompts(page) = connected.ask(client::FeatureRequest::ListPrompts(cursor)).await? else {
            return Err(another_feature());
        };
        let page_items = page.prompts.into_iter().map(|item| prompt_summary(server_name, item));
        listing.extend(&mut items, page_items, prompt_bytes)?;
        cursor = listing.turn_page(page.next_cursor)?;
        if cursor.is_none() {
            break;
        }
    }
    shown(&render_prompt_catalog(server_name, &PromptCatalogResult { items }))
}

async fn get_prompt(server_name: &str, prompt_name: &str, arguments_json: &str) -> Result<String, ProviderError> {
    let connected = Connected::open(server_name, offers_prompts).await?;
    let request = types::PromptGet {
        name: prompt_name.to_owned(),
        arguments_json: arguments_json.to_owned(),
    };
    let client::Response::Prompt(result) = connected.ask(client::FeatureRequest::GetPrompt(request)).await? else {
        return Err(another_feature());
    };
    shown(&render_prompt_get(&PromptGetResult {
        server_name: server_name.to_owned(),
        name: prompt_name.to_owned(),
        description: result.description,
        messages: prompt_messages(result.messages)?,
        untrusted: true,
        protocol_diagnostic: None,
    }))
}

async fn complete(ref_kind: types::CompleteRef, request: FeatureRequest<'_>) -> Result<String, ProviderError> {
    let connected = Connected::open(request.server_name, |offered| offered.completion).await?;
    let client::Response::Completion(result) = connected
        .ask(client::FeatureRequest::Complete(types::CompleteRequest {
            ref_kind,
            ref_name: request.identity.to_owned(),
            argument_name: request.argument_name.to_owned(),
            argument_value: request.value.to_owned(),
            context_arguments_json: None,
        }))
        .await?
    else {
        return Err(another_feature());
    };
    check_completion(&result.values)?;
    shown(&render_completion(
        request.action,
        &request,
        &CompletionResult {
            server_name: request.server_name.to_owned(),
            values: result.values,
            total: result.total.map(u64::from),
            has_more: Some(result.has_more),
            protocol_diagnostic: None,
        },
    ))
}

const fn offers_resources(offered: &types::Capabilities) -> bool {
    offered.resources
}

const fn offers_templates(offered: &types::Capabilities) -> bool {
    offered.resource_templates
}

const fn offers_prompts(offered: &types::Capabilities) -> bool {
    offered.prompts
}

/// How much of one paged catalog has been read, held to the native bounds.
#[derive(Default)]
pub(super) struct Listing {
    pages: usize,
    items: usize,
    bytes: usize,
    cursors: BTreeSet<String>,
}

impl Listing {
    fn extend<Item>(
        &mut self,
        held: &mut Vec<Item>,
        page: impl IntoIterator<Item = Item>,
        bytes: fn(&Item) -> usize,
    ) -> Result<(), ProviderError> {
        for item in page {
            self.count_item(bytes(&item))?;
            held.push(item);
        }
        Ok(())
    }

    /// Charges one listed item of `bytes` bytes.
    pub(super) fn count_item(&mut self, bytes: usize) -> Result<(), ProviderError> {
        self.items += 1;
        self.bytes = self.bytes.saturating_add(bytes);
        if self.items > resources::Limits::default().max_resources || self.bytes > MCP_FEATURE_RESPONSE_FRAME_CAP_BYTES
        {
            return Err(too_large());
        }
        Ok(())
    }

    /// Accepts the cursor of the next page, or `None` after the last one.
    pub(super) fn turn_page(&mut self, next: Option<String>) -> Result<Option<String>, ProviderError> {
        let Some(cursor) = next else {
            return Ok(None);
        };
        let limits = resources::Limits::default();
        self.pages += 1;
        if self.pages >= limits.max_pages || cursor.len() > limits.max_cursor_bytes {
            return Err(too_large());
        }
        if !self.cursors.insert(cursor.clone()) {
            return Err(ProviderError::failed("the MCP server repeated a page of its listing"));
        }
        Ok(Some(cursor))
    }
}

fn resource_bytes(item: &ResourceSummary) -> usize {
    item.uri.len()
        + item.name.len()
        + optional_bytes(&item.title)
        + optional_bytes(&item.description)
        + optional_bytes(&item.mime_type)
}

fn prompt_bytes(item: &PromptSummary) -> usize {
    let arguments: usize = item
        .arguments
        .iter()
        .map(|argument| argument.name.len() + optional_bytes(&argument.description))
        .sum();
    item.name.len() + optional_bytes(&item.title) + optional_bytes(&item.description) + arguments
}

fn optional_bytes(value: &Option<String>) -> usize {
    value.as_ref().map_or(0, String::len)
}

fn check_prompt_arguments(arguments_json: &str) -> Result<(), ProviderError> {
    if arguments_json.len() > prompts::Limits::default().max_arguments_json_bytes {
        return Err(ProviderError::failed("the prompt arguments are too large"));
    }
    match serde_json::from_str(arguments_json) {
        Ok(Value::Object(_)) => Ok(()),
        Ok(_) | Err(_) => Err(ProviderError::failed("the prompt arguments are not a JSON object")),
    }
}

fn check_completion(values: &[String]) -> Result<(), ProviderError> {
    let total: usize = values.iter().map(String::len).sum();
    if values.len() > MAX_COMPLETION_VALUES
        || total > MAX_COMPLETION_BYTES
        || values.iter().any(|value| value.len() > MAX_COMPLETION_VALUE_BYTES)
    {
        return Err(too_large());
    }
    Ok(())
}

/// The rendering as a terminal may print it, refused rather than cut when it is
/// past what one feature response may hold.
fn shown(rendered: &str) -> Result<String, ProviderError> {
    let safe = TerminalSafe::encode(rendered.as_bytes(), MCP_FEATURE_RESPONSE_FRAME_CAP_BYTES);
    if safe.was_truncated() {
        return Err(too_large());
    }
    Ok(safe.into_string())
}

fn too_large() -> ProviderError {
    ProviderError::failed("the MCP server's answer is larger than this session accepts")
}

fn another_feature() -> ProviderError {
    ProviderError::failed("the MCP host answered with another feature")
}

fn invalid_content() -> ProviderError {
    ProviderError::failed("the MCP server's answer is not well-formed")
}

fn resource_summary(server_name: &str, item: types::ResourceDescriptor) -> ResourceSummary {
    ResourceSummary {
        server_name: server_name.to_owned(),
        uri: item.uri,
        name: item.name,
        title: item.title,
        description: item.description,
        mime_type: item.mime_type,
        is_template: false,
    }
}

fn template_summary(server_name: &str, item: types::ResourceTemplate) -> ResourceSummary {
    ResourceSummary {
        server_name: server_name.to_owned(),
        uri: item.uri_template,
        name: item.name,
        title: item.title,
        description: item.description,
        mime_type: item.mime_type,
        is_template: true,
    }
}

fn prompt_summary(server_name: &str, item: types::Prompt) -> PromptSummary {
    PromptSummary {
        server_name: server_name.to_owned(),
        name: item.name,
        title: item.title,
        description: item.description,
        arguments: item
            .arguments
            .into_iter()
            .map(|argument| prompts::Argument {
                name: argument.name,
                description: argument.description,
                required: argument.required,
            })
            .collect(),
    }
}

fn resource_content(content: types::ResourceContent) -> Result<common::ResourceContent, ProviderError> {
    // The renderer writes these two into its envelope as they are.
    parsed(content.annotations_json.as_deref())?;
    parsed(content.metadata_json.as_deref())?;
    Ok(common::ResourceContent {
        uri: content.uri,
        mime_type: content.mime_type,
        annotations_json: content.annotations_json,
        metadata_json: content.metadata_json,
        data: match content.data {
            types::ResourceData::Text(text) => common::ResourceData::Text(text),
            types::ResourceData::Blob(bytes) => common::ResourceData::Blob(base64::encode(&bytes)),
        },
    })
}

fn prompt_messages(messages: Vec<types::PromptMessage>) -> Result<Vec<prompts::Message>, ProviderError> {
    let mut read = Vec::with_capacity(messages.len());
    for message in messages {
        let role = match message.role {
            types::Role::User => prompts::Role::User,
            types::Role::Assistant => prompts::Role::Assistant,
        };
        for content in message.content {
            if read.len() == prompts::Limits::default().max_messages {
                return Err(too_large());
            }
            let (content_kind, content) = content_json(content)?;
            read.push(prompts::Message {
                role,
                content_kind,
                content_json: content.to_string(),
            });
        }
    }
    Ok(read)
}

/// One content block in the wire shape the native renderer reads.
fn content_json(content: types::Content) -> Result<(prompts::ContentKind, Value), ProviderError> {
    let mut fields = Map::new();
    let kind = match content.value {
        types::ContentValue::Text(text) => {
            fields.insert("text".to_owned(), text.into());
            prompts::ContentKind::Text
        }
        types::ContentValue::Image(image) => {
            binary(&mut fields, &image);
            prompts::ContentKind::Image
        }
        types::ContentValue::Audio(audio) => {
            binary(&mut fields, &audio);
            prompts::ContentKind::Audio
        }
        types::ContentValue::ResourceLink(link) => {
            fields.insert("uri".to_owned(), link.uri.into());
            fields.insert("name".to_owned(), link.name.into());
            optional(&mut fields, "title", link.title.map(Value::from));
            optional(&mut fields, "description", link.description.map(Value::from));
            optional(&mut fields, "mimeType", link.mime_type.map(Value::from));
            optional(&mut fields, "size", link.size.map(Value::from));
            optional(&mut fields, "icons", parsed(link.icons_json.as_deref())?);
            prompts::ContentKind::ResourceLink
        }
        types::ContentValue::Embedded(embedded) => {
            let mut resource = Map::new();
            resource.insert("uri".to_owned(), embedded.uri.into());
            optional(&mut resource, "mimeType", embedded.media_type.map(Value::from));
            optional(
                &mut resource,
                "annotations",
                parsed(embedded.annotations_json.as_deref())?,
            );
            optional(&mut resource, "_meta", parsed(embedded.metadata_json.as_deref())?);
            match embedded.data {
                types::ResourceData::Text(text) => resource.insert("text".to_owned(), text.into()),
                types::ResourceData::Blob(bytes) => resource.insert("blob".to_owned(), base64::encode(&bytes).into()),
            };
            fields.insert("resource".to_owned(), resource.into());
            prompts::ContentKind::Resource
        }
    };
    fields.insert("type".to_owned(), kind.label().into());
    optional(&mut fields, "annotations", parsed(content.annotations_json.as_deref())?);
    optional(&mut fields, "_meta", parsed(content.metadata_json.as_deref())?);
    Ok((kind, fields.into()))
}

fn binary(fields: &mut Map<String, Value>, content: &types::BinaryContent) {
    fields.insert("data".to_owned(), base64::encode(&content.data).into());
    fields.insert("mimeType".to_owned(), content.media_type.clone().into());
}

fn optional(fields: &mut Map<String, Value>, name: &str, value: Option<Value>) {
    if let Some(value) = value {
        fields.insert(name.to_owned(), value);
    }
}

fn parsed(json: Option<&str>) -> Result<Option<Value>, ProviderError> {
    json.map(serde_json::from_str)
        .transpose()
        .map_err(|_| invalid_content())
}

#[cfg(test)]
mod tests;
