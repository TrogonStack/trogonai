#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
mod constants;

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use board_client::{BoardClient, trogonai::board::v1 as api};
use constants::METHODS;
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ListToolsResult, PaginatedRequestParams,
        ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
};
use serde::Serialize;
use serde_json::{Map, Value};
use trogon_std::env::{ReadEnv, SystemEnv};

#[derive(Serialize)]
struct ToolInvocationFailure {
    error: String,
}

struct BoardTools {
    client: BoardClient,
    tools: Vec<Tool>,
    default_board: Option<String>,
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

const BOARD_ID_FORMAT: &str =
    "`brd-` followed by 26 lowercase ULID characters, such as `brd-01hzx3k5m7n9p1q3r5s7t9v0w2`";

/// Whether a tool addresses one board: its `boardId` is a plain string, not the optional filter some tools take.
fn takes_board(schema: &Map<String, Value>) -> bool {
    schema
        .get("properties")
        .and_then(|properties| properties.get("boardId"))
        .and_then(|board| board.get("type"))
        .is_some_and(|kind| kind == "string")
}

fn board_id_help(default_board: Option<&str>) -> String {
    match default_board {
        Some(board) => format!("The board ID: {BOARD_ID_FORMAT}. Optional here: defaults to `{board}`."),
        None => format!("Required. The board ID: {BOARD_ID_FORMAT}."),
    }
}

fn tools(default_board: Option<&str>) -> Result<Vec<Tool>> {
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
            if takes_board(&schema)
                && let Some(Value::Object(board)) = schema.get_mut("properties").and_then(|p| p.get_mut("boardId"))
            {
                board.insert("description".into(), board_id_help(default_board).into());
            }
            Ok(Tool::new(name, description, schema))
        })
        .collect()
}

fn instructions(default_board: Option<&str>) -> String {
    let board = match default_board {
        Some(board) => format!("The default board is `{board}`: leave boardId out and every board tool uses it."),
        None => format!(
            "This server has no default board, so pass boardId ({BOARD_ID_FORMAT}) on every call; \
             the operator can set BOARD_ID to make one the default."
        ),
    };
    format!(
        "{board} To work on tasks: board_get_board lists the board's channels (board_list_tasks with channel `*` \
         shows tasks in all of them); board_claim_next with a channel claims a ready task and returns its \
         threadId and lease epoch; do the work; then board_change_task with that threadId and the epoch, as \
         complete, completeWithReply or fail. Then board_wait after the last cursor for more work."
    )
}

impl BoardTools {
    /// Fill a missing `boardId` from the default board, or say how to find one.
    fn with_board(&self, tool: &Tool, args: &mut Map<String, Value>) -> Result<()> {
        if !takes_board(&tool.input_schema)
            || args
                .get("boardId")
                .and_then(Value::as_str)
                .is_some_and(|b| !b.is_empty())
        {
            return Ok(());
        }
        let board = self.default_board.as_deref().with_context(|| {
            format!(
                "boardId is required: this server has no default board. Pass the board ID ({BOARD_ID_FORMAT}); \
                 ask the operator which board to use, or have them set BOARD_ID on the Board MCP server"
            )
        })?;
        args.insert("boardId".into(), board.into());
        Ok(())
    }
}

impl ServerHandler for BoardTools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions(instructions(self.default_board.as_deref()))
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
        let Some(tool) = self.tools.iter().find(|t| t.name == params.name) else {
            return Err(ErrorData::invalid_params("unknown Board tool", None));
        };
        let mut args = params.arguments.unwrap_or_default();
        let outcome = match self.with_board(tool, &mut args) {
            Ok(()) => self.invoke(&params.name, Value::Object(args)).await,
            Err(error) => Err(error),
        };
        let result = match outcome {
            Ok(value) => CallToolResult::structured(value),
            Err(error) => CallToolResult::structured_error(
                serde_json::to_value(ToolInvocationFailure {
                    error: error.to_string(),
                })
                .map_err(|_| ErrorData::internal_error("could not encode Board tool error", None))?,
            ),
        };
        Ok(result.into())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let endpoint = SystemEnv
        .var("BOARD_ENDPOINT")
        .unwrap_or_else(|_| "http://127.0.0.1:8080".into());
    let client = board_client::connect(
        &endpoint,
        connectrpc::Protocol::Connect,
        SystemEnv.var("BOARD_TOKEN").ok().as_deref(),
        SystemEnv.var("BOARD_PROFILE").ok().as_deref(),
    )?;
    let default_board = SystemEnv.var("BOARD_ID").ok().filter(|board| !board.is_empty());
    BoardTools {
        client,
        tools: tools(default_board.as_deref())?,
        default_board,
    }
    .serve(rmcp::transport::stdio())
    .await?
    .waiting()
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests;
