//! Running MCP servers: connecting to them, asking them what they publish, and
//! keeping what they said only for as long as it is still true.
//!
//! An MCP server is somebody else's program, started or reached by the runtime and
//! trusted with nothing. Three things follow, and this module is organized
//! around them.
//!
//! Nothing a server sends is unbounded. Every response, page, subscription
//! event and completion is capped before it arrives, in [`limits`].
//!
//! Nothing a server said stays true by default. What it published is held as a
//! snapshot stamped with the connection, catalog and authenticated identity it
//! came from, in [`catalog`], so an answer captured under one authority is
//! never handed out under another.
//!
//! Nothing runs without a way to stop it. Every attempt to reach a server
//! carries the caller's give-up flag, the runtime's retirement flag, and a
//! deadline, in [`connection`].

pub mod access_guard;
pub mod access_view;
pub mod auth_challenge_capture;
pub mod authenticated_post;
pub mod authentication_notice;
pub mod bounded_scalar;
pub mod call_precommit;
pub mod catalog;
pub mod catalog_identity;
pub mod catalog_refresh;
pub mod catalog_snapshot;
pub mod catalog_store;
pub mod completion_call;
pub mod connect;
pub mod connection;
pub mod credential_lifecycle;
pub mod diagnostics;
pub mod digest;
pub mod discovery;
pub mod discovery_pass;
pub mod feature_call;
pub mod feature_catalog;
pub mod feature_catalog_fetch;
pub mod feature_catalog_refresh;
pub mod feature_operations;
pub mod feature_queries;
pub mod feature_rendering;
pub mod feature_request;
pub mod feature_send;
pub mod feature_startup;
pub mod handshake;
pub mod health_credentials;
pub mod health_snapshot;
pub mod http_connect;
pub mod identity_snapshot;
pub mod interactive_authentication;
pub mod legacy_completion_routing;
pub mod legacy_connect;
pub mod legacy_credentials;
pub mod legacy_elicitation;
pub mod legacy_http_connect;
pub mod legacy_reconnect;
pub mod legacy_server_requests;
pub mod legacy_url_interaction;
pub mod legacy_url_registry;
pub mod limits;
pub mod logout;
pub mod lookup;
pub mod modern_http_listener;
pub mod published_tools;
pub mod reload_guard;
pub mod request_ids;
pub mod requests;
pub mod resolved_headers;
pub mod resource_read_cache;
pub mod resource_read_publication;
pub mod resource_update_subscription;
pub mod roster;
pub mod runtime;
pub mod selected_schema;
pub mod server;
pub mod server_config_facts;
pub mod server_health;
pub mod server_recovery;
pub mod server_snapshot;
pub mod spawn;
pub mod sse_connect;
pub mod startup_diagnostic;
pub mod subscription_recovery;
pub mod subscription_start;
pub mod tool_binding;
pub mod tool_catalog_fetch;
pub mod tool_definition_snapshot;
pub mod tool_queries;
pub mod tool_rendering;
pub mod tool_send;
pub mod view_subject;
pub mod workspace_lifecycle;

pub use catalog::{
    CompletionResult, FeatureCallOptions, McpServerConfig, McpTool, PromptCatalogResult, PromptCatalogSnapshot,
    PromptGetResult, PromptSummary, ResourceCatalogResult, ResourceCatalogSnapshot, ResourceReadResult,
    ResourceSummary, ResourceTemplateCatalogSnapshot, ServerCapabilities, ServerState, ToolCatalogSnapshot,
    ToolFreshness,
};
pub use limits::{
    DEFAULT_MCP_SEARCH_LIMIT, MAX_MCP_SEARCH_LIMIT, MAX_MCP_TOOL_TAGS, MAX_RESOURCE_READ_CACHE_ENTRIES,
    MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES, MCP_FEATURE_RESPONSE_FRAME_CAP_BYTES, MCP_RESPONSE_FRAME_OVERHEAD_BYTES,
    MCP_SERVER_INSTRUCTION_SEARCH_BYTES, MCP_SUBSCRIPTION_EVENT_CAP_BYTES, MCP_TOOL_DESCRIPTION_SEARCH_BYTES,
    MCP_TOOL_SCHEMA_SEARCH_BYTES, MISSING_REQUIRED_CLIENT_CAPABILITY_CODE, allocate_runtime_generation,
};
