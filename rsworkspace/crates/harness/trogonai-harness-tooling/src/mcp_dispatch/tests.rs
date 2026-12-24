use futures_executor::block_on;

use super::{CAPABILITY_SEARCH, MCP_SEARCH_TOOLS, MCP_SELECT_TOOL, is_idle_search_tool, run_search, run_select};
use crate::mcp_dispatch_args::{
    McpSearchToolsInput, McpSelectToolInput, NO_MCP_RUNTIME, selected_tool_message, unselectable_tool_message,
};
use trogonai_harness_contracts::{ExecutionFailure, ToolError};
use trogonai_harness_mcp::runtime::{
    Access, DynamicToolCatalog, RuntimeError, SchemaPayload, SearchResult, ToolSchemaResult,
};
use trogonai_harness_types::{ContentHash, McpToolBinding, ToolName};

fn binding() -> McpToolBinding {
    McpToolBinding {
        runtime_generation: 3,
        connection_generation: 1,
        catalog_generation: 2,
        auth_generation: 1,
        authority_id: 7,
        definition_digest: ContentHash::of(b"query(sql)"),
    }
}

#[derive(Default)]
struct Catalog {
    search: Option<Result<SearchResult, RuntimeError>>,
    schema: Option<Result<Option<ToolSchemaResult>, RuntimeError>>,
    nearest: Vec<&'static str>,
}

#[async_trait::async_trait(?Send)]
impl DynamicToolCatalog for Catalog {
    async fn search(
        &self,
        _query: &str,
        _limit: usize,
        _access: Access<'_>,
        _cancel: Option<&trogonai_harness_host::CancelToken>,
    ) -> Result<SearchResult, RuntimeError> {
        self.search.clone().expect("a search the test set up")
    }

    async fn schema_for(
        &self,
        _name: &str,
        _access: Access<'_>,
        _cancel: Option<&trogonai_harness_host::CancelToken>,
    ) -> Result<Option<ToolSchemaResult>, RuntimeError> {
        self.schema.clone().expect("a schema answer the test set up")
    }

    async fn nearest(&self, _name: &str, _access: Access<'_>) -> Vec<String> {
        self.nearest.iter().map(|name| (*name).to_owned()).collect()
    }
}

fn searching(query: &str) -> McpSearchToolsInput {
    McpSearchToolsInput {
        query: query.to_owned(),
        limit: 0,
    }
}

fn selecting(name: &str) -> McpSelectToolInput {
    McpSelectToolInput { name: name.to_owned() }
}

fn failed(error: ToolError) -> String {
    match error {
        ToolError::Failed(message) => message,
        other => panic!("expected a plain failure, got {other:?}"),
    }
}

#[test]
fn a_turn_with_no_mcp_runtime_says_so_rather_than_breaking() {
    assert_eq!(
        failed(block_on(run_search(None, &searching("deploy"), Access::Unrestricted)).expect_err("no catalogue"),),
        NO_MCP_RUNTIME,
    );
    assert_eq!(
        failed(
            block_on(run_select(None, &selecting("mcp__db__query"), Access::Unrestricted)).expect_err("no catalogue"),
        ),
        NO_MCP_RUNTIME,
    );
}

#[test]
fn a_search_hands_back_what_it_found_and_reports_what_it_had_to_say() {
    let catalog = Catalog {
        search: Some(Ok(SearchResult {
            model_output: "2 tools".to_owned(),
            notice: Some("the catalogue was truncated".to_owned()),
            selected_tools: Vec::new(),
        })),
        ..Catalog::default()
    };

    let outcome = block_on(run_search(Some(&catalog), &searching("deploy"), Access::Unrestricted)).expect("a search");

    assert_eq!(outcome.content, "2 tools");
    assert_eq!(
        outcome.observations.expect("a notice was reported").context_notices,
        vec!["the catalogue was truncated".to_owned()],
    );
}

#[test]
fn a_search_with_nothing_to_add_reports_nothing() {
    let catalog = Catalog {
        search: Some(Ok(SearchResult {
            model_output: "no tools".to_owned(),
            notice: None,
            selected_tools: Vec::new(),
        })),
        ..Catalog::default()
    };

    let outcome = block_on(run_search(Some(&catalog), &searching("deploy"), Access::Unrestricted)).expect("a search");

    assert!(outcome.observations.is_none());
}

#[test]
fn a_catalogue_that_failed_comes_back_as_an_execution_failure() {
    let catalog = Catalog {
        search: Some(Err(RuntimeError::failed("McpInputTimedOut"))),
        ..Catalog::default()
    };

    let body = failed(
        block_on(run_search(Some(&catalog), &searching("deploy"), Access::Unrestricted))
            .expect_err("a failing catalogue"),
    );

    assert_eq!(
        body,
        ExecutionFailure::from_error_name(
            ToolName::new(MCP_SEARCH_TOOLS).expect("a static tool name"),
            "McpInputTimedOut",
        )
        .to_json(),
    );
}

#[test]
fn a_selection_the_caller_may_not_have_is_not_found() {
    let catalog = Catalog {
        schema: Some(Ok(None)),
        ..Catalog::default()
    };

    assert_eq!(
        failed(
            block_on(run_select(
                Some(&catalog),
                &selecting("mcp__db__query"),
                Access::Unrestricted
            ))
            .expect_err("no such tool"),
        ),
        unselectable_tool_message("mcp__db__query", &[]),
    );
}

#[test]
fn a_selection_missing_its_server_prefix_names_the_tools_it_could_have_meant() {
    let catalog = Catalog {
        schema: Some(Ok(None)),
        nearest: vec!["mcp_mnemos_mnemos_recall", "mcp_mnemos_mnemos_context"],
        ..Catalog::default()
    };

    assert_eq!(
        failed(
            block_on(run_select(
                Some(&catalog),
                &selecting("mnemos_recall"),
                Access::Unrestricted
            ))
            .expect_err("no such tool"),
        ),
        "Dynamic MCP tool not found or not allowed: mnemos_recall. Closest tools you may select: \
         `mcp_mnemos_mnemos_recall`, `mcp_mnemos_mnemos_context`. Call mcp_select_tool with one of \
         these exact names.",
    );
}

#[test]
fn a_refused_name_is_not_suggested_back_to_itself() {
    let catalog = Catalog {
        schema: Some(Ok(None)),
        nearest: vec!["mcp_db_query"],
        ..Catalog::default()
    };

    assert_eq!(
        failed(
            block_on(run_select(
                Some(&catalog),
                &selecting("mcp_db_query"),
                Access::Unrestricted
            ))
            .expect_err("not allowed"),
        ),
        unselectable_tool_message("mcp_db_query", &[]),
    );
}

#[test]
fn a_name_no_tool_could_carry_is_refused_without_asking_the_catalogue() {
    let catalog = Catalog::default();

    assert_eq!(
        failed(block_on(run_select(Some(&catalog), &selecting(""), Access::Unrestricted)).expect_err("an empty name"),),
        unselectable_tool_message("", &[]),
    );
}

#[test]
fn a_refused_selection_still_says_what_it_had_to_say() {
    let catalog = Catalog {
        schema: Some(Ok(Some(ToolSchemaResult::Rejected(SchemaPayload {
            model_output: "that tool is disabled".to_owned(),
            notice: Some("one server is unreachable".to_owned()),
            binding: None,
        })))),
        ..Catalog::default()
    };

    let error = block_on(run_select(
        Some(&catalog),
        &selecting("mcp__db__query"),
        Access::Unrestricted,
    ))
    .expect_err("a refusal");

    match error {
        ToolError::Reported { message, observations } => {
            assert_eq!(message, "that tool is disabled");
            assert_eq!(
                observations.context_notices,
                vec!["one server is unreachable".to_owned()],
            );
        }
        other => panic!("expected a reported failure, got {other:?}"),
    }
}

#[test]
fn a_refusal_with_nothing_to_add_is_a_plain_failure() {
    let catalog = Catalog {
        schema: Some(Ok(Some(ToolSchemaResult::Rejected(SchemaPayload {
            model_output: "that tool is disabled".to_owned(),
            notice: None,
            binding: None,
        })))),
        ..Catalog::default()
    };

    assert_eq!(
        failed(
            block_on(run_select(
                Some(&catalog),
                &selecting("mcp__db__query"),
                Access::Unrestricted,
            ))
            .expect_err("a refusal"),
        ),
        "that tool is disabled",
    );
}

#[test]
fn a_selection_advertises_the_schema_for_the_next_step() {
    let catalog = Catalog {
        schema: Some(Ok(Some(ToolSchemaResult::Selected(SchemaPayload {
            model_output: r#"{"type":"object"}"#.to_owned(),
            notice: Some("one server is unreachable".to_owned()),
            binding: Some(binding()),
        })))),
        ..Catalog::default()
    };

    let outcome = block_on(run_select(
        Some(&catalog),
        &selecting("mcp__db__query"),
        Access::Unrestricted,
    ))
    .expect("a selection");

    assert_eq!(outcome.content, selected_tool_message("mcp__db__query"));

    let observations = outcome.observations.expect("a selection is reported");
    let selected = observations.selected_dynamic_tool.expect("the tool that was selected");
    assert_eq!(selected.name.as_str(), "mcp__db__query");
    assert_eq!(selected.schema_json, r#"{"type":"object"}"#);
    assert_eq!(selected.binding, Some(binding()));
    assert_eq!(
        observations.context_notices,
        vec!["one server is unreachable".to_owned()],
    );
}

#[test]
fn select_is_always_idle_once_every_mcp_tool_is_offered() {
    assert!(is_idle_search_tool(MCP_SELECT_TOOL, false));
    assert!(is_idle_search_tool(MCP_SELECT_TOOL, true));
}

#[test]
fn capability_search_stays_while_skills_are_left_out() {
    assert!(is_idle_search_tool(CAPABILITY_SEARCH, false));
    assert!(!is_idle_search_tool(CAPABILITY_SEARCH, true));
}

#[test]
fn other_tools_are_never_idle_search() {
    assert!(!is_idle_search_tool(MCP_SEARCH_TOOLS, false));
    assert!(!is_idle_search_tool("read_file", false));
}
