#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
mod constants;

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use board_client::{BoardClient, trogonai::board::v1alpha1 as api};
use constants::{BOARD_ID_FORMAT, METHODS};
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
    /// The tools that work on one board and so take the default board.
    board_tools: BTreeSet<&'static str>,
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

/// Where a tool's plain-string `boardId` input sits in its schema (a JSON pointer), or none for a tool that
/// does not address one board: some take an optional board filter, whose type is nullable. Requests that
/// share fields across a oneof nest them under `allOf`.
fn board_pointer(schema: &Map<String, Value>) -> Option<String> {
    let is_string = |at: &Value, path: &str| at.pointer(path).is_some_and(|kind| kind == "string");
    if schema
        .get("properties")
        .is_some_and(|properties| is_string(properties, "/boardId/type"))
    {
        return Some("/properties/boardId".into());
    }
    let parts = schema.get("allOf")?.as_array()?;
    let part = parts
        .iter()
        .position(|part| is_string(part, "/properties/boardId/type"))?;
    Some(format!("/allOf/{part}/properties/boardId"))
}

fn board_id_help(default_board: Option<&str>) -> String {
    match default_board {
        Some(board) => format!("The board ID: {BOARD_ID_FORMAT}. Optional here: defaults to `{board}`."),
        None => format!("Required. The board ID: {BOARD_ID_FORMAT}."),
    }
}

/// The RPCs that also have a route without a board in it: the dashboard views, where an empty `boardId` means
/// the caller's own views rather than a missing board.
fn boardless_rpcs(doc: &Value) -> BTreeSet<&str> {
    let routes = doc.get("paths").and_then(Value::as_object).into_iter().flatten();
    routes
        .filter(|(path, _)| !path.contains("{boardId}"))
        .flat_map(|(_, operations)| operations.as_object().into_iter().flatten())
        .filter_map(|(_, operation)| operation.get("summary")?.as_str())
        .collect()
}

#[cfg(test)]
fn tools(default_board: Option<&str>) -> Result<Vec<Tool>> {
    Ok(tools_and_boards(default_board)?.0)
}

fn tools_and_boards(default_board: Option<&str>) -> Result<(Vec<Tool>, BTreeSet<&'static str>)> {
    let doc: Value = serde_yaml_ng::from_str(include_str!("../../board-client/openapi.yaml"))?;
    let boardless = boardless_rpcs(&doc);
    let mut board_tools = BTreeSet::new();
    let schemas = doc
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .context("OpenAPI schema registry")?;
    let tools = METHODS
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
            let rpc = input
                .trim_start_matches("trogonai.board.v1alpha1.")
                .trim_end_matches("Request");
            if let Some(at) = board_pointer(&schema) {
                let mut root = Value::Object(schema);
                if let Some(Value::Object(board)) = root.pointer_mut(&at) {
                    if boardless.contains(rpc) {
                        board.insert(
                            "description".into(),
                            "Omit for your own dashboard views, or pass a board ID to use that board's views".into(),
                        );
                    } else {
                        board.insert("description".into(), board_id_help(default_board).into());
                        board_tools.insert(name);
                    }
                }
                let Value::Object(done) = root else {
                    unreachable!("built from an object")
                };
                schema = done;
            }
            Ok(Tool::new(name, description, schema))
        })
        .collect::<Result<_>>()?;
    Ok((tools, board_tools))
}

fn instructions(default_board: Option<&str>) -> String {
    let board = match default_board {
        Some(board) => format!(
            "The default board is `{board}`: leave boardId out and every board tool uses it, except the dashboard view tools, where leaving it out means your own dashboard. \
             board_list_boards lists the other boards you can read."
        ),
        None => format!(
            "This server has no default board, so pass boardId ({BOARD_ID_FORMAT}) on every call. \
             Call board_list_boards to find the boards you can use and their IDs; \
             the operator can set BOARD_ID to make one the default."
        ),
    };
    format!(
        "{board} To work on tasks: board_get_board lists the board's channels (board_list_tasks with channel `*` \
         shows tasks in all of them); board_claim_next with a channel claims a ready task and returns its \
         taskId and lease epoch; do the work; then board_change_task with that taskId and the epoch, as \
         complete, completeWithReply or fail. Then board_wait after the last cursor for more work."
    )
}

impl BoardTools {
    /// Fill a missing `boardId` from the default board, or say how to find one.
    fn with_board(&self, tool: &Tool, args: &mut Map<String, Value>) -> Result<()> {
        if !self.board_tools.contains(tool.name.as_ref())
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
    let (tools, board_tools) = tools_and_boards(default_board.as_deref())?;
    BoardTools {
        client,
        tools,
        board_tools,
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
