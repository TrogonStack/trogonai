use serde_json::json;

use super::*;

#[test]
fn capabilities_are_read_from_whatever_shape_the_server_sent() {
    let rich = Capabilities::from_initialize_result(&json!({"capabilities": {
        "positionEncoding": "utf-8",
        "diagnosticProvider": {"interFileDependencies": true, "workspaceDiagnostics": false},
        "textDocumentSync": {"openClose": true, "change": 1, "save": {"includeText": true}},
    }}));
    assert_eq!(
        rich,
        Capabilities {
            encoding: PositionEncoding::Utf8,
            pull_diagnostics: true,
            save: Save::WithText,
            offers: Offers::default(),
        }
    );

    let bare = Capabilities::from_initialize_result(&json!({"capabilities": {"textDocumentSync": 1}}));
    assert_eq!(bare, Capabilities::default());
}

#[test]
fn a_diagnostic_without_a_range_or_message_is_skipped_and_a_missing_severity_is_an_error() {
    let list = json!([
        {"range": {"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 5}},
         "message": "mismatched types", "code": "E0308", "source": "rustc"},
        {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}},
         "message": "unused", "severity": 2, "code": 7},
        {"message": "no range"},
        {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}},
    ]);
    let parsed = parse_diagnostics(Some(&list));
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].severity, Severity::Error);
    assert_eq!(parsed[0].code.as_deref(), Some("E0308"));
    assert_eq!(parsed[1].severity, Severity::Warning);
    assert_eq!(parsed[1].code.as_deref(), Some("7"));
}

#[test]
fn a_published_report_keeps_its_version_when_it_has_one() {
    let published = parse_published(Some(&json!({
        "uri": "file:///a.rs", "version": 4, "diagnostics": []
    })))
    .expect("a well-formed notification");
    assert_eq!(published.version, Some(4));
    let unversioned = parse_published(Some(&json!({"uri": "file:///a.rs", "diagnostics": []}))).unwrap();
    assert_eq!(unversioned.version, None);
}

#[test]
fn configuration_is_answered_per_item_by_section() {
    let settings = json!({"rust-analyzer": {"check": {"command": "clippy"}}});
    let answer = configuration_answer(
        Some(&json!({"items": [
            {"section": "rust-analyzer"},
            {"section": "rust-analyzer.check"},
            {"section": "missing"},
            {},
        ]})),
        Some(&settings),
    );
    assert_eq!(
        answer,
        json!([
            {"check": {"command": "clippy"}},
            {"command": "clippy"},
            null,
            settings,
        ])
    );
    assert_eq!(
        configuration_answer(Some(&json!({"items": [{}, {}]})), None),
        json!([null, null])
    );
}

#[test]
fn initialize_does_not_advertise_work_done_progress() {
    let params = initialize_params("file:///w", "w", Some(&json!({"cargo": {}})));
    assert!(params.pointer("/capabilities/window/workDoneProgress").is_none());
    assert_eq!(params["initializationOptions"], json!({"cargo": {}}));
    assert_eq!(
        params.pointer("/capabilities/textDocument/publishDiagnostics/versionSupport"),
        Some(&json!(true))
    );
}

fn range(line: u32, from: u32, to: u32) -> Value {
    json!({"start": {"line": line, "character": from}, "end": {"line": line, "character": to}})
}

#[test]
fn navigation_providers_are_offered_by_true_or_an_options_object() {
    let capabilities = Capabilities::from_initialize_result(&json!({"capabilities": {
        "definitionProvider": true,
        "referencesProvider": {"workDoneProgress": false},
        "hoverProvider": false,
        "documentSymbolProvider": null,
    }}));
    assert_eq!(
        capabilities.offers,
        Offers {
            definition: true,
            references: true,
            hover: false,
            document_symbols: false,
            workspace_symbols: false,
        }
    );
}

#[test]
fn a_location_link_lands_on_the_targets_name_not_its_whole_declaration() {
    let links = parse_locations(&json!([{
        "originSelectionRange": range(0, 0, 3),
        "targetUri": "file:///w/b.rs",
        "targetRange": range(4, 0, 30),
        "targetSelectionRange": range(4, 7, 12),
    }]));
    assert_eq!(
        links,
        vec![WireLocation {
            uri: "file:///w/b.rs".to_owned(),
            start: WirePosition { line: 4, character: 7 },
            end: WirePosition { line: 4, character: 12 },
        }]
    );
    let single = parse_locations(&json!({"uri": "file:///w/a.rs", "range": range(1, 2, 3)}));
    assert_eq!(single.len(), 1);
    assert!(parse_locations(&Value::Null).is_empty());
    assert_eq!(
        parse_locations(&json!([{"uri": "file:///w/a.rs"}, {"uri": "file:///w/a.rs", "range": range(0, 0, 1)}])).len(),
        1,
        "a location without a range is skipped"
    );
}

#[test]
fn hover_marked_strings_keep_their_language_as_a_fence_and_are_joined() {
    let text = parse_hover(&json!({"contents": [
        {"language": "rust", "value": "fn parse(input: &str) -> Ast"},
        "Parses the input.",
        "",
    ]}));
    assert_eq!(
        text.as_deref(),
        Some("```rust\nfn parse(input: &str) -> Ast\n```\n\nParses the input.")
    );
    let markup = parse_hover(&json!({"contents": {"kind": "markdown", "value": "**x**"}}));
    assert_eq!(markup.as_deref(), Some("**x**"));
    assert_eq!(parse_hover(&json!({"contents": ""})), None);
    assert_eq!(parse_hover(&Value::Null), None);
}

#[test]
fn document_symbols_are_flattened_with_their_parent_as_container() {
    let symbols = parse_document_symbols(
        &json!([{
            "name": "Parser", "kind": 23, "range": range(0, 0, 40),
            "selectionRange": range(0, 11, 17),
            "children": [{"name": "parse", "kind": 6, "range": range(2, 4, 30),
                          "selectionRange": range(2, 11, 16)}],
        }]),
        "file:///w/a.rs",
    );
    let named: Vec<_> = symbols
        .iter()
        .map(|symbol| (symbol.name.as_str(), symbol.kind, symbol.container.as_deref()))
        .collect();
    assert_eq!(
        named,
        vec![("Parser", "struct", None), ("parse", "method", Some("Parser"))]
    );
    assert_eq!(symbols[1].location.start.character, 11);
}

#[test]
fn symbol_information_keeps_its_own_location_and_container() {
    let symbols = parse_workspace_symbols(&json!([
        {"name": "parse", "kind": 12, "containerName": "parser",
         "location": {"uri": "file:///w/p.rs", "range": range(9, 7, 12)}},
        {"name": "Lexer", "kind": 5, "location": {"uri": "file:///w/l.rs"}},
        {"kind": 5, "location": {"uri": "file:///w/l.rs"}},
    ]));
    assert_eq!(symbols.len(), 2);
    assert_eq!(symbols[0].kind, "function");
    assert_eq!(symbols[0].container.as_deref(), Some("parser"));
    assert_eq!(symbols[0].location.start.line, 9);
    assert_eq!(
        symbols[1].location.start.line, 0,
        "a range-less workspace symbol starts at its document"
    );
}
