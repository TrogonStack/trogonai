use super::WebFetchInput;
use trogonai_harness_contracts::ToolError;

fn refused(arguments: serde_json::Value) -> String {
    match WebFetchInput::decode(&arguments) {
        Err(ToolError::InvalidArguments(reason)) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_call_is_the_url_it_will_actually_fetch() {
    let input = WebFetchInput::decode(&serde_json::json!({
        "url": "  HTTP://Example.COM:80/a/b?q=1#top  "
    }))
    .expect("a public url the policy takes");

    assert_eq!(input.url().canonical_host(), "example.com");
    assert_eq!(input.url().retrieval_url(), "https://example.com/a/b?q=1");
    assert_eq!(input.url().explicit_port(), None);
}

#[test]
fn a_call_that_is_not_a_call_says_which_part_is_wrong() {
    assert_eq!(refused(serde_json::json!([])), "web_fetch arguments must be an object");
    assert_eq!(
        refused(serde_json::json!({"url": "https://example.com/", "depth": 2})),
        "web_fetch field \"depth\" is not allowed",
    );
    assert_eq!(refused(serde_json::json!({})), "web_fetch field \"url\" is required");
    assert_eq!(
        refused(serde_json::json!({"url": 1})),
        "web_fetch field \"url\" must be a string",
    );
}

#[test]
fn a_url_the_policy_refuses_is_refused_in_words_a_model_can_act_on() {
    assert_eq!(
        refused(serde_json::json!({"url": "   "})),
        "web_fetch field \"url\" must not be empty",
    );
    assert_eq!(
        refused(serde_json::json!({"url": "ftp://example.com/"})),
        "web_fetch url must start with http:// or https://",
    );
    assert_eq!(
        refused(serde_json::json!({"url": "https://user:pass@example.com/"})),
        "web_fetch refuses credential-bearing URLs",
    );
    assert_eq!(
        refused(serde_json::json!({"url": "https://127.0.0.1/"})),
        "web_fetch only fetches known public HTTP(S) URLs",
    );
    assert_eq!(
        refused(serde_json::json!({"url": "https://intranet/"})),
        "web_fetch only fetches known public HTTP(S) URLs",
    );
    assert_eq!(
        refused(serde_json::json!({"url": "https://example.com:99999/"})),
        "web_fetch url is malformed",
    );
}

#[test]
fn one_machine_is_never_named_more_precisely_than_another() {
    let unreachable = refused(serde_json::json!({"url": "https://10.0.0.1/"}));
    let unresolvable = refused(serde_json::json!({"url": "https://localhost/"}));

    assert_eq!(unreachable, unresolvable);
}
