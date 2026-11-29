use super::*;

const METADATA: &str = r#"{"io.modelcontextprotocol/related-task":{"taskId":"trogonai-test"}}"#;

fn depth_limits(max_json_depth: usize) -> Limits {
    Limits {
        common: common::Limits {
            max_json_depth,
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn a_catalog_owns_its_prompts_sorted_and_expires_with_its_shortest_page() {
    let mut builder = CatalogBuilder::new(Protocol::Modern);
    let first = parse_list_page(
            r#"{"jsonrpc":"2.0","id":1,"result":{"prompts":[{"name":"review","description":"Review code","arguments":[{"name":"focus","required":true}]}],"nextCursor":"next","ttlMs":100}}"#,
            Protocol::Modern,
            &Limits::default(),
        )
        .expect("a well-formed page is readable");
    assert_eq!(first.next_cursor.as_deref(), Some("next"));
    builder
        .append_page(first, 1000, &Limits::default())
        .expect("the first page always agrees with nothing");
    let second = parse_list_page(
        r#"{"jsonrpc":"2.0","id":2,"result":{"prompts":[{"name":"explain","arguments":[]}],"ttlMs":50}}"#,
        Protocol::Modern,
        &Limits::default(),
    )
    .expect("a page without a cursor is the last one");
    builder
        .append_page(second, 1010, &Limits::default())
        .expect("a page that names a new prompt agrees");
    let catalog = builder.finish().expect("two pages make a catalog");

    assert_eq!(catalog.prompts[0].name, "explain");
    assert_eq!(catalog.prompts[1].name, "review");
    assert_eq!(catalog.fetched_at_ms, 1000);
    assert_eq!(catalog.expires_at_ms, 1060);
    assert_eq!(catalog.cache_scope, CacheScope::Private);
    assert_eq!(catalog.find("review"), Some(&catalog.prompts[1]));
    assert_eq!(catalog.find("absent"), None);

    let review = catalog.find("review").expect("review was listed");
    assert_eq!(
        review.argument_named("focus").map(|argument| argument.required),
        Some(true),
    );
    assert_eq!(
        validate_arguments_json(review, "{}", &Limits::default()),
        Err(Error::InvalidArguments),
        "a required argument cannot be left out",
    );
}

#[test]
fn pages_that_disagree_with_each_other_do_not_make_a_catalog() {
    let page = |name: &str, cursor: &str, scope: &str| Page {
        prompts: vec![Prompt {
            name: name.to_owned(),
            ..Default::default()
        }],
        next_cursor: Some(cursor.to_owned()),
        cache: common::CacheHints {
            ttl_ms: None,
            scope: if scope == "public" {
                CacheScope::Public
            } else {
                CacheScope::Private
            },
        },
    };

    let mut repeated_prompt = CatalogBuilder::new(Protocol::Modern);
    repeated_prompt
        .append_page(page("review", "one", "private"), 0, &Limits::default())
        .expect("the first page agrees with nothing");
    assert_eq!(
        repeated_prompt.append_page(page("review", "two", "private"), 0, &Limits::default()),
        Err(Error::DuplicatePrompt),
    );

    let mut repeated_cursor = CatalogBuilder::new(Protocol::Modern);
    repeated_cursor
        .append_page(page("review", "one", "private"), 0, &Limits::default())
        .expect("the first page agrees with nothing");
    assert_eq!(
        repeated_cursor.append_page(page("explain", "one", "private"), 0, &Limits::default()),
        Err(Error::DuplicateCursor),
    );

    let mut changed_scope = CatalogBuilder::new(Protocol::Modern);
    changed_scope
        .append_page(page("review", "one", "private"), 0, &Limits::default())
        .expect("the first page agrees with nothing");
    assert_eq!(
        changed_scope.append_page(page("explain", "two", "public"), 0, &Limits::default()),
        Err(Error::InconsistentCacheScope),
    );

    let mut too_many_pages = CatalogBuilder::new(Protocol::Modern);
    let one_page = Limits {
        max_pages: 1,
        ..Default::default()
    };
    too_many_pages
        .append_page(page("review", "one", "private"), 0, &one_page)
        .expect("the first page fits");
    assert_eq!(
        too_many_pages.append_page(page("explain", "two", "private"), 0, &one_page),
        Err(Error::PaginationLimitExceeded),
    );

    let mut too_many_prompts = CatalogBuilder::new(Protocol::Modern);
    assert_eq!(
        too_many_prompts.append_page(
            page("review", "one", "private"),
            0,
            &Limits {
                max_prompts: 0,
                ..Default::default()
            },
        ),
        Err(Error::PromptLimitExceeded),
    );

    assert_eq!(
        CatalogBuilder::new(Protocol::Modern).finish(),
        Err(Error::InvalidListResult),
        "a catalog nobody listed is not an empty catalog",
    );
}

#[test]
fn a_listed_prompt_keeps_its_title_description_icons_and_metadata() {
    let page = parse_list_page(
            r#"{"jsonrpc":"2.0","id":1,"result":{"prompts":[{"name":"review","title":"Review","description":"Review code","arguments":[{"name":"focus","description":"Area","required":true}],"icons":[{"src":"data:image/png;base64,AA=="}],"_meta":{"version":1}}]}}"#,
            Protocol::Modern,
            &Limits::default(),
        )
        .expect("a fully populated prompt is readable");
    let prompt = &page.prompts[0];
    assert_eq!(prompt.title.as_deref(), Some("Review"));
    assert_eq!(prompt.description.as_deref(), Some("Review code"));
    assert_eq!(
        prompt.icons_json.as_deref(),
        Some(r#"[{"src":"data:image/png;base64,AA=="}]"#),
    );
    assert_eq!(prompt.metadata_json.as_deref(), Some(r#"{"version":1}"#));
    assert_eq!(prompt.arguments[0].description.as_deref(), Some("Area"));

    assert_eq!(
        parse_list_page(
            r#"{"jsonrpc":"2.0","id":1,"result":{"prompts":[{"name":"a","arguments":[{"name":"x"},{"name":"x"}]}]}}"#,
            Protocol::Modern,
            &Limits::default(),
        ),
        Err(Error::DuplicateArgument),
    );
    assert_eq!(
        parse_list_page(
            r#"{"jsonrpc":"2.0","id":1,"result":{"prompts":[{"title":"unnamed"}]}}"#,
            Protocol::Modern,
            &Limits::default(),
        ),
        Err(Error::InvalidPrompt),
    );
    assert_eq!(
        parse_list_page(
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
            Protocol::Modern,
            &Limits::default(),
        ),
        Err(Error::InvalidListResult),
    );
    assert_eq!(
        parse_list_page(
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-1,"message":"no"}}"#,
            Protocol::Modern,
            &Limits::default(),
        ),
        Err(Error::ProtocolFailure),
    );
}

#[test]
fn a_rendered_prompt_preserves_every_permitted_content_type() {
    let outcome = parse_get_outcome(
            r#"{"jsonrpc":"2.0","id":3,"result":{"description":"fixture","messages":[{"role":"user","content":{"type":"text","text":"hello"}},{"role":"assistant","content":{"type":"image","mimeType":"image/png","data":"aGVsbG8="}},{"role":"user","content":{"type":"audio","mimeType":"audio/wav","data":"aGVsbG8="}},{"role":"assistant","content":{"type":"resource_link","uri":"git://repo","name":"repo"}},{"role":"user","content":{"type":"resource","resource":{"uri":"memory://one","text":"body"}}}]}}"#,
            Protocol::Modern,
            &Limits::default(),
        )
        .expect("all five content shapes are permitted");
    let GetOutcome::Complete(result) = outcome else {
        panic!("a result with messages is a complete rendering");
    };
    assert_eq!(result.description.as_deref(), Some("fixture"));
    assert_eq!(result.messages.len(), 5);
    assert_eq!(result.messages[0].role, Role::User);
    assert_eq!(result.messages[1].role, Role::Assistant);
    assert_eq!(
        result
            .messages
            .iter()
            .map(|message| message.content_kind)
            .collect::<Vec<_>>(),
        vec![
            ContentKind::Text,
            ContentKind::Image,
            ContentKind::Audio,
            ContentKind::ResourceLink,
            ContentKind::Resource,
        ],
    );

    let tiny = Limits {
        common: common::Limits {
            max_total_content_bytes: 4,
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(
        parse_get_outcome(
            r#"{"jsonrpc":"2.0","id":4,"result":{"messages":[{"role":"user","content":{"type":"text","text":"hello"}}]}}"#,
            Protocol::Modern,
            &tiny,
        ),
        Err(Error::MessageLimitExceeded),
    );
}

#[test]
fn empty_text_and_zero_byte_media_are_content_a_server_may_send() {
    let outcome = parse_get_outcome(
            r#"{"jsonrpc":"2.0","id":1,"result":{"messages":[{"role":"user","content":{"type":"text","text":""}},{"role":"assistant","content":{"type":"image","mimeType":"image/png","data":""}},{"role":"user","content":{"type":"audio","mimeType":"audio/wav","data":""}}]}}"#,
            Protocol::Modern,
            &Limits::default(),
        )
        .expect("the schema permits all three");
    let GetOutcome::Complete(result) = outcome else {
        panic!("a result with messages is a complete rendering");
    };
    assert_eq!(result.messages.len(), 3);
    assert!(result.messages[0].content_json.contains(r#""text":"""#));
    assert!(result.messages[1].content_json.contains(r#""data":"""#));
}

#[test]
fn a_get_that_is_not_a_rendering_is_the_other_thing_it_says_it_is() {
    let outcome = parse_get_outcome(
        r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"unknown prompt","data":{"name":"absent"}}}"#,
        Protocol::Modern,
        &Limits::default(),
    )
    .expect("an error envelope is an outcome, not a parse failure");
    assert_eq!(
        outcome,
        GetOutcome::ProtocolFailure(ProtocolError {
            code: -32602,
            message: "unknown prompt".to_owned(),
            data_json: Some(r#"{"name":"absent"}"#.to_owned()),
        }),
    );

    let asked = r#"{"jsonrpc":"2.0","id":2,"result":{"resultType":"input_required","inputRequests":{"confirm":{"method":"elicitation/create","params":{"message":"Continue?","requestedSchema":{"type":"object","properties":{"confirmed":{"type":"boolean"}}}}}}}}"#;
    let outcome = parse_get_outcome(asked, Protocol::Modern, &Limits::default())
        .expect("a modern server may ask before it renders");
    let GetOutcome::InputRequired(required) = outcome else {
        panic!("an input_required result is a round trip");
    };
    assert_eq!(required.requests.len(), 1);
    assert_eq!(required.requests[0].key, "confirm");
    assert_eq!(
        parse_get_outcome(asked, Protocol::Legacy, &Limits::default()),
        Err(Error::UnsupportedResultType),
        "a legacy client has no way to answer",
    );
    assert_eq!(
        parse_get_outcome(
            r#"{"jsonrpc":"2.0","id":3,"result":{"resultType":"partial","messages":[]}}"#,
            Protocol::Modern,
            &Limits::default(),
        ),
        Err(Error::UnsupportedResultType),
    );
    assert_eq!(
        parse_get_outcome(
            r#"{"jsonrpc":"2.0","id":4,"result":{}}"#,
            Protocol::Modern,
            &Limits::default(),
        ),
        Err(Error::InvalidGetResult),
    );
    assert_eq!(
        parse_get_outcome(
            r#"{"jsonrpc":"2.0","id":5,"result":{"messages":[{"role":"narrator","content":{"type":"text","text":"x"}}]}}"#,
            Protocol::Modern,
            &Limits::default(),
        ),
        Err(Error::InvalidMessage),
    );
}

#[test]
fn the_shared_json_depth_boundary_holds_everywhere_a_prompt_carries_json() {
    let limits = depth_limits(6);
    for response in [
        r#"{"jsonrpc":"2.0","id":1,"result":{"prompts":[{"name":"below","_meta":{"value":1}}]}}"#,
        r#"{"jsonrpc":"2.0","id":2,"result":{"prompts":[{"name":"at","_meta":{"nested":{"value":1}}}]}}"#,
    ] {
        parse_list_page(response, Protocol::Modern, &limits).expect("metadata at or below the limit is readable");
    }
    assert_eq!(
        parse_list_page(
            r#"{"jsonrpc":"2.0","id":3,"result":{"prompts":[{"name":"above","_meta":{"nested":{"again":{"value":1}}}}]}}"#,
            Protocol::Modern,
            &limits,
        ),
        Err(Error::JsonDepthLimitExceeded),
    );

    let limits = depth_limits(7);
    for response in [
        r#"{"jsonrpc":"2.0","id":1,"result":{"messages":[{"role":"user","content":{"type":"text","text":"ok","_meta":{"value":1}}}]}}"#,
        r#"{"jsonrpc":"2.0","id":2,"result":{"messages":[{"role":"user","content":{"type":"text","text":"ok","_meta":{"nested":{"value":1}}}}]}}"#,
    ] {
        parse_get_outcome(response, Protocol::Modern, &limits).expect("content at or below the limit is readable");
    }
    assert_eq!(
        parse_get_outcome(
            r#"{"jsonrpc":"2.0","id":3,"result":{"messages":[{"role":"user","content":{"type":"text","text":"no","_meta":{"nested":{"again":{"value":1}}}}}]}}"#,
            Protocol::Modern,
            &limits,
        ),
        Err(Error::JsonDepthLimitExceeded),
    );

    let prompt = Prompt {
        name: "review".to_owned(),
        arguments: vec![Argument {
            name: "focus".to_owned(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let limits = depth_limits(1);
    validate_arguments_json(&prompt, "{}", &limits).expect("nothing nests at all");
    validate_arguments_json(&prompt, r#"{"focus":"security"}"#, &limits).expect("a string argument is one level deep");
    assert_eq!(
        validate_arguments_json(&prompt, r#"{"focus":{"nested":"no"}}"#, &limits),
        Err(Error::InvalidArguments),
    );
    assert_eq!(
        validate_arguments_json(&prompt, r#"{"unknown":"x"}"#, &Limits::default()),
        Err(Error::InvalidArguments),
        "an argument the prompt never declared is not an argument",
    );
    assert_eq!(
        validate_arguments_json(&prompt, r#"{"focus":7}"#, &Limits::default()),
        Err(Error::InvalidArguments),
    );
    assert_eq!(
        validate_arguments_json(&prompt, "[]", &Limits::default()),
        Err(Error::InvalidArguments),
    );
}

#[test]
fn opaque_round_trip_state_is_bounded_before_it_is_carried_back() {
    let limits = depth_limits(10);
    let response = |id: u64, state: &str| {
        format!(
            concat!(
                r#"{{"jsonrpc":"2.0","id":{},"result":{{"resultType":"input_required","#,
                r#""inputRequests":{{"confirm":{{"method":"elicitation/create","params":{{"#,
                r#""message":"Continue?","requestedSchema":{{"type":"object","#,
                r#""properties":{{"confirmed":{{"type":"boolean"}}}}}}}}}}}},"#,
                r#""requestState":{}}}}}"#,
            ),
            id, state,
        )
    };
    for (id, state) in [
        (1, r#"{"a":{"b":{"c":{"d":{"e":{"f":{"g":1}}}}}}}"#),
        (2, r#"{"a":{"b":{"c":{"d":{"e":{"f":{"g":{"h":1}}}}}}}}"#),
    ] {
        parse_get_outcome(&response(id, state), Protocol::Modern, &limits)
            .expect("state at or below the limit is carried back");
    }
    assert_eq!(
        parse_get_outcome(
            &response(3, r#"{"a":{"b":{"c":{"d":{"e":{"f":{"g":{"h":{"i":1}}}}}}}}}"#),
            Protocol::Modern,
            &limits,
        ),
        Err(Error::JsonDepthLimitExceeded),
    );
}

#[test]
fn a_request_says_exactly_what_it_asks_for_and_nothing_more() {
    assert_eq!(
        build_list_request(1, Protocol::Modern, Some("next"), METADATA),
        concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"prompts/list","params":{"#,
            r#""_meta":{"io.modelcontextprotocol/related-task":{"taskId":"trogonai-test"}},"#,
            r#""cursor":"next"}}"#,
        ),
    );
    assert_eq!(
        build_list_request(2, Protocol::Legacy, None, METADATA),
        r#"{"jsonrpc":"2.0","id":2,"method":"prompts/list","params":{}}"#,
    );
    assert_eq!(
        build_list_request(3, Protocol::Legacy, Some("next"), METADATA),
        r#"{"jsonrpc":"2.0","id":3,"method":"prompts/list","params":{"cursor":"next"}}"#,
    );

    let request = build_get_request(
        4,
        Protocol::Modern,
        "review",
        r#"{"focus":"security"}"#,
        METADATA,
        Some(r#"{"choice":"continue"}"#),
        Some(r#"{"opaque":true}"#),
    )
    .expect("a continued round trip is a request");
    assert_eq!(
        request,
        concat!(
            r#"{"jsonrpc":"2.0","id":4,"method":"prompts/get","params":{"#,
            r#""_meta":{"io.modelcontextprotocol/related-task":{"taskId":"trogonai-test"}},"#,
            r#""name":"review","arguments":{"focus":"security"},"#,
            r#""inputResponses":{"choice":"continue"},"requestState":{"opaque":true}}}"#,
        ),
    );

    let without_responses = build_get_request(
        5,
        Protocol::Legacy,
        "review",
        "{}",
        METADATA,
        None,
        Some(r#"{"opaque":true}"#),
    )
    .expect("state without answers is state nobody asked for");
    assert_eq!(
        without_responses,
        r#"{"jsonrpc":"2.0","id":5,"method":"prompts/get","params":{"name":"review","arguments":{}}}"#,
    );

    assert_eq!(
        build_get_request(6, Protocol::Modern, "review", "not json", METADATA, None, None),
        Err(Error::InvalidArguments),
    );
    assert_eq!(
        build_get_request(7, Protocol::Modern, "review", "{}", METADATA, Some("not json"), None,),
        Err(Error::InvalidInputResponses),
    );
}
