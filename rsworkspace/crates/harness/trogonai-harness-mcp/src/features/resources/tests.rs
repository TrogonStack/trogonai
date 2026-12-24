use super::*;

const METADATA: &str = r#"{"io.modelcontextprotocol/related-task":{"taskId":"trogonai-test"}}"#;

fn depth_limits(max_json_depth: usize) -> Limits {
    Limits {
        common: common::Limits {
            max_json_depth,
            ..common::Limits::default()
        },
        ..Limits::default()
    }
}

#[test]
fn pages_become_one_catalog_sorted_and_expiring_with_its_shortest_page() {
    let mut builder = ResourceCatalogBuilder::new(Protocol::Modern);
    let first = parse_resource_page(
        r#"{"jsonrpc":"2.0","id":1,"result":{"resources":[{"uri":"git://b","name":"B"}],"nextCursor":"","ttlMs":100}}"#,
        Protocol::Modern,
        &Limits::default(),
    )
    .expect("the first page is well-formed");
    builder
        .append_page(first, 1000, &Limits::default())
        .expect("the first page is acceptable");
    let second = parse_resource_page(
            r#"{"jsonrpc":"2.0","id":2,"result":{"resources":[{"uri":"custom://a","name":"A","annotations":{"audience":["user"]},"_meta":{"x":1}}],"ttlMs":50}}"#,
            Protocol::Modern,
            &Limits::default(),
        )
        .expect("the second page is well-formed");
    builder
        .append_page(second, 1010, &Limits::default())
        .expect("the second page is acceptable");
    let catalog = builder.finish().expect("two pages make a catalog");

    assert_eq!(catalog.items[0].uri, "custom://a");
    assert_eq!(catalog.items[1].uri, "git://b");
    assert!(catalog.contains_uri("git://b"));
    assert!(!catalog.contains_uri("git://absent"));
    assert_eq!(catalog.fetched_at_ms, 1000);
    assert_eq!(catalog.expires_at_ms, 1060);

    let mut templates_builder = TemplateCatalogBuilder::new(Protocol::Modern);
    let templates = parse_template_page(
            r#"{"jsonrpc":"2.0","id":3,"result":{"resourceTemplates":[{"uriTemplate":"db:///{table}/{id}","name":"row"}]}}"#,
            Protocol::Modern,
            &Limits::default(),
        )
        .expect("the template page is well-formed");
    templates_builder
        .append_page(templates, 2000, &Limits::default())
        .expect("the template page is acceptable");
    let template_catalog = templates_builder.finish().expect("one page makes a catalog");
    assert!(template_may_resolve(
        &template_catalog.items[0].uri_template,
        "db:///users/7"
    ));
}

#[test]
fn pages_that_disagree_with_each_other_do_not_make_a_catalog() {
    let page = |uri: &str, cursor: Option<&str>| ResourcePage {
        items: vec![Descriptor {
            uri: uri.to_owned(),
            name: "one".to_owned(),
            ..Descriptor::default()
        }],
        next_cursor: cursor.map(str::to_owned),
        cache: common::CacheHints::default(),
    };

    let mut duplicate = ResourceCatalogBuilder::new(Protocol::Modern);
    duplicate
        .append_page(page("memory://one", None), 0, &Limits::default())
        .expect("the first page is acceptable");
    assert_eq!(
        duplicate.append_page(page("memory://one", None), 0, &Limits::default()),
        Err(Error::DuplicateResource)
    );

    let mut cursors = ResourceCatalogBuilder::new(Protocol::Modern);
    cursors
        .append_page(page("memory://one", Some("next")), 0, &Limits::default())
        .expect("the first page is acceptable");
    assert_eq!(
        cursors.append_page(page("memory://two", Some("next")), 0, &Limits::default()),
        Err(Error::DuplicateCursor)
    );

    let mut scopes = ResourceCatalogBuilder::new(Protocol::Modern);
    scopes
        .append_page(page("memory://one", None), 0, &Limits::default())
        .expect("the first page is acceptable");
    let private = ResourcePage {
        cache: common::CacheHints {
            scope: CacheScope::Public,
            ..common::CacheHints::default()
        },
        ..page("memory://two", None)
    };
    assert_eq!(
        scopes.append_page(private, 0, &Limits::default()),
        Err(Error::InconsistentCacheScope)
    );

    let one_page = Limits {
        max_pages: 1,
        ..Limits::default()
    };
    let mut paginated = ResourceCatalogBuilder::new(Protocol::Modern);
    paginated
        .append_page(page("memory://one", None), 0, &one_page)
        .expect("the first page fits");
    assert_eq!(
        paginated.append_page(page("memory://two", None), 0, &one_page),
        Err(Error::PaginationLimitExceeded)
    );

    let no_room = Limits {
        max_resources: 0,
        ..Limits::default()
    };
    let mut full = ResourceCatalogBuilder::new(Protocol::Modern);
    assert_eq!(
        full.append_page(page("memory://one", None), 0, &no_room),
        Err(Error::ResourceLimitExceeded)
    );

    assert_eq!(
        ResourceCatalogBuilder::new(Protocol::Modern).finish(),
        Err(Error::InvalidListResult)
    );
    assert_eq!(
        TemplateCatalogBuilder::new(Protocol::Modern).finish(),
        Err(Error::InvalidListResult)
    );
}

#[test]
fn a_listed_resource_keeps_everything_the_server_said_about_it() {
    let page = parse_resource_page(
            r#"{"jsonrpc":"2.0","id":1,"result":{"resources":[{"uri":"custom://one","name":"one","title":"One","description":"fixture","mimeType":"text/plain","size":12,"icons":[{"src":"data:image/png;base64,AA=="}],"annotations":{"audience":["assistant"]},"_meta":{"version":1}}],"nextCursor":"more"}}"#,
            Protocol::Modern,
            &Limits::default(),
        )
        .expect("the page is well-formed");

    let resource = &page.items[0];
    assert_eq!(resource.title.as_deref(), Some("One"));
    assert_eq!(resource.description.as_deref(), Some("fixture"));
    assert_eq!(resource.mime_type.as_deref(), Some("text/plain"));
    assert_eq!(resource.size, Some(12));
    assert!(resource.icons_json.is_some());
    assert_eq!(
        resource.annotations_json.as_deref(),
        Some(r#"{"audience":["assistant"]}"#)
    );
    assert_eq!(resource.metadata_json.as_deref(), Some(r#"{"version":1}"#));
    assert_eq!(page.next_cursor.as_deref(), Some("more"));

    assert_eq!(
        parse_resource_page(
            r#"{"jsonrpc":"2.0","id":1,"result":{"resources":[{"name":"nameless"}]}}"#,
            Protocol::Modern,
            &Limits::default(),
        ),
        Err(Error::InvalidResource)
    );
    assert_eq!(
        parse_resource_page(
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
            Protocol::Modern,
            &Limits::default(),
        ),
        Err(Error::InvalidListResult)
    );
    assert_eq!(
        parse_resource_page(
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"nope"}}"#,
            Protocol::Modern,
            &Limits::default(),
        ),
        Err(Error::ProtocolFailure)
    );
}

#[test]
fn templates_match_supported_expansions_conservatively() {
    assert!(template_may_resolve(
        "db:///{table}/records/{id}",
        "db:///users/records/7"
    ));
    assert!(!template_may_resolve("db:///{table}/records/{id}", "db:///anything"));
    assert!(!template_may_resolve(
        "db:///{table}/records/{id}",
        "db:///users/record/7"
    ));

    assert!(template_may_resolve(
        "https://example.test/{+path}",
        "https://example.test/a/b?view=full"
    ));
    assert!(!template_may_resolve(
        "https://example.test/{path}",
        "https://example.test/a/b"
    ));
    assert!(template_may_resolve(
        "https://example.test/{path}",
        "https://example.test/a%2Fb"
    ));
    assert!(!template_may_resolve(
        "https://example.test/{path}",
        "https://example.test/a%2Gb"
    ));

    assert!(template_may_resolve(
        "https://example.test/items{/id}",
        "https://example.test/items/42"
    ));
    assert!(template_may_resolve(
        "https://example.test/search{?query}",
        "https://example.test/search?query=zig"
    ));
    assert!(!template_may_resolve(
        "https://example.test/search{?query}",
        "https://example.test/search?other=zig"
    ));
}

#[test]
fn long_expansions_are_matched_up_to_the_shared_uri_bound() {
    let prefix = "memory://";
    let boundary_len = common::Limits::default().max_uri_bytes;

    let mut medium = String::from(prefix);
    medium.push_str(&"a".repeat(2 * 1024 - prefix.len()));
    assert!(template_may_resolve("memory://{value}", &medium));

    let mut boundary = String::from(prefix);
    boundary.push_str(&"b".repeat(boundary_len - prefix.len()));
    assert!(template_may_resolve("memory://{value}", &boundary));

    let mut oversized = String::from(prefix);
    oversized.push_str(&"c".repeat(boundary_len + 1 - prefix.len()));
    assert!(!template_may_resolve("memory://{value}", &oversized));
}

#[test]
fn a_literal_between_two_expansions_anchors_the_match() {
    let prefix = "memory://";
    let marker = "/records/";
    let left = "a".repeat(16 * 1024);
    let right = "b".repeat(16 * 1024);
    let uri = format!("{prefix}{left}{marker}{right}");
    assert!(template_may_resolve("memory://{collection}/records/{id}", &uri));

    let mut broken = uri.into_bytes();
    let marker_end = prefix.len() + left.len() + marker.len();
    broken[marker_end - 1] = b'x';
    let broken = String::from_utf8(broken).expect("only ASCII was written");
    assert!(!template_may_resolve("memory://{collection}/records/{id}", &broken));
}

#[test]
fn a_repeated_prefix_is_charged_for_every_comparison_it_costs() {
    let literal_len = 32 * 1024;
    let mut template = String::from("memory://{value}");
    template.push_str(&"a".repeat(literal_len - 1));
    template.push('b');

    let uri_prefix = "memory://";
    let mut uri = String::from(uri_prefix);
    uri.push_str(&"a".repeat(common::Limits::default().max_uri_bytes - uri_prefix.len()));

    let mut budget = TemplateMatchBudget::new(DEFAULT_TEMPLATE_MATCH_STEPS);
    assert_eq!(
        match_template_with_budget(&template, &uri, &mut budget),
        TemplateMatchResult::WorkLimitExceeded
    );
    assert_eq!(budget.remaining, 0);
}

#[test]
fn one_budget_is_shared_across_every_candidate_in_a_catalog() {
    let literal_len = 1024;
    let mut template = String::from("memory://{value}");
    template.push_str(&"a".repeat(literal_len - 1));
    template.push('b');

    let uri_prefix = "memory://";
    let mut uri = String::from(uri_prefix);
    uri.push_str(&"a".repeat(1800));

    let mut budget = TemplateMatchBudget::new(DEFAULT_TEMPLATE_MATCH_STEPS);
    assert_eq!(
        match_template_with_budget(&template, &uri, &mut budget),
        TemplateMatchResult::NoMatch
    );
    assert!(budget.remaining > 0);
    assert_eq!(
        match_template_with_budget(&template, &uri, &mut budget),
        TemplateMatchResult::WorkLimitExceeded
    );
}

#[test]
fn syntax_this_client_cannot_match_is_refused_rather_than_guessed_at() {
    let adjacent_uri = format!("memory://{}/42", "a".repeat(2048));
    assert!(!template_may_resolve("memory://{prefix}{/id}", &adjacent_uri));

    let malformed = format!("memory://{}%GG", "a".repeat(2048));
    assert!(!template_may_resolve("memory://{value}", &malformed));
    assert!(!template_may_resolve("memory://{first,second}", "memory://one,two"));
    assert!(!template_may_resolve("memory://{value*}", "memory://one"));

    for uri_template in [
        "db:///{table",
        "db:///table}",
        "db:///{table,id}",
        "db:///{table*}",
        "db:///{table:3}",
        "db:///{table}{/id}",
        "db:///%GG/{table}",
    ] {
        let quoted = serde_json::to_string(uri_template).expect("a string serializes");
        let response = format!(
            r#"{{"jsonrpc":"2.0","id":1,"result":{{"resourceTemplates":[{{"uriTemplate":{quoted},"name":"row"}}]}}}}"#
        );
        assert_eq!(
            parse_template_page(&response, Protocol::Modern, &Limits::default()),
            Err(Error::InvalidTemplate),
            "{uri_template} is not a template this client can match"
        );
        assert!(!template_may_resolve(uri_template, "db:///users"));
    }
}

#[test]
fn the_shared_json_depth_boundary_holds_for_listings_and_reads() {
    let limits = depth_limits(6);

    parse_resource_page(
            r#"{"jsonrpc":"2.0","id":1,"result":{"resources":[{"uri":"memory://below","name":"below","_meta":{"value":1}}]}}"#,
            Protocol::Modern,
            &limits,
        )
        .expect("shallower metadata is read");
    parse_resource_page(
            r#"{"jsonrpc":"2.0","id":2,"result":{"resources":[{"uri":"memory://at","name":"at","_meta":{"nested":{"value":1}}}]}}"#,
            Protocol::Modern,
            &limits,
        )
        .expect("metadata at the boundary is read");
    assert_eq!(
        parse_resource_page(
            r#"{"jsonrpc":"2.0","id":3,"result":{"resources":[{"uri":"memory://above","name":"above","_meta":{"nested":{"again":{"value":1}}}}]}}"#,
            Protocol::Modern,
            &limits,
        ),
        Err(Error::JsonDepthLimitExceeded)
    );

    parse_read_outcome(
        r#"{"jsonrpc":"2.0","id":1,"result":{"contents":[{"uri":"memory://below","text":"ok","_meta":{"value":1}}]}}"#,
        Protocol::Modern,
        &limits,
    )
    .expect("shallower content metadata is read");
    parse_read_outcome(
            r#"{"jsonrpc":"2.0","id":2,"result":{"contents":[{"uri":"memory://at","text":"ok","_meta":{"nested":{"value":1}}}]}}"#,
            Protocol::Modern,
            &limits,
        )
        .expect("content metadata at the boundary is read");
    assert_eq!(
        parse_read_outcome(
            r#"{"jsonrpc":"2.0","id":3,"result":{"contents":[{"uri":"memory://above","text":"no","_meta":{"nested":{"again":{"value":1}}}}]}}"#,
            Protocol::Modern,
            &limits,
        ),
        Err(Error::JsonDepthLimitExceeded)
    );
}

#[test]
fn a_read_preserves_every_text_and_blob_it_handed_over() {
    let outcome = parse_read_outcome(
            r#"{"jsonrpc":"2.0","id":4,"result":{"contents":[{"uri":"git://one","mimeType":"text/plain","text":"hello"},{"uri":"memory://two","blob":"aGVsbG8="}],"ttlMs":100}}"#,
            Protocol::Modern,
            &Limits::default(),
        )
        .expect("the read is well-formed");
    let ReadOutcome::Complete(result) = outcome else {
        panic!("a read that carries contents is complete");
    };
    assert_eq!(result.contents.len(), 2);
    assert_eq!(result.contents[0].uri, "git://one");
    assert_eq!(result.contents[0].data, ResourceData::Text("hello".to_owned()));
    assert_eq!(result.contents[1].data, ResourceData::Blob("aGVsbG8=".to_owned()));
    assert_eq!(result.cache.ttl_ms, Some(100));

    let tiny = Limits {
        common: common::Limits {
            max_total_content_bytes: 4,
            ..common::Limits::default()
        },
        ..Limits::default()
    };
    assert_eq!(
        parse_read_outcome(
            r#"{"jsonrpc":"2.0","id":5,"result":{"contents":[{"uri":"git://one","text":"hello"}]}}"#,
            Protocol::Modern,
            &tiny,
        ),
        Err(Error::ContentLimitExceeded)
    );
}

#[test]
fn a_read_that_is_not_a_handover_is_the_other_thing_it_says_it_is() {
    let outcome = parse_read_outcome(
        r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32002,"message":"gone"}}"#,
        Protocol::Modern,
        &Limits::default(),
    )
    .expect("an error envelope is an outcome");
    let ReadOutcome::ProtocolFailure(failure) = outcome else {
        panic!("an error envelope is a protocol failure");
    };
    assert_eq!(failure.code, -32002);
    assert_eq!(failure.message, "gone");

    assert_eq!(
        parse_read_outcome(
            r#"{"jsonrpc":"2.0","id":2,"result":{"resultType":"input_required","inputRequests":[]}}"#,
            Protocol::Legacy,
            &Limits::default(),
        ),
        Err(Error::UnsupportedResultType)
    );
    assert_eq!(
        parse_read_outcome(
            r#"{"jsonrpc":"2.0","id":3,"result":{"resultType":"invented"}}"#,
            Protocol::Modern,
            &Limits::default(),
        ),
        Err(Error::UnsupportedResultType)
    );
    assert_eq!(
        parse_read_outcome(
            r#"{"jsonrpc":"2.0","id":4,"result":{}}"#,
            Protocol::Modern,
            &Limits::default(),
        ),
        Err(Error::InvalidReadResult)
    );
}

#[test]
fn cache_eligibility_is_derived_from_what_the_request_carried() {
    let response = r#"{"jsonrpc":"2.0","id":1,"result":{"contents":[{"uri":"memory://one","text":"input-dependent"}],"ttlMs":60000}}"#;

    let ordinary = parse_read_outcome_for_request(
        response,
        Protocol::Modern,
        &Limits::default(),
        ReadRequestProvenance::default(),
    )
    .expect("the read is well-formed");
    let ReadOutcome::Complete(ordinary) = ordinary else {
        panic!("a read that carries contents is complete");
    };
    assert!(ordinary.cache_eligible);

    let continued = parse_read_outcome_for_request(
        response,
        Protocol::Modern,
        &Limits::default(),
        ReadRequestProvenance {
            input_responses_present: true,
            request_state_present: true,
        },
    )
    .expect("the read is well-formed");
    let ReadOutcome::Complete(continued) = continued else {
        panic!("a read that carries contents is complete");
    };
    assert!(!continued.cache_eligible);
}

#[test]
fn a_request_preserves_arbitrary_uris_and_exact_continuation_state() {
    let request = build_read_request(
        7,
        Protocol::Modern,
        "git+ssh://host/repo?ref=main#README",
        METADATA,
        Some(r#"{"answer":"yes"}"#),
        Some(r#"{"opaque":1}"#),
    )
    .expect("well-formed continuation state is carried back");
    assert!(request.contains("git+ssh://host/repo?ref=main#README"));
    assert!(request.contains(r#""requestState":{"opaque":1}"#));
    assert!(request.contains(r#""_meta":"#));

    assert_eq!(
        build_read_request(8, Protocol::Modern, "memory://one", METADATA, Some("{not json"), None,),
        Err(Error::InvalidInputResponses)
    );

    let listed = build_list_request(9, Protocol::Modern, Some("cursor"), METADATA);
    assert!(listed.contains(r#""method":"resources/list""#));
    assert!(listed.contains(r#""cursor":"cursor""#));

    let templates = build_templates_list_request(10, Protocol::Legacy, None, METADATA);
    assert_eq!(
        templates,
        r#"{"jsonrpc":"2.0","id":10,"method":"resources/templates/list","params":{}}"#
    );

    let parsed: Value = serde_json::from_str(&request).expect("the request is JSON");
    assert_eq!(parsed["params"]["uri"], "git+ssh://host/repo?ref=main#README");
}

#[test]
fn stale_copies_answer_only_for_a_transport_that_dropped() {
    assert!(stale_fallback_eligible("ConnectionResetByPeer"));
    assert!(stale_fallback_eligible("McpConnectionClosed"));
    assert!(stale_fallback_eligible("EndOfStream"));
    for name in [
        "McpRequestTimedOut",
        "Cancelled",
        "McpInputRequired",
        "McpInputRequiredLimitExceeded",
        "InvalidInputRequired",
        "InvalidInputResponses",
        "OutOfMemory",
        "McpAuthenticationRequired",
        "McpAuthenticationUpdated",
        "McpRefreshRejected",
        "McpResourceNotFound",
        "McpResourceCatalogUnavailable",
        "McpFeatureCatalogChanged",
        "McpGenerationExhausted",
    ] {
        assert!(
            !stale_fallback_eligible(name),
            "{name} is not a transport that merely dropped"
        );
    }
}
