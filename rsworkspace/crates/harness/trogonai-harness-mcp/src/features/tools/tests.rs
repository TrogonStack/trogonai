use super::*;

const METADATA: &str = r#"{"io.modelcontextprotocol/related-task":{"taskId":"trogonai-test"}}"#;

fn page(response: &str, protocol: Protocol) -> Page {
    parse_list_page(response, protocol, &Limits::default()).expect("the page is well-formed")
}

#[test]
fn pages_keep_complete_metadata_validate_schemas_and_sort_deterministically() {
    let first = page(
        r#"{"jsonrpc":"2.0","id":1,"result":{"resultType":"complete","nextCursor":"p2","ttlMs":10,"cacheScope":"private","tools":[{"name":"zeta","title":"Zeta","description":"z","icons":[{"src":"data:image/png;base64,AA==","mimeType":"image/png","sizes":["16x16"],"theme":"dark"}],"annotations":{"readOnlyHint":true},"inputSchema":{"type":"object"},"outputSchema":{"type":"array","items":{"type":"integer"}},"_meta":{"vendor":"x"}}]}}"#,
        Protocol::Modern,
    );
    let second = page(
        r#"{"jsonrpc":"2.0","id":2,"result":{"resultType":"complete","tools":[{"name":"alpha","inputSchema":{"type":"object","properties":{"n":{"type":"integer"}}}}]}}"#,
        Protocol::Modern,
    );
    let mut builder = CatalogBuilder::new(Protocol::Modern);
    builder
        .append_page(first, 1_000, &Limits::default())
        .expect("the first page is acceptable");
    builder
        .append_page(second, 1_050, &Limits::default())
        .expect("the second page is acceptable");
    let catalog = builder.finish().expect("two pages make a catalog");

    assert_eq!(catalog.tools[0].name, "alpha");
    assert_eq!(catalog.tools[1].name, "zeta");
    assert_eq!(catalog.tools[1].title.as_deref(), Some("Zeta"));
    assert_eq!(catalog.tools[1].description, "z");
    assert!(catalog.tools[1].icons_json.is_some());
    assert!(catalog.tools[1].annotations_json.is_some());
    assert!(catalog.tools[1].output_schema_json.is_some());
    assert_eq!(catalog.tools[1].metadata_json.as_deref(), Some(r#"{"vendor":"x"}"#));
    assert_eq!(catalog.fetched_at_ms, 1_000);
    assert_eq!(catalog.expires_at_ms, 1_010);
    assert_eq!(catalog.cache_scope, CacheScope::Private);
}

#[test]
fn a_schema_only_the_server_can_decide_is_kept_rather_than_refused() {
    let listed = page(
        r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"simple","inputSchema":{"type":"object"}},{"name":"provider_pattern","inputSchema":{"type":"object","properties":{"email":{"type":"string","pattern":"^(?!\\.)(?!.*\\.\\.)[A-Za-z0-9_+.-]+@[A-Za-z0-9.-]+$"}}}}]}}"#,
        Protocol::Modern,
    );
    assert_eq!(listed.tools.len(), 2);
    assert_eq!(listed.tools[0].name, "simple");
    assert_eq!(listed.tools[1].name, "provider_pattern");
    assert!(listed.tools[1].input_schema_json.contains(r"^(?!\\."));
}

#[test]
fn a_negative_ttl_is_stale_now_and_an_empty_cursor_is_still_a_cursor() {
    let listed = page(
        r#"{"jsonrpc":"2.0","id":1,"result":{"resultType":"complete","nextCursor":"","ttlMs":-25,"cacheScope":"public","tools":[]}}"#,
        Protocol::Modern,
    );
    assert_eq!(listed.next_cursor.as_deref(), Some(""));
    assert_eq!(listed.ttl_ms, Some(0));

    let mut builder = CatalogBuilder::new(Protocol::Modern);
    builder
        .append_page(listed, 1_000, &Limits::default())
        .expect("the page is acceptable");
    assert_eq!(builder.next_cursor.as_deref(), Some(""));
    let catalog = builder.finish().expect("one page makes a catalog");
    assert_eq!(catalog.expires_at_ms, 1_000);
    assert_eq!(catalog.cache_scope, CacheScope::Public);
}

#[test]
fn catalog_response_assembly_retains_its_cursor_after_parsed_page_cleanup() {
    let mut builder = CatalogBuilder::new(Protocol::Legacy);
    assert!(
            !builder
                .append_response(
                    r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"second","inputSchema":{"type":"object"}}],"nextCursor":"page two"}}"#,
                    100,
                    &Limits::default(),
                )
                .expect("the first page is acceptable")
        );
    assert_eq!(builder.next_cursor.as_deref(), Some("page two"));
    assert!(
        builder
            .append_response(
                r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"first","inputSchema":{"type":"object"}}]}}"#,
                110,
                &Limits::default(),
            )
            .expect("the second page is acceptable")
    );
    let catalog = builder.finish().expect("two pages make a catalog");
    assert_eq!(catalog.tools.len(), 2);
    assert_eq!(catalog.tools[0].name, "first");
    assert_eq!(catalog.tools[1].name, "second");
}

#[test]
fn pages_that_disagree_about_who_may_cache_them_do_not_make_a_catalog() {
    let first = page(
        r#"{"jsonrpc":"2.0","id":1,"result":{"ttlMs":100,"cacheScope":"private","tools":[]}}"#,
        Protocol::Modern,
    );
    let second = page(
        r#"{"jsonrpc":"2.0","id":2,"result":{"ttlMs":100,"cacheScope":"public","tools":[]}}"#,
        Protocol::Modern,
    );
    let mut builder = CatalogBuilder::new(Protocol::Modern);
    builder
        .append_page(first, 100, &Limits::default())
        .expect("the first page is acceptable");
    assert_eq!(
        builder.append_page(second, 101, &Limits::default()),
        Err(Error::InconsistentCacheScope)
    );
}

#[test]
fn repeated_cursors_and_duplicate_tools_are_refused_while_schema_references_are_retained() {
    let listed = page(
        r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[],"nextCursor":"repeat"}}"#,
        Protocol::Legacy,
    );
    let mut builder = CatalogBuilder::new(Protocol::Legacy);
    builder
        .append_page(listed, 100, &Limits::default())
        .expect("the first page is acceptable");
    let repeated = page(
        r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[],"nextCursor":"repeat"}}"#,
        Protocol::Legacy,
    );
    assert_eq!(
        builder.append_page(repeated, 101, &Limits::default()),
        Err(Error::DuplicateCursor)
    );
    let duplicates = page(
        r#"{"jsonrpc":"2.0","id":3,"result":{"tools":[{"name":"same","inputSchema":{"type":"object"}},{"name":"same","inputSchema":{"type":"object"}}]}}"#,
        Protocol::Legacy,
    );
    assert_eq!(
        builder.append_page(duplicates, 102, &Limits::default()),
        Err(Error::DuplicateTool)
    );
    let references = page(
        r#"{"jsonrpc":"2.0","id":4,"result":{"tools":[{"name":"remote","inputSchema":{"type":"object","properties":{"x":{"$ref":"https://example.com/x"}}}}]}}"#,
        Protocol::Legacy,
    );
    assert!(references.tools[0].input_schema_json.contains("https://example.com/x"));
}

#[test]
fn mcp_tool_call_results_preserve_content_types_errors_and_server_output() {
    let outcome = parse_call_outcome(
            r#"{"jsonrpc":"2.0","id":1,"result":{"resultType":"complete","content":[{"type":"text","text":"ok"},{"type":"image","data":"AA==","mimeType":"image/png"},{"type":"audio","data":"AA==","mimeType":"audio/wav"},{"type":"resource_link","uri":"file:///a","name":"a"},{"type":"resource","resource":{"uri":"file:///b","text":"body"}},{"type":"resource","resource":{"uri":"file:///c","blob":"AA=="}}],"structuredContent":[1,2],"isError":false}}"#,
            Protocol::Modern,
            Some(r#"{"type":"array","items":{"type":"integer"}}"#),
            64 * 1024,
            &Limits::default(),
        )
        .expect("the result is well-formed");
    let CallOutcome::Complete(complete) = outcome else {
        panic!("a result that carries content is complete");
    };
    assert!(!complete.is_error);
    assert!(complete.result_json.contains("resource_link"));

    let error_outcome = parse_call_outcome(
        r#"{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"No active project"}],"isError":true}}"#,
        Protocol::Legacy,
        Some(r#"{"type":"object","properties":{"result":{"type":"string"}},"required":["result"]}"#),
        64 * 1024,
        &Limits::default(),
    )
    .expect("a tool failure is still a result");
    let CallOutcome::Complete(error_complete) = error_outcome else {
        panic!("a tool failure is a complete result");
    };
    assert!(error_complete.is_error);
    assert!(error_complete.result_json.contains("No active project"));

    let different_output = parse_call_outcome(
        r#"{"jsonrpc":"2.0","id":3,"result":{"content":[],"structuredContent":"server result"}}"#,
        Protocol::Modern,
        Some(r#"{"type":"array"}"#),
        64 * 1024,
        &Limits::default(),
    )
    .expect("the server owns output semantics");
    let CallOutcome::Complete(different_complete) = different_output else {
        panic!("structured output is kept verbatim");
    };
    assert!(different_complete.result_json.contains("server result"));
}

#[test]
fn tool_argument_boundary_leaves_semantic_validation_to_the_server() {
    validate_arguments(r#"{"email":42,"optional_header":null}"#, &Limits::default()).expect("wire shape is enough");
    assert_eq!(validate_arguments("[]", &Limits::default()), Err(Error::InvalidJson));
    assert_eq!(validate_arguments("{", &Limits::default()), Err(Error::InvalidJson));
    assert_eq!(
        validate_arguments(
            "{}",
            &Limits {
                max_argument_bytes: 1,
                ..Limits::default()
            }
        ),
        Err(Error::InstanceLimitExceeded)
    );
}

#[test]
fn content_a_tool_may_not_send_is_refused_and_item_limits_hold() {
    for response in [
        r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text"}]}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"image","data":"A..A","mimeType":"image/png"}]}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"audio","data":"AA=="}]}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"resource_link","uri":"file:///a"}]}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"resource","resource":{"uri":"file:///a","text":"x","blob":"AA=="}}]}}"#,
    ] {
        assert_eq!(
            parse_call_outcome(response, Protocol::Modern, None, 64 * 1024, &Limits::default()),
            Err(Error::InvalidContent),
            "{response} is not content a tool may send"
        );
    }
    let one_item = Limits {
        max_content_items: 1,
        ..Limits::default()
    };
    assert_eq!(
        parse_call_outcome(
            r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]}}"#,
            Protocol::Modern,
            None,
            64 * 1024,
            &one_item,
        ),
        Err(Error::InvalidContent)
    );
}

#[test]
fn a_protocol_failure_a_tool_failure_and_a_question_are_three_different_answers() {
    let outcome = parse_call_outcome(
        r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"bad args","data":{"field":"x"}}}"#,
        Protocol::Modern,
        None,
        4096,
        &Limits::default(),
    )
    .expect("an error envelope is an outcome");
    let CallOutcome::ProtocolFailure(failure) = outcome else {
        panic!("an error envelope is a protocol failure");
    };
    assert_eq!(failure.code, -32602);
    assert_eq!(failure.message, "bad args");
    assert_eq!(failure.data_json.as_deref(), Some(r#"{"field":"x"}"#));

    let outcome = parse_call_outcome(
        r#"{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"try again"}],"isError":true}}"#,
        Protocol::Modern,
        None,
        4096,
        &Limits::default(),
    )
    .expect("a tool failure is still a result");
    let CallOutcome::Complete(complete) = outcome else {
        panic!("a tool failure is a complete result");
    };
    assert!(complete.is_error);

    let outcome = parse_call_outcome(
            r#"{"jsonrpc":"2.0","id":3,"result":{"resultType":"input_required","inputRequests":{"confirm":{"method":"elicitation/create","params":{"message":"Continue?","requestedSchema":{"type":"object","properties":{"confirmed":{"type":"boolean"}}}}}},"requestState":"opaque"}}"#,
            Protocol::Modern,
            None,
            4096,
            &Limits::default(),
        )
        .expect("a question is an outcome");
    let CallOutcome::InputRequired(input_required) = outcome else {
        panic!("an input_required result asks a question");
    };
    assert_eq!(input_required.request_state_json.as_deref(), Some(r#""opaque""#));
    assert_eq!(input_required.requests[0].key, "confirm");
    assert_eq!(input_required.requests[0].payload.method(), "elicitation/create");

    assert_eq!(
        parse_call_outcome(
            r#"{"jsonrpc":"2.0","id":4,"result":{"resultType":"input_required","inputRequests":{}}}"#,
            Protocol::Legacy,
            None,
            4096,
            &Limits::default(),
        ),
        Err(Error::UnsupportedResultType)
    );
}

#[test]
fn a_request_carries_its_pagination_cursor_after_the_modern_metadata() {
    assert_eq!(
        build_list_request(7, Protocol::Legacy, Some("next"), METADATA),
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/list","params":{"cursor":"next"}}"#
    );
    let modern = build_list_request(8, Protocol::Modern, Some("next"), METADATA);
    assert_eq!(
        modern,
        format!(r#"{{"jsonrpc":"2.0","id":8,"method":"tools/list","params":{{"_meta":{METADATA},"cursor":"next"}}}}"#)
    );
    assert_eq!(
        build_list_request(9, Protocol::Legacy, None, METADATA),
        r#"{"jsonrpc":"2.0","id":9,"method":"tools/list","params":{}}"#
    );
}

#[test]
fn a_listing_that_is_not_one_is_refused_rather_than_half_read() {
    for (response, expected) in [
        ("", Error::InvalidEnvelope),
        ("{}", Error::InvalidEnvelope),
        (
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-1,"message":"no"}}"#,
            Error::ProtocolFailure,
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"result":{"resultType":"complete","tools":[],"ttlMs":"bad"}}"#,
            Error::InvalidListResult,
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"result":{"resultType":"partial","tools":[]}}"#,
            Error::UnsupportedResultType,
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"","inputSchema":{"type":"object"}}]}}"#,
            Error::InvalidTool,
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"no_schema"}]}}"#,
            Error::InvalidTool,
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"array_root","inputSchema":{"type":"array"}}]}}"#,
            Error::InvalidSchema,
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[],"nextCursor":7}}"#,
            Error::InvalidListResult,
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[],"cacheScope":"shared"}}"#,
            Error::InvalidListResult,
        ),
    ] {
        assert_eq!(
            parse_list_page(response, Protocol::Modern, &Limits::default()),
            Err(expected),
            "{response} is not a listing this client will read"
        );
    }

    let no_room = Limits {
        max_tools: 0,
        ..Limits::default()
    };
    assert_eq!(
        parse_list_page(
            r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"one","inputSchema":{"type":"object"}}]}}"#,
            Protocol::Modern,
            &no_room,
        ),
        Err(Error::InvalidListResult)
    );

    let one_page = Limits {
        max_pages: 1,
        ..Limits::default()
    };
    let mut builder = CatalogBuilder::new(Protocol::Modern);
    builder
        .append_page(Page::default(), 0, &one_page)
        .expect("the first page fits");
    assert_eq!(
        builder.append_page(Page::default(), 0, &one_page),
        Err(Error::PaginationLimitExceeded)
    );
    assert_eq!(
        CatalogBuilder::new(Protocol::Modern).finish(),
        Err(Error::InvalidListResult)
    );
}
