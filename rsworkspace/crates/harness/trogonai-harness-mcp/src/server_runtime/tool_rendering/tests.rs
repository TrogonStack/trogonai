use super::*;

const GENEROUS: ContextBound<'static> = ContextBound {
    effective_bytes: 4096,
    source: "compiled default",
};

fn tool(name: &str, description: &str) -> McpTool {
    McpTool {
        server_name: "docs".to_owned(),
        original_name: name.to_owned(),
        prefixed_name: format!("mcp__docs__{name}"),
        title: None,
        description: description.to_owned(),
        input_schema_json: "{}".to_owned(),
        output_schema_json: None,
        icons_json: None,
        annotations_json: None,
        metadata_json: None,
        tags: vec!["mcp".to_owned(), "docs".to_owned()],
        search_text: String::new(),
        server_instructions: None,
    }
}

fn kept(count: usize) -> SearchSelection {
    SearchSelection {
        selected_count: count,
        total_matches: count,
        observed_bytes: 0,
        limit_triggered: false,
        next_cursor: None,
    }
}

#[test]
fn a_tool_is_rendered_with_its_description_under_both_names_it_is_asked_for() {
    let rendered = tool_metadata_json(&tool("search", "Finds things"), GENEROUS);

    assert_eq!(
        rendered,
        r#"{"name":"mcp__docs__search","server":"docs","description":"Finds things","purpose":"Finds things","schema_loaded":false,"usage":["mcp","docs"]}"#
    );
}

#[test]
fn a_description_is_encoded_for_the_model_before_it_is_measured() {
    let rendered = tool_metadata_json(&tool("search", "a<b"), GENEROUS);

    assert!(rendered.contains(r#""description":"a&lt;b""#));
}

#[test]
fn a_description_too_long_for_its_bound_is_cut_and_the_cut_is_reported() {
    let bound = ContextBound {
        effective_bytes: 4,
        source: "workspace settings",
    };

    let rendered = tool_metadata_json(&tool("search", "Finds things"), bound);

    assert!(rendered.contains(r#""description":"Find""#));
    assert!(rendered.contains(
            r#""context_limit":{"name":"mcp_description_bytes","action":"truncated","observed_bytes":12,"effective_bytes":4,"source":"workspace settings","override":"--context-limit mcp_description_bytes=BYTES|off"}"#
        ));
}

#[test]
fn a_search_that_showed_everything_reports_only_what_it_showed() {
    let matches = [tool("search", "Finds things")];

    let selection = kept(1);
    let rendered = render_search_result(&matches, &selection, GENEROUS, GENEROUS);

    assert!(rendered.ends_with(r#"],"count":1,"total_matches":1,"more_available":false,"next_cursor":null}"#));
}

#[test]
fn a_search_holding_more_than_it_showed_says_so() {
    let matches = [tool("search", "Finds things"), tool("read", "Reads things")];
    let selection = SearchSelection {
        total_matches: 2,
        next_cursor: Some("c1:m:1:1:1".to_owned()),
        ..kept(1)
    };

    let rendered = render_search_result(&matches, &selection, GENEROUS, GENEROUS);

    assert!(rendered.contains(r#""count":1,"total_matches":2,"more_available":true,"next_cursor":"c1:m:1:1:1""#));
}

#[test]
fn a_search_stopped_by_its_own_bound_names_the_bound_and_counts_what_it_dropped() {
    let matches = [tool("search", "Finds things"), tool("read", "Reads things")];
    let selection = SearchSelection {
        selected_count: 1,
        total_matches: 2,
        observed_bytes: 900,
        limit_triggered: true,
        next_cursor: None,
    };
    let result_limit = ContextBound {
        effective_bytes: 512,
        source: "command line",
    };

    let rendered = render_search_result(&matches, &selection, GENEROUS, result_limit);

    assert!(rendered.contains(
            r#""context_limit":{"name":"mcp_search_result_bytes","action":"omitted","omitted_count":1,"observed_bytes":900,"effective_bytes":512,"source":"command line","override":"--context-limit mcp_search_result_bytes=BYTES|off"}"#
        ));
}

#[test]
fn a_search_that_cut_nothing_says_nothing_to_the_person() {
    let matches = [tool("search", "Finds things")];

    assert_eq!(render_search_notice(&matches, &kept(1), GENEROUS, GENEROUS), None);
}

#[test]
fn a_description_that_was_cut_is_named_to_the_person() {
    let matches = [tool("search", "Finds things")];
    let bound = ContextBound {
        effective_bytes: 4,
        source: "global settings",
    };

    let notice = render_search_notice(&matches, &kept(1), bound, GENEROUS).expect("a description was cut");

    assert_eq!(
        notice,
        "[context] MCP description for \"mcp__docs__search\" truncated: observed=12 bytes effective=4 bytes source=global settings; override with --context-limit mcp_description_bytes=BYTES|off\n"
    );
}

#[test]
fn the_tools_a_search_dropped_are_named_to_the_person() {
    let matches = [tool("search", "Finds"), tool("read", "Reads"), tool("write", "Writes")];
    let selection = SearchSelection {
        selected_count: 1,
        total_matches: 2,
        observed_bytes: 900,
        limit_triggered: true,
        next_cursor: None,
    };
    let result_limit = ContextBound {
        effective_bytes: 512,
        source: "command line",
    };

    let notice = render_search_notice(&matches, &selection, GENEROUS, result_limit).expect("two tools were dropped");

    assert_eq!(
        notice,
        "[context] MCP search omitted 2 tool(s) (mcp__docs__read, mcp__docs__write): observed=900 bytes effective=512 bytes source=command line; override with --context-limit mcp_search_result_bytes=BYTES|off"
    );
}

#[test]
fn a_schema_notice_names_the_tool_the_action_and_the_bound() {
    let notice = render_schema_notice(
        "mcp__docs__search",
        "truncated",
        9000,
        ContextBound {
            effective_bytes: 4096,
            source: "workspace settings",
        },
        "mcp_tool_schema_bytes",
    );

    assert_eq!(
        notice,
        "[context] MCP schema \"mcp__docs__search\" truncated: observed=9000 bytes effective=4096 bytes source=workspace settings; override with --context-limit mcp_tool_schema_bytes=BYTES|off"
    );
}
