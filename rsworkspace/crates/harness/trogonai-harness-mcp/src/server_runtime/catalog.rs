//! What the runtime holds about one configured server: what it published, when
//! that was learned, and under whose authority.
//!
//! Everything a server published is a snapshot rather than a fact. A tool list
//! is what one connection said at one moment under one authenticated identity,
//! so each snapshot carries the generation numbers of all three. When any of
//! them moves, the snapshot still describes what was true then, and is no
//! longer an answer to what is true now.

use serde_json::Value;
use trogonai_harness_types::ToolImage;

use crate::feature_cache::{CacheKey, Capability, Digest, SnapshotMetadata};
use crate::features::common::{ResourceContent, ResourceData};
use crate::features::prompts;
use crate::features::resources;
use crate::features::tools;
use crate::runtime::{Access, InputResponder};
use crate::tool_image::{MAX_RESULT_FRAME_BYTES, MAX_TOOL_IMAGES, extract, supported_media_type, valid_image};
use crate::tool_subscription::FeatureInvalidation;

pub use crate::contract::ServerConfig as McpServerConfig;
pub use crate::feature_cache::Freshness as ToolFreshness;

/// The catalog a server just answered `tools/list` with.
///
/// The identity is carried beside the catalog rather than left to be worked out
/// afterwards, because by then the headers may have been resolved again and the
/// answer would be filed under an identity that did not produce it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedToolCatalog {
    /// Every tool the server listed.
    pub catalog: tools::Catalog,
    /// Which authenticated identity produced it, when it is identity-specific.
    pub auth_identity: Option<Digest>,
}

/// Where a configured server stands right now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ServerState {
    /// Configured, but nothing is connected to it.
    #[default]
    Disconnected,
    /// Configured and deliberately left alone.
    Disabled,
    /// Connected, and answering.
    Ready,
    /// It was tried and it did not work.
    Failed,
}

impl ServerState {
    /// The name this state is written as wherever it is shown or logged.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Disconnected => "disconnected",
            Self::Disabled => "disabled",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }
}

/// How far discovery of a server's catalogs has got.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DiscoveryState {
    /// Not started.
    #[default]
    Idle,
    /// In flight.
    Loading,
    /// Finished, for better or worse.
    Complete,
}

/// One tool a server published.
///
/// The name is carried twice on purpose. `original_name` is what the server
/// calls it and what goes back on the wire; `prefixed_name` is what the model
/// is shown, and carries the server it came from so two servers publishing the
/// same name stay distinguishable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpTool {
    /// Which server published it.
    pub server_name: String,
    /// What the server calls it.
    pub original_name: String,
    /// What the model is shown, server included.
    pub prefixed_name: String,
    /// A display name, when the server offered one.
    pub title: Option<String>,
    /// What the tool says it does.
    pub description: String,
    /// The schema its arguments have to satisfy.
    pub input_schema_json: String,
    /// The schema its result promises to satisfy, when it promised one.
    pub output_schema_json: Option<String>,
    /// Icons the server offered, as the JSON it sent.
    pub icons_json: Option<String>,
    /// Annotations the server offered, as the JSON it sent.
    pub annotations_json: Option<String>,
    /// Anything else the server attached, as the JSON it sent.
    pub metadata_json: Option<String>,
    /// The tags it is findable under.
    pub tags: Vec<String>,
    /// The text a search over tools matches against.
    pub search_text: String,
    /// What the publishing server said about itself, bounded to what is
    /// searchable.
    pub server_instructions: Option<String>,
}

/// The tools one server published, and what makes them still current.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCatalogSnapshot {
    /// The tools, in the order the server sent them.
    pub tools: Vec<McpTool>,
    /// When this was learned and under what key it is cached.
    pub metadata: Option<SnapshotMetadata>,
    /// Which authenticated identity the server answered.
    pub auth_generation: u64,
    /// Whether the server is currently offering tools at all.
    ///
    /// A catalog that is present but unavailable is not an empty catalog: it is
    /// the last one that was true, held while the server is out of reach.
    pub available: bool,
}

impl Default for ToolCatalogSnapshot {
    /// The resource, template and prompt snapshots default `available` to `false` instead; the
    /// tools snapshot is deliberately the odd one out because an empty tool catalog is still
    /// one a server is offering.
    fn default() -> Self {
        Self {
            tools: Vec::new(),
            metadata: None,
            auth_generation: 0,
            available: true,
        }
    }
}

impl ToolCatalogSnapshot {
    /// An empty catalog for a server that is offering tools.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }
}

/// The resources one server published.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResourceCatalogSnapshot {
    /// The catalog, once one has been fetched.
    pub catalog: Option<resources::ResourceCatalog>,
    /// When this was learned and under what key it is cached.
    pub metadata: Option<SnapshotMetadata>,
    /// Which authenticated identity the server answered.
    pub auth_generation: u64,
    /// Whether the server is currently offering resources at all.
    pub available: bool,
}

/// The resource templates one server published.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResourceTemplateCatalogSnapshot {
    /// The catalog, once one has been fetched.
    pub catalog: Option<resources::TemplateCatalog>,
    /// When this was learned and under what key it is cached.
    pub metadata: Option<SnapshotMetadata>,
    /// Which authenticated identity the server answered.
    pub auth_generation: u64,
    /// Whether the server is currently offering templates at all.
    pub available: bool,
}

/// The prompts one server published.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptCatalogSnapshot {
    /// The catalog, once one has been fetched.
    pub catalog: Option<prompts::Catalog>,
    /// When this was learned and under what key it is cached.
    pub metadata: Option<SnapshotMetadata>,
    /// Which authenticated identity the server answered.
    pub auth_generation: u64,
    /// Whether the server is currently offering prompts at all.
    pub available: bool,
}

/// One resource read, remembered so the same read is not made twice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceReadCacheEntry {
    /// Which resource was read.
    pub uri: String,
    /// What came back.
    pub result: resources::ReadResult,
    /// When this was learned and under what key it is cached.
    pub metadata: SnapshotMetadata,
    /// Which authenticated identity the server answered.
    pub auth_generation: u64,
}

/// What a server said it can do, beyond publishing tools.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ServerCapabilities {
    /// It publishes resources.
    pub resources: bool,
    /// It announces when its resource list changes.
    pub resources_list_changed: bool,
    /// It accepts subscriptions to individual resources.
    pub resources_subscribe: bool,
    /// It publishes prompts.
    pub prompts: bool,
    /// It announces when its prompt list changes.
    pub prompts_list_changed: bool,
    /// It answers completion requests.
    pub completion: bool,
}

impl ServerCapabilities {
    /// Reports whether the server offers anything besides tools.
    ///
    /// The change announcements are deliberately not counted: announcing that a
    /// list changed is not itself a list anybody can read.
    #[must_use]
    pub const fn exposes_features(&self) -> bool {
        self.resources || self.prompts || self.completion
    }
}

/// One resource, as a caller asking for the catalog sees it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ResourceSummary {
    /// Which server published it.
    pub server_name: String,
    /// What names it.
    pub uri: String,
    /// What the server calls it.
    pub name: String,
    /// A display name, when the server offered one.
    pub title: Option<String>,
    /// What it says it is.
    pub description: Option<String>,
    /// What kind of bytes it hands over.
    pub mime_type: Option<String>,
    /// Whether the URI is a template rather than a resource that exists.
    pub is_template: bool,
}

/// Every resource within reach, across every server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ResourceCatalogResult {
    /// The resources.
    pub items: Vec<ResourceSummary>,
}

/// One prompt, as a caller asking for the catalog sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptSummary {
    /// Which server published it.
    pub server_name: String,
    /// What the server calls it.
    pub name: String,
    /// A display name, when the server offered one.
    pub title: Option<String>,
    /// What it says it does.
    pub description: Option<String>,
    /// What it has to be given.
    pub arguments: Vec<prompts::Argument>,
}

/// Every prompt within reach, across every server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptCatalogResult {
    /// The prompts.
    pub items: Vec<PromptSummary>,
}

/// Everything one call against a server's non-tool features may reach.
#[derive(Clone, Copy)]
pub struct FeatureCallOptions<'call> {
    /// Set when whoever started the call wants it stopped.
    pub cancel_flag: Option<&'call std::sync::atomic::AtomicBool>,
    /// Who answers a question the server asks mid-call.
    pub input_responder: Option<&'call dyn InputResponder>,
    /// How much of the MCP surface the call may reach.
    pub access: Access<'call>,
}

impl std::fmt::Debug for FeatureCallOptions<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FeatureCallOptions")
            .field("access", &self.access)
            .finish_non_exhaustive()
    }
}

/// What reading one resource handed over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceReadResult {
    /// Which server was read from.
    pub server_name: String,
    /// Which resource was read.
    pub uri: String,
    /// The contents, in the order the server sent them.
    pub contents: Vec<crate::features::common::ResourceContent>,
    /// Whether the contents are somebody else's words rather than the runtime's own.
    ///
    /// This defaults to true, and stays true unless something establishes
    /// otherwise: a resource read off a server is text the runtime did not write.
    pub untrusted: bool,
    /// What the protocol went wrong with along the way, when anything did.
    pub protocol_diagnostic: Option<String>,
}

impl ResourceReadResult {
    /// Rebuilds a result from a read the cache already holds.
    ///
    /// A cached read carries no protocol diagnostic: whatever went wrong on the
    /// way to it was reported when it was fetched, not every time it is served.
    #[must_use]
    pub fn from_cached(server_name: &str, uri: &str, result: &resources::ReadResult) -> Self {
        Self {
            server_name: server_name.to_owned(),
            uri: uri.to_owned(),
            contents: result.contents.clone(),
            untrusted: true,
            protocol_diagnostic: None,
        }
    }
}

/// What fetching one prompt handed over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptGetResult {
    /// Which server was asked.
    pub server_name: String,
    /// Which prompt was asked for.
    pub name: String,
    /// What it says it does.
    pub description: Option<String>,
    /// The messages it expands to.
    pub messages: Vec<prompts::Message>,
    /// Whether the messages are somebody else's words rather than the runtime's own.
    pub untrusted: bool,
    /// What the protocol went wrong with along the way, when anything did.
    pub protocol_diagnostic: Option<String>,
}

/// Images embedded in a resource read result that the model may be shown.
#[must_use]
pub fn resource_images(contents: &[ResourceContent]) -> Vec<ToolImage> {
    let mut images = Vec::new();
    let mut encoded_bytes = 0usize;
    for content in contents {
        if images.len() >= MAX_TOOL_IMAGES {
            break;
        }
        let ResourceData::Blob(data) = &content.data else {
            continue;
        };
        let Some(mime_type) = content.mime_type.as_deref() else {
            continue;
        };
        if !supported_media_type(mime_type) {
            continue;
        }
        let Some(next_bytes) = encoded_bytes.checked_add(data.len()) else {
            break;
        };
        if next_bytes > MAX_RESULT_FRAME_BYTES || !valid_image(data, mime_type) {
            continue;
        }
        images.push(ToolImage {
            data: data.clone(),
            mime_type: mime_type.to_owned(),
        });
        encoded_bytes = next_bytes;
    }
    images
}

/// Images embedded in a prompt result that the model may be shown.
#[must_use]
pub fn prompt_images(messages: &[prompts::Message]) -> Vec<ToolImage> {
    let content = messages
        .iter()
        .filter_map(|message| serde_json::from_str::<Value>(&message.content_json).ok())
        .flat_map(|value| match value {
            Value::Array(items) => items,
            item => vec![item],
        })
        .collect::<Vec<_>>();
    extract(&content)
}

/// What asking a server to complete an argument handed over.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CompletionResult {
    /// Which server answered.
    pub server_name: String,
    /// The completions it offered.
    pub values: Vec<String>,
    /// How many it has in total, when it said.
    pub total: Option<u64>,
    /// Whether there are more than it sent, when it said.
    pub has_more: Option<bool>,
    /// What the protocol went wrong with along the way, when anything did.
    pub protocol_diagnostic: Option<String>,
}

/// Everything a tool call needs to still be talking to the same thing when it
/// lands.
///
/// A call is admitted against one connection, one catalog and one stdio
/// session. All three can be replaced while the call is in flight, so all three
/// are written down at admission and compared again before the call commits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCallSnapshot {
    /// Which server the tool came from.
    pub server_name: String,
    /// What the server calls the tool.
    pub original_name: String,
    /// What the model was shown.
    pub prefixed_name: String,
    /// The schema the arguments were checked against.
    pub input_schema_json: String,
    /// The schema the result was promised to satisfy.
    pub output_schema_json: Option<String>,
    /// The cache partition the catalog entry came from.
    pub cache_key: CacheKey,
    /// Which connection published it.
    pub connection_generation: u64,
    /// Which catalog generation published it.
    pub catalog_generation: u64,
    /// Which stdio session published it, when the transport has sessions.
    pub stdio_generation: Option<u64>,
}

/// Which kind of thing a feature identity names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FeatureIdentityKind {
    /// A resource that exists.
    Resource,
    /// A prompt.
    Prompt,
    /// A resource template.
    ResourceTemplate,
}

impl FeatureIdentityKind {
    /// The server-side call whose cache entry this identity lives in.
    pub const fn capability(self) -> Capability {
        match self {
            Self::Resource => Capability::ResourcesList,
            Self::Prompt => Capability::PromptsList,
            Self::ResourceTemplate => Capability::ResourceTemplatesList,
        }
    }

    /// Which of a server's catalogs this identity was listed in.
    pub const fn catalog_kind(self) -> FeatureCatalogKind {
        match self {
            Self::Resource => FeatureCatalogKind::Resources,
            Self::Prompt => FeatureCatalogKind::Prompts,
            Self::ResourceTemplate => FeatureCatalogKind::ResourceTemplates,
        }
    }
}

/// Everything a feature call needs to still be naming the same thing when it
/// lands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeatureIdentitySnapshot {
    /// Which server it came from.
    pub server_name: String,
    /// What the catalog entry is named by.
    pub identity: String,
    /// What the caller asked for, when a template made that a different string.
    pub requested_uri: Option<String>,
    /// Which kind of thing it is.
    pub kind: FeatureIdentityKind,
    /// The cache partition the catalog entry came from.
    pub cache_key: CacheKey,
    /// Which connection published it.
    pub connection_generation: u64,
    /// Which catalog generation published it.
    pub catalog_generation: u64,
}

/// Which of a server's catalogs is being talked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FeatureCatalogKind {
    /// The resource list.
    Resources,
    /// The resource template list.
    ResourceTemplates,
    /// The prompt list.
    Prompts,
}

impl FeatureCatalogKind {
    /// The server-side call this catalog is the answer to.
    pub const fn capability(self) -> Capability {
        match self {
            Self::Resources => Capability::ResourcesList,
            Self::ResourceTemplates => Capability::ResourceTemplatesList,
            Self::Prompts => Capability::PromptsList,
        }
    }

    /// The wire name of this catalog.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Resources => "resources",
            Self::ResourceTemplates => "resource_templates",
            Self::Prompts => "prompts",
        }
    }

    /// The notification that makes this catalog no longer current.
    pub const fn invalidation(self) -> FeatureInvalidation {
        match self {
            Self::Resources => FeatureInvalidation::Resources,
            Self::ResourceTemplates => FeatureInvalidation::ResourceTemplates,
            Self::Prompts => FeatureInvalidation::Prompts,
        }
    }
}

#[cfg(test)]
mod tests;
