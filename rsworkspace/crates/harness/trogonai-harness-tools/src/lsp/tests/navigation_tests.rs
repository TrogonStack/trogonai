use trogonai_harness_host::language_services::ScriptedLanguageServices;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;

fn at(line: u32, column: u32) -> Position {
    Position { line, column }
}

fn tool(services: &Arc<ScriptedLanguageServices>) -> LspTool {
    LspTool::new(services.clone(), Duration::from_secs(1))
}

fn text(outcome: Result<ToolOutcome, ToolError>) -> String {
    outcome.expect("the call succeeds").content
}

fn refusal(outcome: Result<ToolOutcome, ToolError>) -> String {
    match outcome {
        Err(ToolError::InvalidArguments(message)) => message,
        other => panic!("expected a correctable refusal, got {other:?}"),
    }
}

#[test]
fn a_symbol_named_twice_on_a_line_asks_which_one() {
    let services = Arc::new(ScriptedLanguageServices::new().navigating(Navigation::Locations {
        locations: Vec::new(),
        outside_workspace: 0,
    }));
    let files = MemoryFileSystem::new().with_file("/work/a.rs", "fn x() {}\nlet a = parse(parse(input));\n");

    let message = refusal(call(
        &tool(&services),
        serde_json::json!({"operation": "definition", "path": "a.rs", "line": 2, "symbol": "parse"}),
        files.clone(),
    ));
    assert!(message.contains("appears 2 times"), "{message}");
    assert!(message.contains("columns 9, 15"), "{message}");
    assert!(services.queries().is_empty(), "nothing is asked until it is clear");

    call(
        &tool(&services),
        serde_json::json!({"operation": "definition", "path": "a.rs", "line": 2,
                                   "symbol": "parse", "occurrence": 2}),
        files,
    )
    .unwrap();
    assert_eq!(
        services.queries(),
        vec![Query::Definition {
            path: PathBuf::from("/work/a.rs"),
            position: at(2, 15),
        }]
    );
}

#[test]
fn a_symbol_not_on_the_line_quotes_the_line() {
    let services = Arc::new(ScriptedLanguageServices::new());
    let files = MemoryFileSystem::new().with_file("/work/a.rs", "let p = parser(input);\n");

    let message = refusal(call(
        &tool(&services),
        serde_json::json!({"operation": "hover", "path": "a.rs", "line": 1, "symbol": "parse"}),
        files.clone(),
    ));
    assert!(
        message.contains("which reads: let p = parser(input);"),
        "a name inside a longer one is not it: {message}"
    );

    let message = refusal(call(
        &tool(&services),
        serde_json::json!({"operation": "hover", "path": "a.rs", "line": 9, "symbol": "p"}),
        files,
    ));
    assert!(message.contains("past the end"), "{message}");
    assert!(services.queries().is_empty());
}

#[test]
fn references_are_listed_with_their_line_text_and_capped() {
    let source: String = (1..=60).map(|n| format!("call_{n}(parse);\n")).collect();
    let locations = (1..=60)
        .map(|line| Location {
            path: PathBuf::from("/work/src/b.rs"),
            start: at(line, 9),
            end: at(line, 14),
        })
        .collect();
    let services = Arc::new(ScriptedLanguageServices::new().navigating(Navigation::Locations {
        locations,
        outside_workspace: 2,
    }));
    let files = MemoryFileSystem::new()
        .with_file("/work/src/a.rs", "pub fn parse() {}\n")
        .with_file("/work/src/b.rs", &source);

    let body = text(call(
        &tool(&services),
        serde_json::json!({"operation": "references", "path": "src/a.rs", "line": 1, "symbol": "parse"}),
        files,
    ));

    assert!(
        body.starts_with("60 references of `parse` at src/a.rs:1:8:\nsrc/b.rs:1:9  call_1(parse);"),
        "{body}"
    );
    assert_eq!(body.matches("src/b.rs:").count(), MAX_LOCATIONS);
    assert!(body.contains("\nand 10 more not shown"), "{body}");
    assert!(body.ends_with("\n2 outside the workspace not shown"), "{body}");
}

#[test]
fn document_symbols_include_the_position_for_navigation() {
    let services = Arc::new(ScriptedLanguageServices::new().navigating(Navigation::Symbols {
        symbols: vec![Symbol {
            name: "parse".to_owned(),
            kind: "function".to_owned(),
            location: Location {
                path: PathBuf::from("/work/src/p.rs"),
                start: at(1, 8),
                end: at(1, 13),
            },
            container: None,
        }],
        outside_workspace: 0,
    }));
    let body = text(call(
        &tool(&services),
        serde_json::json!({"operation": "document_symbols", "path": "src/p.rs"}),
        MemoryFileSystem::new().with_file("/work/src/p.rs", "pub fn parse() {}\n"),
    ));
    assert_eq!(body, "1 symbol in src/p.rs:\n  function parse  line 1, column 8");
}

#[test]
fn workspace_symbols_include_the_position_without_a_path_argument() {
    let services = Arc::new(ScriptedLanguageServices::new().navigating(Navigation::Symbols {
        symbols: vec![Symbol {
            name: "parse".to_owned(),
            kind: "function".to_owned(),
            location: Location {
                path: PathBuf::from("/work/src/p.rs"),
                start: at(3, 8),
                end: at(3, 13),
            },
            container: Some("parser".to_owned()),
        }],
        outside_workspace: 0,
    }));

    let body = text(call(
        &tool(&services),
        serde_json::json!({"operation": "workspace_symbols", "query": "parse"}),
        MemoryFileSystem::new(),
    ));

    assert_eq!(
        body,
        "1 symbol matching \"parse\":\n  function parse (in parser)  src/p.rs:3:8"
    );
    assert_eq!(
        services.queries(),
        vec![Query::WorkspaceSymbols {
            query: "parse".to_owned()
        }]
    );
    assert_eq!(
        tool(&services).spec().permission_target,
        PermissionTarget::PathOptionalExisting,
        "with no path the call is judged against the workspace"
    );
}

#[test]
fn an_unsupported_operation_names_the_server() {
    let services = Arc::new(ScriptedLanguageServices::new().navigating(Navigation::Unsupported {
        server: "rust".to_owned(),
    }));
    let files = MemoryFileSystem::new().with_file("/work/a.rs", "fn parse() {}\n");

    let body = text(call(
        &tool(&services),
        serde_json::json!({"operation": "hover", "path": "a.rs", "line": 1, "symbol": "parse"}),
        files,
    ));

    assert_eq!(body, "rust does not support hover");
}

#[test]
fn a_symbol_search_before_any_server_started_says_how_to_start_one() {
    let services = Arc::new(ScriptedLanguageServices::new().navigating(Navigation::Unavailable(Unavailable::Starting)));

    let body = text(call(
        &tool(&services),
        serde_json::json!({"operation": "workspace_symbols", "query": "x"}),
        MemoryFileSystem::new(),
    ));

    assert!(body.starts_with("workspace: language server still starting"), "{body}");
    assert!(body.contains("ask about a file first"), "{body}");
}

#[test]
fn long_hover_text_is_cut_without_leaving_a_fence_open() {
    let long = format!("```rust\n{}\n```", "x\n".repeat(2_000));
    let rendered = render_navigation(
        &Query::Hover {
            path: PathBuf::from("/work/a.rs"),
            position: at(1, 1),
        },
        "`x`",
        &Navigation::Hover(long),
        Some(&root()),
        &BTreeMap::new(),
    );
    assert!(rendered.len() < MAX_HOVER_BYTES + 64, "{}", rendered.len());
    assert_eq!(rendered.matches("```").count() % 2, 0, "{rendered}");
    assert!(rendered.ends_with("(cut)"));
}

fn json(outcome: Result<ToolOutcome, ToolError>) -> serde_json::Value {
    serde_json::from_str(&text(outcome)).expect("a json answer")
}

#[test]
fn a_program_gets_locations_as_fields_with_the_lines_text() {
    let services = Arc::new(ScriptedLanguageServices::new().navigating(Navigation::Locations {
        locations: vec![Location {
            path: PathBuf::from("/work/src/b.rs"),
            start: at(2, 5),
            end: at(2, 10),
        }],
        outside_workspace: 1,
    }));
    let files = MemoryFileSystem::new()
        .with_file("/work/src/a.rs", "pub fn parse() {}\n")
        .with_file("/work/src/b.rs", "fn main() {\n    parse();\n}\n");

    let answer = json(call(
        &tool(&services),
        serde_json::json!({"operation": "references", "path": "src/a.rs", "line": 1,
                                   "symbol": "parse", "format": "json"}),
        files,
    ));

    assert_eq!(
        answer,
        serde_json::json!({
            "locations": [{"path": "src/b.rs", "line": 2, "column": 5,
                           "end_line": 2, "end_column": 10, "text": "parse();"}],
            "truncated": 0,
            "outside_workspace": 1,
        })
    );
}

#[test]
fn a_program_gets_symbols_hover_and_refusals_as_fields() {
    let services = Arc::new(
        ScriptedLanguageServices::new()
            .navigating(Navigation::Symbols {
                symbols: vec![Symbol {
                    name: "Parser".to_owned(),
                    kind: "struct".to_owned(),
                    location: Location {
                        path: PathBuf::from("/work/a.rs"),
                        start: at(1, 8),
                        end: at(1, 14),
                    },
                    container: None,
                }],
                outside_workspace: 0,
            })
            .navigating(Navigation::Hover("fn parse()".to_owned()))
            .navigating(Navigation::Unsupported {
                server: "rust".to_owned(),
            }),
    );
    let files = MemoryFileSystem::new().with_file("/work/a.rs", "pub struct Parser;\n");

    let symbols = json(call(
        &tool(&services),
        serde_json::json!({"operation": "document_symbols", "path": "a.rs", "format": "json"}),
        files.clone(),
    ));
    assert_eq!(symbols["symbols"][0]["name"], "Parser");
    assert_eq!(symbols["symbols"][0]["path"], "a.rs");
    assert_eq!(symbols["symbols"][0]["container"], serde_json::Value::Null);

    let hover = json(call(
        &tool(&services),
        serde_json::json!({"operation": "hover", "path": "a.rs", "line": 1,
                                   "symbol": "Parser", "format": "json"}),
        files.clone(),
    ));
    assert_eq!(hover, serde_json::json!({"hover": "fn parse()"}));

    let unsupported = json(call(
        &tool(&services),
        serde_json::json!({"operation": "hover", "path": "a.rs", "line": 1,
                                   "symbol": "Parser", "format": "json"}),
        files,
    ));
    assert_eq!(unsupported, serde_json::json!({"unsupported": "rust"}));
}

#[test]
fn a_program_gets_diagnostics_as_fields() {
    let services = Arc::new(ScriptedLanguageServices::new().answering(DiagnosticsReport {
        files: vec![file(vec![diagnostic("mismatched types", 3)], 0, 0)],
        unavailable: Vec::new(),
    }));
    let files = MemoryFileSystem::new().with_file("/work/src/lib.rs", "x\n");

    let answer = json(call(
        &tool(&services),
        serde_json::json!({"operation": "diagnostics", "path": "src/lib.rs", "format": "json"}),
        files,
    ));

    assert_eq!(
        answer["files"][0]["diagnostics"][0],
        serde_json::json!({"severity": "error", "code": "E0308", "line": 3,
                                   "column": 5, "message": "mismatched types"})
    );
    assert_eq!(answer["files"][0]["path"], "src/lib.rs");
}

#[test]
fn an_ambiguous_symbol_or_an_unknown_format_is_refused_in_any_format() {
    let services = Arc::new(ScriptedLanguageServices::new());
    let files = MemoryFileSystem::new().with_file("/work/a.rs", "f(f)\n");

    let message = refusal(call(
        &tool(&services),
        serde_json::json!({"operation": "hover", "path": "a.rs", "line": 1,
                                   "symbol": "f", "format": "json"}),
        files.clone(),
    ));
    assert!(message.contains("appears 2 times"), "{message}");

    let message = refusal(call(
        &tool(&services),
        serde_json::json!({"operation": "diagnostics", "path": "a.rs", "format": "xml"}),
        files,
    ));
    assert!(message.contains("\"format\" must be"), "{message}");
    assert!(services.queries().is_empty());
}

#[test]
fn a_program_may_call_the_tool() {
    let services = Arc::new(ScriptedLanguageServices::new());
    let tool = tool(&services);
    assert!(tool.script_callable());
    assert_eq!(tool.spec().risk, ToolRisk::ReadOnly);
}

#[test]
fn fields_another_operation_takes_are_refused() {
    let services = Arc::new(ScriptedLanguageServices::new());
    let message = refusal(call(
        &tool(&services),
        serde_json::json!({"operation": "workspace_symbols", "query": "x", "path": "a.rs"}),
        MemoryFileSystem::new(),
    ));
    assert!(message.contains("\"path\" is not allowed"), "{message}");
}

#[test]
fn position_queries_forward_server_coordinates_without_resolving_a_symbol_from_source() {
    let services = Arc::new(ScriptedLanguageServices::new().navigating(Navigation::Locations {
        locations: Vec::new(),
        outside_workspace: 0,
    }));
    let tool = LspTool::by_position(services.clone(), Duration::from_secs(1));
    let files = MemoryFileSystem::new().with_file("/work/a.rs", "");
    let properties = &tool.spec().input_schema["properties"];
    assert!(properties.get("column").is_some());
    assert!(properties.get("symbol").is_none());
    for column in [
        serde_json::Value::Null,
        serde_json::json!(0),
        serde_json::json!(u64::MAX),
    ] {
        assert!(
            call(
                &tool,
                serde_json::json!({"operation": "definition", "path": "a.rs", "line": 2, "column": column}),
                files.clone()
            )
            .is_err()
        );
    }
    call(
        &tool,
        serde_json::json!({"operation": "definition", "path": "a.rs", "line": 2, "column": 15}),
        files,
    )
    .unwrap();
    assert_eq!(
        services.queries(),
        vec![Query::Definition {
            path: PathBuf::from("/work/a.rs"),
            position: at(2, 15)
        }]
    );
}
