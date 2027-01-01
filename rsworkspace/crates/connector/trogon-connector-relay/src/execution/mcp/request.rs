use std::fmt;

use serde_json::{Map, Value};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::McpToolName;

pub(crate) fn validate_tool_name(tool: &McpToolName) -> Result<(), McpRequestError> {
    if tool.value.is_empty() {
        return Err(McpRequestError::EmptyToolName);
    }
    if tool.value.chars().count() > MAX_TOOL_NAME_CHARS {
        return Err(McpRequestError::ToolNameTooLong);
    }
    if tool.value.chars().any(char::is_control) {
        return Err(McpRequestError::ToolNameControlCharacter);
    }
    Ok(())
}

/// The `tools/call` parameters admitted for one MCP invocation.
///
/// The tool name is the existing `McpToolName` contract. Arguments stay a JSON
/// object so the session MCP gateway can serialize the canonical MCP request
/// without a provider-specific envelope.
#[derive(Clone, PartialEq)]
pub struct McpToolRequest {
    tool: McpToolName,
    arguments: Map<String, Value>,
}

impl fmt::Debug for McpToolRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpToolRequest")
            .field("tool", &self.tool)
            .finish_non_exhaustive()
    }
}

impl McpToolRequest {
    pub fn new(tool: McpToolName, arguments: Map<String, Value>) -> Result<Self, McpRequestError> {
        validate_tool_name(&tool)?;
        Ok(Self { tool, arguments })
    }

    pub fn from_json(tool: McpToolName, arguments: Value) -> Result<Self, McpRequestError> {
        match arguments {
            Value::Object(arguments) => Self::new(tool, arguments),
            _ => Err(McpRequestError::ArgumentsNotObject),
        }
    }

    pub const fn tool(&self) -> &McpToolName {
        &self.tool
    }

    pub const fn arguments(&self) -> &Map<String, Value> {
        &self.arguments
    }
}

/// The `result` object of a successful MCP `tools/call` response.
///
/// `is_error` mirrors the MCP `isError` flag. The session MCP gateway owns
/// wire-level response validation; this value is the admitted result it may
/// release to the caller.
#[derive(Clone, PartialEq)]
pub struct McpToolResponse {
    result: Map<String, Value>,
    is_error: bool,
}

impl fmt::Debug for McpToolResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpToolResponse")
            .field("is_error", &self.is_error)
            .finish_non_exhaustive()
    }
}

impl McpToolResponse {
    pub fn from_json(result: Value) -> Result<Self, McpResponseError> {
        let Value::Object(result) = result else {
            return Err(McpResponseError::ResultNotObject);
        };
        if !result.contains_key("content") {
            return Err(McpResponseError::MissingContent);
        }
        if result.get("content").is_some_and(|content| !content.is_array()) {
            return Err(McpResponseError::InvalidContent);
        }
        let is_error = match result.get("isError") {
            None => false,
            Some(Value::Bool(is_error)) => *is_error,
            Some(_) => return Err(McpResponseError::InvalidIsError),
        };
        Ok(Self { result, is_error })
    }

    pub const fn result(&self) -> &Map<String, Value> {
        &self.result
    }

    pub const fn is_error(&self) -> bool {
        self.is_error
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum McpRequestError {
    #[error("MCP tool name is empty")]
    EmptyToolName,
    #[error("MCP tool name exceeds the bounded profile")]
    ToolNameTooLong,
    #[error("MCP tool name contains a control character")]
    ToolNameControlCharacter,
    #[error("MCP tool arguments must be a JSON object")]
    ArgumentsNotObject,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum McpResponseError {
    #[error("MCP tool result must be a JSON object")]
    ResultNotObject,
    #[error("MCP tool result is missing its content array")]
    MissingContent,
    #[error("MCP tool result content must be an array")]
    InvalidContent,
    #[error("MCP tool result isError must be a boolean")]
    InvalidIsError,
}

mod constants;
pub(crate) use constants::MAX_ADMITTED_TOOLS;
pub(crate) use constants::MAX_TOOL_NAME_CHARS;
