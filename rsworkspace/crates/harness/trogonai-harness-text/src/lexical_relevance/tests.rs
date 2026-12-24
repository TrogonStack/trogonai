use super::*;

#[test]
fn prepared_queries_accept_long_requests_within_the_byte_bound() {
    let query = "workflow ".repeat(100);
    let prepared = PreparedQuery::prepare(&query).expect("within bound");
    assert_eq!(prepared.raw(), query);
    assert_eq!(prepared.tokens().count(), 1);
}

#[test]
fn prepared_queries_enforce_bounds_and_deduplicate_case_insensitively() {
    let prepared = PreparedQuery::prepare("GitHub github GITHUB issue").expect("valid");
    let tokens: Vec<_> = prepared.tokens().collect();
    assert_eq!(tokens.len(), 2);
    assert_eq!(tokens[0], "GitHub");
    assert_eq!(tokens[1], "issue");

    assert!(PreparedQuery::prepare(&"a".repeat(MAX_QUERY_BYTES)).is_ok());
    assert_eq!(
        PreparedQuery::prepare(&"a".repeat(MAX_QUERY_BYTES + 1)),
        Err(PrepareError::QueryTooLong)
    );

    let max_tokens = "a ".repeat(MAX_QUERY_TOKENS);
    assert!(PreparedQuery::prepare(&max_tokens).is_ok());
    assert_eq!(
        PreparedQuery::prepare(&(max_tokens.clone() + "a")),
        Err(PrepareError::QueryTooLong)
    );
}

#[test]
fn scores_preserve_exact_punctuation_identities_and_fuzzy_partial_matches() {
    let identities = ["read/file"];
    let strong = ["read/file"];
    let weak = ["Read a file from the workspace"];

    let exact_query = PreparedQuery::prepare("please use read/file now").expect("valid");
    let exact = score(&exact_query, &identities, &strong, &weak).expect("matched");
    assert!(exact.exact_identity);

    let separated_query = PreparedQuery::prepare("please use read file now").expect("valid");
    let separated = score(&separated_query, &identities, &strong, &weak).expect("matched");
    assert!(!separated.exact_identity);

    let partial_query = PreparedQuery::prepare("please use read/files now").expect("valid");
    let partial = score(&partial_query, &identities, &strong, &weak).expect("matched");
    assert!(!partial.exact_identity);
    assert!(partial.strong_hits > 0);
}

#[test]
fn scores_count_distinct_strong_and_weak_hits_with_stable_ordering() {
    let no_identities: [&str; 0] = [];
    let strong = ["brave web search"];
    let weak = ["Find current public information"];

    let query = PreparedQuery::prepare("web public public unrelated").expect("valid");
    let relevance = score(&query, &no_identities, &strong, &weak).expect("matched");
    assert_eq!(relevance.strong_hits, 1);
    assert_eq!(relevance.weak_hits, 1);

    let empty_query = PreparedQuery::prepare("").expect("valid");
    assert_eq!(
        score(&empty_query, &no_identities, &strong, &weak),
        Some(Score::default())
    );

    let irrelevant_query = PreparedQuery::prepare("calendar").expect("valid");
    assert!(score(&irrelevant_query, &no_identities, &strong, &weak).is_none());

    assert_eq!(
        order(
            Score {
                exact_identity: true,
                ..Score::default()
            },
            Score {
                strong_hits: 64,
                ..Score::default()
            }
        ),
        std::cmp::Ordering::Greater
    );
    assert_eq!(
        order(
            Score {
                strong_hits: 1,
                ..Score::default()
            },
            Score {
                weak_hits: 64,
                ..Score::default()
            }
        ),
        std::cmp::Ordering::Less
    );
    assert_eq!(order(relevance, relevance), std::cmp::Ordering::Equal);

    let large = Score {
        strong_hits: 65_536,
        ..Score::default()
    };
    assert_eq!(
        order(
            large,
            Score {
                strong_hits: 65_535,
                ..Score::default()
            }
        ),
        std::cmp::Ordering::Greater
    );
}

#[test]
fn strong_fields_require_complete_normalized_query_tokens() {
    let query = PreparedQuery::prepare("send an email").expect("valid");
    let no_identities: [&str; 0] = [];
    let analysis_names = ["analysis-tools"];
    let analysis_descriptions = ["Analyze local source code"];
    let mail_names = ["mail-helper"];
    let mail_descriptions = ["Send email messages to recipients"];

    let analysis = score(&query, &no_identities, &analysis_names, &analysis_descriptions).expect("matched");
    let mail = score(&query, &no_identities, &mail_names, &mail_descriptions).expect("matched");

    assert_eq!(analysis.strong_hits, 0);
    assert_eq!(analysis.weak_hits, 1);
    assert_eq!(mail.weak_hits, 2);
    assert_eq!(order(mail, analysis), std::cmp::Ordering::Greater);

    let ui_query = PreparedQuery::prepare("ui").expect("valid");
    let ui_names = ["terminal-ui-review"];
    assert_eq!(
        score(&ui_query, &no_identities, &ui_names, &[])
            .expect("matched")
            .strong_hits,
        1
    );
}

#[test]
fn matched_query_coverage_precedes_strong_field_tie_breaking() {
    let query = PreparedQuery::prepare("send email").expect("valid");
    let no_identities: [&str; 0] = [];
    let one_name_match = score(&query, &no_identities, &["send-tool"], &[]).expect("matched");
    let two_description_matches = score(
        &query,
        &no_identities,
        &["mail-helper"],
        &["Send email messages to recipients"],
    )
    .expect("matched");

    assert_eq!(one_name_match.strong_hits, 1);
    assert_eq!(two_description_matches.weak_hits, 2);
    assert_eq!(
        order(two_description_matches, one_name_match),
        std::cmp::Ordering::Greater
    );

    let equal_coverage_strong = Score {
        exact_identity: false,
        strong_hits: 1,
        weak_hits: 1,
    };
    let equal_coverage_weak = Score {
        exact_identity: false,
        weak_hits: 2,
        ..Score::default()
    };
    assert_eq!(
        order(equal_coverage_strong, equal_coverage_weak),
        std::cmp::Ordering::Greater
    );
}
