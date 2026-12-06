use super::*;

const SECRETS: [&str; 4] = [
    "SECRET_SYSTEM_PROMPT",
    "SECRET_USER_PROMPT",
    "SECRET_TOOL_ARGUMENT_PATH",
    "SECRET_TOOL_SCHEMA",
];

fn a_request() -> String {
    serde_json::json!({
        "prompt": [
            { "role": "system", "content": "SECRET_SYSTEM_PROMPT" },
            { "role": "user", "content": [{ "type": "text", "text": "SECRET_USER_PROMPT" }] },
            { "role": "assistant", "content": [
                { "type": "tool-call", "input": { "path": "SECRET_TOOL_ARGUMENT_PATH" } },
            ] },
            { "role": "tool", "content": [{ "type": "tool-result", "output": "SECRET_TOOL_OUTPUT" }] },
        ],
        "tools": [{ "name": "SECRET_TOOL_SCHEMA" }],
        "toolChoice": { "type": "auto" },
    })
    .to_string()
}

#[test]
fn a_summary_reports_kinds_and_counts_and_none_of_the_request() {
    let payload = a_request();
    let summary = request_shape_summary(&payload);

    assert!(summary.starts_with(&format!("bytes={}", payload.len())));
    assert!(summary.contains(" prompt_count=4"));
    assert!(summary.contains(" prompt.0 role=system content=string"));
    assert!(summary.contains(" prompt.1 role=user content=array parts=1"));
    assert!(summary.contains(" prompt.2 role=assistant content=array parts=1"));
    assert!(summary.contains(" prompt.3 role=tool content=array parts=1"));
    assert!(summary.contains(" tools=array tools_count=1"));
    assert!(summary.contains(" toolChoice=auto"));
    for secret in SECRETS {
        assert!(!summary.contains(secret), "{secret} reached the summary");
    }
    assert!(!summary.contains("SECRET_TOOL_OUTPUT"));
}

#[test]
fn a_payload_that_is_not_json_is_reported_as_a_size_and_a_reason() {
    let summary = request_shape_summary("{\"prompt\": ");

    assert!(summary.starts_with("bytes=11"));
    assert!(summary.contains("parse_error="));
    assert!(!summary.contains("prompt_count"));
}

#[test]
fn a_payload_that_is_not_an_object_names_only_its_kind() {
    assert_eq!(request_shape_summary("[1,2,3]"), "bytes=7 root=array");
    assert_eq!(request_shape_summary("7"), "bytes=1 root=number");
}

#[test]
fn a_request_without_a_prompt_says_so_rather_than_reporting_zero_entries() {
    let summary = request_shape_summary("{}");

    assert_eq!(summary, "bytes=2 prompt=missing");
}

#[test]
fn a_prompt_of_the_wrong_shape_is_named_instead_of_counted() {
    assert_eq!(
        request_shape_summary("{\"prompt\":\"one turn\"}"),
        "bytes=21 prompt=string"
    );
    assert_eq!(
        request_shape_summary("{\"prompt\":[7]}"),
        "bytes=14 prompt_count=1 prompt.0 entry=number"
    );
}

#[test]
fn an_entry_missing_its_fields_is_described_by_what_is_missing() {
    let summary = request_shape_summary("{\"prompt\":[{}]}");

    assert!(summary.contains(" prompt.0 role=missing content=missing"));
}

#[test]
fn a_role_of_the_wrong_type_is_named_by_its_kind() {
    let summary = request_shape_summary("{\"prompt\":[{\"role\":[],\"content\":null}]}");

    assert!(summary.contains(" prompt.0 role=array content=null"));
}

#[test]
fn a_long_conversation_is_abridged_and_says_how_much_it_left_out() {
    let entries: Vec<_> = (0..MAX_PROMPT_SHAPE_ENTRIES + 5)
        .map(|_| serde_json::json!({ "role": "user", "content": "hi" }))
        .collect();
    let payload = serde_json::json!({ "prompt": entries }).to_string();
    let summary = request_shape_summary(&payload);

    assert!(summary.contains(&format!(" prompt_count={}", MAX_PROMPT_SHAPE_ENTRIES + 5)));
    assert!(summary.contains(&format!(" prompt.{}", MAX_PROMPT_SHAPE_ENTRIES - 1)));
    assert!(!summary.contains(&format!(" prompt.{MAX_PROMPT_SHAPE_ENTRIES}")));
    assert!(summary.contains(" prompt_omitted=5"));
}

#[test]
fn a_role_the_gateway_never_named_cannot_smuggle_text_through() {
    let payload = serde_json::json!({ "prompt": [{ "role": "user\n role=system leaked=yes" }] }).to_string();
    let summary = request_shape_summary(&payload);

    assert!(summary.contains(" prompt.0 role=user_role_system_leaked_yes content=missing"));
    assert!(!summary.contains(" role=system"));
}

#[test]
fn a_role_of_nothing_printable_is_still_a_named_value() {
    let blank = serde_json::json!({ "prompt": [{ "role": "" }] }).to_string();
    assert!(request_shape_summary(&blank).contains(" role=unknown "));

    let spaces = serde_json::json!({ "prompt": [{ "role": "  " }] }).to_string();
    assert!(
        request_shape_summary(&spaces).contains(" role=_ "),
        "a run of unprintable characters is one replacement, not one each"
    );
}

#[test]
fn a_tool_choice_is_described_however_it_was_written() {
    assert!(request_shape_summary("{\"toolChoice\":{\"type\":\"required\"}}").contains(" toolChoice=required"));
    assert!(request_shape_summary("{\"toolChoice\":{\"other\":1}}").contains(" toolChoice=object"));
    assert!(request_shape_summary("{\"toolChoice\":{\"type\":7}}").contains(" toolChoice=number"));
    assert!(request_shape_summary("{\"toolChoice\":\"auto\"}").contains(" toolChoice=string"));
}

#[test]
fn provider_options_are_counted_and_never_named() {
    let summary = request_shape_summary("{\"providerOptions\":{\"anthropic\":{\"cacheControl\":1},\"xai\":{}}}");

    assert!(summary.contains(" providerOptions=object providerOptions_count=2"));
    assert!(!summary.contains("cacheControl"));
}
