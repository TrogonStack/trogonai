use super::*;

#[test]
fn matches_server_recognizes_the_prefixed_namespace() {
    assert!(matches_server("mcp_docs_search", "docs"));
    assert!(!matches_server("mcp_notes_search", "docs"));
    assert!(!matches_server("search", "docs"));
}

struct Builtins(&'static [&'static str]);

impl ReservedToolNames for Builtins {
    fn is_reserved(&self, name: &str) -> bool {
        self.0.contains(&name)
    }
}

fn protocol_tool(name: &str) -> tools::Tool {
    tools::Tool {
        name: name.to_owned(),
        title: None,
        description: String::new(),
        input_schema_json: r#"{"type":"object"}"#.to_owned(),
        output_schema_json: None,
        icons_json: None,
        annotations_json: None,
        metadata_json: None,
    }
}

fn publication<'call>(reserved: &'call dyn ReservedToolNames, tracer: &'call Tracer) -> ToolPublication<'call> {
    ToolPublication {
        server_name: "docs",
        server_instructions: Some("about the docs"),
        transport: McpTransport::Stdio,
        protocol: StdioProtocol::Legacy,
        reserved,
        tracer,
    }
}

#[test]
fn a_name_carries_the_server_it_came_from() {
    let mut claimed = HashSet::new();
    let mut by_identity = HashMap::new();
    assert_eq!(
        allocate_tool_name("docs", "search", &NoReservedToolNames, &mut claimed, &mut by_identity),
        "mcp_docs_search"
    );
}

#[test]
fn anything_a_name_may_not_carry_becomes_an_underscore() {
    let mut claimed = HashSet::new();
    let mut by_identity = HashMap::new();
    assert_eq!(
        allocate_tool_name(
            "my docs!",
            "read/file",
            &NoReservedToolNames,
            &mut claimed,
            &mut by_identity
        ),
        "mcp_my_docs__read_file"
    );
}

#[test]
fn a_server_or_tool_with_no_name_still_gets_one() {
    let mut claimed = HashSet::new();
    let mut by_identity = HashMap::new();
    assert_eq!(
        allocate_tool_name("", "", &NoReservedToolNames, &mut claimed, &mut by_identity),
        "mcp_server_tool"
    );
}

#[test]
fn a_name_already_answered_to_is_numbered_until_it_is_not() {
    let mut claimed = HashSet::new();
    claimed.insert("mcp_docs_search".to_owned());
    claimed.insert("mcp_docs_search_2".to_owned());
    let mut by_identity = HashMap::new();
    let builtins = Builtins(&["mcp_docs_search_3"]);

    assert_eq!(
        allocate_tool_name("docs", "search", &builtins, &mut claimed, &mut by_identity),
        "mcp_docs_search_4"
    );
}

#[test]
fn a_name_is_cut_back_to_leave_room_for_what_makes_it_unique() {
    let long = "a".repeat(120);
    let mut claimed = HashSet::new();
    let mut by_identity = HashMap::new();
    let plain = allocate_tool_name(&long, "tool", &NoReservedToolNames, &mut claimed, &mut by_identity);
    assert_eq!(plain.len(), MAX_TOOL_NAME_BYTES);

    let mut claimed = HashSet::new();
    claimed.insert(plain);
    let mut by_identity = HashMap::new();
    let numbered = allocate_tool_name(&long, "tool", &NoReservedToolNames, &mut claimed, &mut by_identity);
    assert_eq!(numbered.len(), MAX_TOOL_NAME_BYTES);
    assert!(numbered.ends_with("_2"));
}

/// Without by-identity memory, the second ask for the identical
/// `(server, tool)` pair would see its own first alias already sitting
/// in `claimed` and suffix it to `mcp_docs_search_2` instead of reusing
/// it -- exactly the pollution that let a catalog's own second refresh
/// rename a tool out from under a call already in flight against it.
#[test]
fn a_tool_asked_about_twice_keeps_the_alias_it_was_given_first() {
    let tracer = Tracer::disabled();
    let mut claimed = HashSet::new();
    let mut by_identity = HashMap::new();
    let first = build_protocol_tools(
        &publication(&NoReservedToolNames, &tracer),
        &[protocol_tool("search")],
        &mut claimed,
        &mut by_identity,
    );
    let second = build_protocol_tools(
        &publication(&NoReservedToolNames, &tracer),
        &[protocol_tool("search")],
        &mut claimed,
        &mut by_identity,
    );

    assert_eq!(first.tools[0].prefixed_name, "mcp_docs_search");
    assert_eq!(second.tools[0].prefixed_name, "mcp_docs_search");
    assert_eq!(claimed.len(), 1);
}

#[test]
fn tags_name_the_protocol_the_server_and_the_tool() {
    assert_eq!(
        tool_tags("Docs Server", "read-File/now"),
        ["mcp", "docs", "server", "read-file", "now"]
    );
}

#[test]
fn a_tag_is_never_repeated_and_never_unbounded() {
    assert_eq!(tool_tags("mcp mcp", "mcp"), ["mcp"]);

    let many = (0..40).map(|index| format!("t{index}")).collect::<Vec<_>>().join(" ");
    assert_eq!(tool_tags(&many, "extra").len(), MAX_MCP_TOOL_TAGS);
}

#[test]
fn searchable_text_holds_everything_worth_matching_on_in_one_casing() {
    let tags = tool_tags("Docs", "Search");
    let text = search_text("Docs", "Search", "Finds THINGS", "{\"A\":1}", &tags);
    assert_eq!(text, "docs search finds things {\"a\":1} mcp docs search");
}

#[test]
fn every_token_in_a_query_has_to_be_found_somewhere() {
    let mut claimed = HashSet::new();
    let mut by_identity = HashMap::new();
    let tracer = Tracer::disabled();
    let catalog = build_protocol_tools(
        &publication(&NoReservedToolNames, &tracer),
        &[protocol_tool("search")],
        &mut claimed,
        &mut by_identity,
    );
    let tool = &catalog.tools[0];

    assert!(tool_matches_query(tool, "about the docs", "SEARCH"));
    assert!(tool_matches_query(tool, "about the docs", "search docs"));
    assert!(tool_matches_query(tool, "about the docs", "search about"));
    assert!(!tool_matches_query(tool, "about the docs", "search missing"));
}

#[test]
fn an_empty_query_matches_and_a_query_of_punctuation_does_not() {
    let mut claimed = HashSet::new();
    let mut by_identity = HashMap::new();
    let tracer = Tracer::disabled();
    let catalog = build_protocol_tools(
        &publication(&NoReservedToolNames, &tracer),
        &[protocol_tool("search")],
        &mut claimed,
        &mut by_identity,
    );
    let tool = &catalog.tools[0];

    assert!(tool_matches_query(tool, "", ""));
    assert!(!tool_matches_query(tool, "", "!!!"));
}

#[test]
fn a_tool_that_said_nothing_about_itself_is_still_described() {
    let mut claimed = HashSet::new();
    let mut by_identity = HashMap::new();
    let tracer = Tracer::disabled();
    let catalog = build_protocol_tools(
        &publication(&NoReservedToolNames, &tracer),
        &[protocol_tool("search")],
        &mut claimed,
        &mut by_identity,
    );

    assert_eq!(catalog.tools[0].description, UNDESCRIBED);
    assert!(catalog.tools[0].search_text.contains("mcp tool"));
    assert_eq!(catalog.tools[0].server_instructions.as_deref(), Some("about the docs"));
}

/// `search/legacy` and `search_legacy` sanitize to the identical base
/// name but are different identities (different raw tool names), so the
/// second catalog's tool is numbered against what the first one already
/// claimed rather than being handed that same base name back. Without
/// `claimed` carrying over from the first `build_protocol_tools` call to
/// the second, the second call would see no collision at all and the
/// model would be shown two different tools under one name.
#[test]
fn a_different_identity_that_collides_with_an_already_claimed_base_name_is_numbered() {
    let tracer = Tracer::disabled();
    let mut claimed = HashSet::new();
    let mut by_identity = HashMap::new();
    let first = build_protocol_tools(
        &publication(&NoReservedToolNames, &tracer),
        &[protocol_tool("search/legacy")],
        &mut claimed,
        &mut by_identity,
    );
    assert_eq!(first.tools[0].prefixed_name, "mcp_docs_search_legacy");
    assert_eq!(claimed.len(), 1);

    let second = build_protocol_tools(
        &publication(&NoReservedToolNames, &tracer),
        &[protocol_tool("search_legacy")],
        &mut claimed,
        &mut by_identity,
    );
    assert_eq!(second.tools[0].prefixed_name, "mcp_docs_search_legacy_2");
}

#[test]
fn a_schema_that_cannot_be_projected_is_left_out_only_where_it_would_be() {
    let tracer = Tracer::disabled();
    let mut unprojectable = protocol_tool("headered");
    unprojectable.input_schema_json = r#"{"type":"object","x-mcp-header":"X-Api-Key"}"#.to_owned();

    let mut claimed = HashSet::new();
    let mut by_identity = HashMap::new();
    let kept = build_protocol_tools(
        &publication(&NoReservedToolNames, &tracer),
        std::slice::from_ref(&unprojectable),
        &mut claimed,
        &mut by_identity,
    );
    assert_eq!(kept.tools.len(), 1);

    let mut modern_http = publication(&NoReservedToolNames, &tracer);
    modern_http.transport = McpTransport::Http;
    modern_http.protocol = StdioProtocol::Modern;
    let mut claimed = HashSet::new();
    let mut by_identity = HashMap::new();
    let dropped = build_protocol_tools(
        &modern_http,
        std::slice::from_ref(&unprojectable),
        &mut claimed,
        &mut by_identity,
    );
    assert!(dropped.tools.is_empty());
    assert!(claimed.is_empty());
}
