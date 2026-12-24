use super::*;

fn prepare(query: &str) -> PreparedQuery {
    PreparedQuery::prepare(query).expect("valid query")
}

fn request<'query>(query: &'query PreparedQuery) -> Request<'query> {
    Request {
        query,
        kind: Kind::All,
        server: None,
        limit: DEFAULT_LIMIT,
        cursor: None,
        relevance_policy: RelevancePolicy::Compatible,
    }
}

#[test]
fn request_validation_rejects_invalid_source_and_cursor_states() {
    let query = prepare("monitor incidents");
    let empty = prepare("");

    request(&query).validate().expect("query alone is valid");
    Request {
        kind: Kind::Mcp,
        server: Some("datadog"),
        ..request(&empty)
    }
    .validate()
    .expect("server inventory is valid");
    assert_eq!(request(&empty).validate(), Err(ValidationError::QueryOrServerRequired));
    assert_eq!(
        Request {
            kind: Kind::Skill,
            server: Some("datadog"),
            ..request(&query)
        }
        .validate(),
        Err(ValidationError::ServerRequiresMcp)
    );
    assert_eq!(
        Request {
            limit: MAX_LIMIT + 1,
            ..request(&query)
        }
        .validate(),
        Err(ValidationError::InvalidLimit)
    );
    assert_eq!(
        Request {
            cursor: Some(""),
            ..request(&query)
        }
        .validate(),
        Err(ValidationError::InvalidCursor)
    );
    assert_eq!(
        Request {
            cursor: Some("c1:s:1:1:1"),
            ..request(&query)
        }
        .validate(),
        Err(ValidationError::CursorRequiresDomain)
    );
}

#[test]
fn corpus_relevance_prefers_identities_and_rejects_one_weak_generic_hit() {
    let query = prepare("datadog monitor incidents");
    let documents = [
        Document::new(
            ["prompt-master", ""],
            "skill:prompt-master",
            ["prompt-master", "", "", ""],
            &[],
            ["Write prompts for tools", "", ""],
        ),
        Document::new(
            ["mcp_datadog_list_monitors", "list_monitors"],
            "mcp:datadog:list_monitors",
            ["datadog", "list_monitors", "mcp_datadog_list_monitors", ""],
            &[],
            ["List Datadog monitors and incidents", "", ""],
        ),
        Document::new(
            ["mcp_other_list_tools", "list_tools"],
            "mcp:other:list_tools",
            ["other", "list_tools", "mcp_other_list_tools", ""],
            &[],
            ["Return tools from a server", "", ""],
        ),
    ];
    let page = retrieve(&request(&query), Domain::Mcp, &documents).expect("retrieval succeeds");

    assert_eq!(page.total_matches, 1);
    assert_eq!(page.matches.len(), 1);
    assert_eq!(page.matches[0].document_index, 1);
}

#[test]
fn relevance_rejects_isolated_generic_primary_and_short_secondary_evidence() {
    let documents = [
        Document::new(
            ["strategy-website", ""],
            "skill:strategy-website",
            ["strategy-website", "", "", ""],
            &[],
            [
                "Website content, conversion optimization, and call-to-action guidance. Triggers on landing-page requests.",
                "",
                "",
            ],
        ),
        Document::new(
            ["mcp_context7_query-docs", ""],
            "mcp:context7:query-docs",
            ["context7", "query-docs", "", ""],
            &[],
            ["Call this tool on every documentation request.", "", ""],
        ),
    ];
    for raw_query in [
        "query production monitoring alerts and open incidents datadog pagerduty grafana sentry status page",
        "incident management on-call alerts",
    ] {
        let query = prepare(raw_query);
        let page = retrieve(&request(&query), Domain::Skill, &documents).expect("retrieval succeeds");
        assert_eq!(page.total_matches, 0);
        assert!(page.matches.is_empty());
    }
}

#[test]
fn exact_server_identity_bypasses_the_two_hit_relevance_floor() {
    let query = prepare("datadog");
    let documents = [
        Document::new(
            ["mcp_context7_query-docs", ""],
            "mcp:context7:query-docs",
            ["context7", "query-docs", "", ""],
            &[],
            ["", "", ""],
        ),
        Document::new(
            ["mcp_datadog_list-monitors", ""],
            "mcp:datadog:list-monitors",
            ["datadog", "list-monitors", "", ""],
            &[],
            ["", "", ""],
        ),
    ];
    let page = retrieve(
        &Request {
            kind: Kind::Mcp,
            ..request(&query)
        },
        Domain::Mcp,
        &documents,
    )
    .expect("retrieval succeeds");

    assert_eq!(page.total_matches, 1);
    assert_eq!(page.matches.len(), 1);
    assert_eq!(page.matches[0].document_index, 1);
}

#[test]
fn rare_short_technical_terms_remain_secondary_evidence() {
    let query = prepare("aws deployment");
    let documents: Vec<Document> = (0..RARE_SHORT_TOKEN_CATALOG_DIVISOR)
        .map(|index| {
            Document::new(
                ["generic-helper", ""],
                if index == 0 {
                    "skill:cloud-helper"
                } else {
                    "skill:generic-helper"
                },
                [if index == 0 { "cloud-helper" } else { "generic-helper" }, "", "", ""],
                &[],
                [
                    if index == 0 {
                        "AWS deployment guidance"
                    } else {
                        "General workflow guidance"
                    },
                    "",
                    "",
                ],
            )
        })
        .collect();
    let page = retrieve(
        &Request {
            kind: Kind::Skill,
            ..request(&query)
        },
        Domain::Skill,
        &documents,
    )
    .expect("retrieval succeeds");

    assert_eq!(page.total_matches, 1);
    assert_eq!(page.matches.len(), 1);
    assert_eq!(page.matches[0].document_index, 0);
}

#[test]
fn intent_relevance_rejects_corpus_wide_procedural_description_terms() {
    let query = prepare("query list production monitors");
    let documents = [
        Document::new(
            ["mcp_context7_query-docs", ""],
            "mcp:context7:query-docs",
            ["context7", "query-docs", "", ""],
            &[],
            ["Query and list documentation", "", ""],
        ),
        Document::new(
            ["mcp_context7_resolve-library-id", ""],
            "mcp:context7:resolve-library-id",
            ["context7", "resolve-library-id", "", ""],
            &[],
            ["Query and list documentation", "", ""],
        ),
    ];
    let page = retrieve(
        &Request {
            kind: Kind::Mcp,
            relevance_policy: RelevancePolicy::Intent,
            ..request(&query)
        },
        Domain::Mcp,
        &documents,
    )
    .expect("retrieval succeeds");

    assert_eq!(page.total_matches, 0);
    assert!(page.matches.is_empty());
}

#[test]
fn inventory_cursor_partitions_twenty_eight_tools_without_gaps() {
    let query = prepare("");
    let documents: Vec<Document> = (0..28)
        .map(|index| {
            let name = format!("mcp_datadog_tool_{index:02}");
            Document {
                identities: [name.clone(), String::new()],
                stable_key: name.clone(),
                primary: ["datadog".to_owned(), name, String::new(), String::new()],
                primary_extra: Vec::new(),
                secondary: [String::new(), String::new(), String::new()],
            }
        })
        .collect();

    let mut seen = [false; 28];
    let mut cursor: Option<String> = None;
    let mut total_seen = 0_usize;
    loop {
        let page = retrieve(
            &Request {
                kind: Kind::Mcp,
                server: Some("datadog"),
                limit: 5,
                cursor: cursor.as_deref(),
                ..request(&query)
            },
            Domain::Mcp,
            &documents,
        )
        .expect("retrieval succeeds");
        for matched in &page.matches {
            assert!(!seen[matched.document_index]);
            seen[matched.document_index] = true;
            total_seen = total_seen.saturating_add(1);
        }
        cursor = page.cursor_after(page.matches.len()).expect("cursor is valid");
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(total_seen, 28);
    assert!(seen.iter().all(|seen| *seen));
}

#[test]
fn cursor_is_bound_to_request_and_catalog_fingerprint() {
    let query = prepare("monitor incidents");
    let changed_query = prepare("security signals");
    let documents = [
        Document::new(
            ["mcp_datadog_monitors", ""],
            "mcp:datadog:monitors",
            ["datadog", "monitors", "", ""],
            &[],
            ["Monitor incidents", "", ""],
        ),
        Document::new(
            ["mcp_datadog_incidents", ""],
            "mcp:datadog:incidents",
            ["datadog", "incidents", "", ""],
            &[],
            ["Monitor incidents", "", ""],
        ),
    ];
    let first = retrieve(
        &Request {
            kind: Kind::Mcp,
            server: Some("datadog"),
            limit: 1,
            ..request(&query)
        },
        Domain::Mcp,
        &documents,
    )
    .expect("retrieval succeeds");
    let cursor = first
        .cursor_after(first.matches.len())
        .expect("cursor is valid")
        .expect("more matches remain");

    assert_eq!(
        retrieve(
            &Request {
                kind: Kind::Mcp,
                server: Some("datadog"),
                limit: 1,
                cursor: Some(&cursor),
                ..request(&changed_query)
            },
            Domain::Mcp,
            &documents,
        ),
        Err(RetrieveError::InvalidCursor)
    );

    let mut changed_documents = documents.to_vec();
    changed_documents[1].secondary[0] = "Changed catalog".to_owned();
    assert_eq!(
        retrieve(
            &Request {
                kind: Kind::Mcp,
                server: Some("datadog"),
                limit: 1,
                cursor: Some(&cursor),
                ..request(&query)
            },
            Domain::Mcp,
            &changed_documents,
        ),
        Err(RetrieveError::StaleCursor)
    );
}

#[test]
fn large_catalog_retrieval_remains_bounded_to_the_requested_page() {
    let query = prepare("monitor incidents");
    let documents: Vec<Document> = (0..10_000)
        .map(|index| {
            Document::new(
                ["monitor", ""],
                if index % 2 == 0 { "monitor-even" } else { "monitor-odd" },
                ["datadog", "monitor", "", ""],
                &[],
                ["Read monitor incidents", "", ""],
            )
        })
        .collect();
    let page = retrieve(
        &Request {
            kind: Kind::Mcp,
            server: Some("datadog"),
            limit: MAX_LIMIT,
            ..request(&query)
        },
        Domain::Mcp,
        &documents,
    )
    .expect("retrieval succeeds");
    assert_eq!(page.total_matches, 10_000);
    assert_eq!(page.matches.len(), MAX_LIMIT);
    let cursor = page
        .cursor_after(page.matches.len())
        .expect("cursor is valid")
        .expect("more matches remain");
    assert!(cursor.len() <= MAX_CURSOR_BYTES);
}

#[test]
fn counting_a_term_resumes_past_the_match_rather_than_inside_it() {
    assert_eq!(term_frequency("a b a", "a"), 2);
    assert_eq!(term_frequency("aa aa", "aa"), 2);
    assert_eq!(term_frequency("call add with a and b", "a"), 1);
    assert_eq!(term_frequency("banana", "a"), 0);
}

#[test]
fn a_single_letter_query_token_searches_a_catalog_instead_of_spinning() {
    let query = prepare("add a b");
    let documents = [Document::new(
        ["add", "livecheck__add"],
        "livecheck__add",
        ["livecheck", "add", "livecheck__add", ""],
        &[],
        ["Add a and b", "", ""],
    )];

    let page = retrieve(&request(&query), Domain::Mcp, &documents).expect("retrieval succeeds");

    assert_eq!(page.total_matches, 1);
}
