use super::*;

#[test]
fn a_refusal_that_says_where_its_metadata_lives_is_read() {
    let challenge =
        parse_challenge("Bearer resource_metadata=\"https://mcp.example/.well-known/oauth-protected-resource\"")
            .expect("a well-formed challenge");
    assert_eq!(
        challenge.resource_metadata.as_deref(),
        Some("https://mcp.example/.well-known/oauth-protected-resource")
    );
    assert_eq!(challenge.scope, None);
    assert!(!challenge.insufficient_scope);
}

#[test]
fn a_refusal_about_scope_says_so_and_says_which_scope() {
    let challenge =
        parse_challenge("Bearer error=\"insufficient_scope\", scope=\"read write\"").expect("a well-formed challenge");
    assert!(challenge.insufficient_scope);
    assert_eq!(challenge.scope.as_deref(), Some("read write"));
}

#[test]
fn a_parameter_nobody_quoted_ends_where_the_next_one_starts() {
    let challenge = parse_challenge("Bearer realm=mcp, scope=read").expect("a well-formed challenge");
    assert_eq!(challenge.scope.as_deref(), Some("read"));
}

#[test]
fn an_escaped_quote_is_part_of_the_value_rather_than_the_end_of_it() {
    let challenge = parse_challenge("Bearer scope=\"a\\\"b\"").expect("a well-formed challenge");
    assert_eq!(challenge.scope.as_deref(), Some("a\"b"));
}

#[test]
fn the_last_spelling_of_a_repeated_parameter_wins() {
    let challenge = parse_challenge("Bearer scope=\"read\", scope=\"write\"").expect("a challenge");
    assert_eq!(challenge.scope.as_deref(), Some("write"));
}

#[test]
fn a_scheme_this_client_does_not_implement_leaves_an_empty_challenge() {
    assert_eq!(
        parse_challenge("Basic realm=\"mcp\"").expect("a challenge"),
        Challenge::default()
    );
    assert_eq!(parse_challenge("").expect("a challenge"), Challenge::default());
}

#[test]
fn a_word_that_merely_contains_the_scheme_is_not_the_scheme() {
    assert_eq!(
        parse_challenge("NotBearer scope=\"read\"").expect("a challenge"),
        Challenge::default()
    );
    assert_eq!(
        parse_challenge("Bearerish scope=\"read\"").expect("a challenge"),
        Challenge::default()
    );
}

#[test]
fn the_bearer_challenge_is_found_after_one_this_client_skips() {
    let challenge = parse_challenge("Basic realm=\"mcp\", Bearer scope=\"read\"").expect("a challenge");
    assert_eq!(challenge.scope.as_deref(), Some("read"));
}

#[test]
fn a_quoted_value_nobody_closed_is_refused() {
    assert_eq!(parse_challenge("Bearer scope=\"read"), Err(InvalidChallengeError));
    assert_eq!(parse_challenge("Bearer scope=\"read\\"), Err(InvalidChallengeError));
    assert_eq!(parse_challenge("Bearer scope="), Err(InvalidChallengeError));
}

#[test]
fn a_header_sent_more_than_once_is_read_as_one_list() {
    let joined = collect_authenticate_header([
        ("Content-Type", "application/json"),
        ("WWW-Authenticate", " Bearer error=\"insufficient_scope\"\r\n"),
        ("www-authenticate", "scope=\"read\""),
    ])
    .expect("a header");
    assert_eq!(joined, "Bearer error=\"insufficient_scope\", scope=\"read\"");
    let challenge = parse_challenge(&joined).expect("a challenge");
    assert!(challenge.insufficient_scope);
    assert_eq!(challenge.scope.as_deref(), Some("read"));
}

#[test]
fn a_response_that_carried_no_challenge_says_nothing_rather_than_nothing_at_all() {
    assert_eq!(
        collect_authenticate_header([("Content-Type", "application/json")]),
        None
    );
    assert_eq!(
        collect_authenticate_header([("WWW-Authenticate", "")]).as_deref(),
        Some("")
    );
}
