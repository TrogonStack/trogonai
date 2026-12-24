use trogonai_harness_contracts::schema::{DESCRIPTION_MAX_BYTES, capped_description};

use super::*;

#[test]
fn with_language_servers_the_description_teaches_lsp_instead_of_refusing_built_ins() {
    let plain = McpRunScriptTool::new();
    assert!(plain.spec.description.contains(ONLY_MCP));
    assert!(!plain.spec.description.contains("lsp."));

    let with_lsp = McpRunScriptTool::with_language_services();
    assert!(!with_lsp.spec.description.contains(ONLY_MCP));
    assert!(with_lsp.spec.description.contains("await lsp.references("));
}

fn code_description(tool: &McpRunScriptTool) -> &str {
    tool.spec.input_schema["properties"]["code"]["description"]
        .as_str()
        .expect("the code argument is described")
}

#[test]
fn both_descriptions_reach_a_provider_whole() {
    for tool in [McpRunScriptTool::new(), McpRunScriptTool::with_language_services()] {
        let description = &tool.spec.description;
        assert!(
            description.len() <= DESCRIPTION_MAX_BYTES,
            "{} bytes is more than a provider is sent",
            description.len()
        );
        assert_eq!(capped_description(description), description.as_str());
        assert!(
            code_description(&tool).len() <= DESCRIPTION_MAX_BYTES,
            "the code argument is described in {} bytes",
            code_description(&tool).len()
        );
    }
}

#[test]
fn what_was_being_cut_off_is_still_said() {
    for tool in [McpRunScriptTool::new(), McpRunScriptTool::with_language_services()] {
        let description = &tool.spec.description;
        assert!(description.contains("A call that needs approval is asked about"));
        assert!(description.contains("There is no require, fetch, process, filesystem or timer."));
        assert!(code_description(&tool).contains("`console.log` lines are shown after the result."));
    }
}

#[test]
fn the_lookups_are_listed_where_the_program_is_written() {
    let plain = McpRunScriptTool::new();
    for call in ["mcp.servers()", "mcp.search(", "mcp.describe(name)"] {
        assert!(code_description(&plain).contains(call), "missing {call}");
    }
    assert!(!code_description(&plain).contains("lsp."));
    assert!(plain.spec.description.contains("the code argument lists"));
}

#[test]
fn with_language_servers_every_lsp_call_is_listed_on_the_code_argument() {
    let with_lsp = McpRunScriptTool::with_language_services();
    for call in [
        "lsp.references(path, line, symbol, { occurrence })",
        "lsp.definition(",
        "lsp.hover(",
        "lsp.diagnostics(path)",
        "lsp.documentSymbols(path)",
        "lsp.workspaceSymbols(query)",
    ] {
        assert!(code_description(&with_lsp).contains(call), "missing {call}");
    }
}

#[test]
fn a_program_must_be_a_non_blank_string() {
    assert!(program(&serde_json::json!({})).is_err());
    assert!(program(&serde_json::json!({ "code": 3 })).is_err());
    assert!(program(&serde_json::json!({ "code": "  \n" })).is_err());
    assert_eq!(program(&serde_json::json!({ "code": "return 1" })), Ok("return 1"));
}

#[test]
fn a_program_over_the_size_limit_is_refused_with_both_sizes() {
    let code = "x".repeat(MAX_PROGRAM_BYTES + 1);
    let refusal = program(&serde_json::json!({ "code": code })).expect_err("too large");
    assert!(refusal.contains(&(MAX_PROGRAM_BYTES + 1).to_string()));
    assert!(refusal.contains(&MAX_PROGRAM_BYTES.to_string()));
}
