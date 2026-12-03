#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
use std::collections::{BTreeMap, BTreeSet};
use std::env;

use anyhow::{Context, Result};
use board_client::{BoardClient, board::v1 as api};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ListToolsResult, PaginatedRequestParams,
        ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
};
use serde_json::{Map, Value, json};

struct BoardTools {
    client: BoardClient,
    tools: Vec<Tool>,
}
include!(concat!(env!("OUT_DIR"), "/methods.rs"));

fn rewrite_refs(value: &mut Value, refs: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(reference)) = map.get_mut("$ref")
                && let Some(name) = reference.strip_prefix("#/components/schemas/")
            {
                refs.insert(name.into());
                *reference = format!("#/$defs/{name}");
            }
            for child in map.values_mut() {
                rewrite_refs(child, refs);
            }
        }
        Value::Array(items) => {
            for child in items {
                rewrite_refs(child, refs);
            }
        }
        _ => {}
    }
}

fn tools() -> Result<Vec<Tool>> {
    let doc: Value = serde_yaml_ng::from_str(include_str!("../../board-client/openapi.yaml"))?;
    let schemas = doc
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .context("OpenAPI schema registry")?;
    METHODS
        .iter()
        .map(|&(name, input, description)| {
            let mut root = schemas.get(input).cloned().context("missing RPC input schema")?;
            let mut pending = BTreeSet::new();
            rewrite_refs(&mut root, &mut pending);
            let mut defs = BTreeMap::new();
            while let Some(key) = pending.pop_first() {
                if defs.contains_key(&key) {
                    continue;
                }
                let mut def = schemas.get(&key).cloned().context("unresolved RPC schema reference")?;
                rewrite_refs(&mut def, &mut pending);
                defs.insert(key, def);
            }
            let mut schema: Map<String, Value> = root.as_object().cloned().context("expected object schema")?;
            if !defs.is_empty() {
                schema.insert("$defs".into(), serde_json::to_value(defs)?);
            }
            Ok(Tool::new(name, description, schema))
        })
        .collect()
}

impl ServerHandler for BoardTools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions("Read a channel, claim ready work, report its outcome with the lease epoch, then wait after the last cursor.")
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.tools.clone()))
    }
    async fn call_tool(
        &self,
        params: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if !self.tools.iter().any(|t| t.name == params.name) {
            return Err(ErrorData::invalid_params("unknown Board tool", None));
        }
        let result = match self
            .invoke(&params.name, Value::Object(params.arguments.unwrap_or_default()))
            .await
        {
            Ok(value) => CallToolResult::structured(value),
            Err(error) => CallToolResult::structured_error(json!({"error":error.to_string()})),
        };
        Ok(result.into())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let endpoint = env::var("BOARD_ENDPOINT").unwrap_or_else(|_| "http://127.0.0.1:8080".into());
    let client = board_client::connect(
        &endpoint,
        connectrpc::Protocol::Connect,
        env::var("BOARD_TOKEN").ok().as_deref(),
        env::var("BOARD_PROFILE").ok().as_deref(),
    )?;
    BoardTools {
        client,
        tools: tools()?,
    }
    .serve(rmcp::transport::stdio())
    .await?
    .waiting()
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn all_methods_have_local_input_schemas() {
        let tools = super::tools().unwrap();
        assert_eq!(tools.len(), super::METHODS.len());
        assert!(tools.iter().any(|t| t.name == "board_write_message"));
        for tool in tools {
            let schema = serde_json::to_string(&tool.input_schema).unwrap();
            assert!(!schema.contains("#/components/schemas/"));
        }
    }
}
