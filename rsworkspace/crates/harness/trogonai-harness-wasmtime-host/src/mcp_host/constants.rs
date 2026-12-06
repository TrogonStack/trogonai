//! Constants for the `mcp_host` module.

pub(super) const MAX_MCP_BROKERS: usize = 64;

pub(super) const MAX_MCP_SELECTED_TOOLS: usize = 256;

pub(super) const MAX_MCP_PENDING_INPUTS: usize = 128;

pub(super) const MAX_MCP_OPERATION_STREAMS: usize = 64;

pub(super) const MAX_MCP_SUBSCRIPTIONS: usize = 32;

pub(super) const MAX_MCP_SELECTED_METADATA_BYTES: usize = 8 * 1024 * 1024;

pub(super) const MAX_MCP_PENDING_METADATA_BYTES: usize = 8 * 1024 * 1024;
