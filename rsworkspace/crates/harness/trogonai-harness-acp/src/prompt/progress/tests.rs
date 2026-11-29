use trogonai_harness_tooling::label::{web_fetch_progress_label, web_search_progress_label};
use trogonai_harness_types::{WebFetchProgress, WebSearchProgress};

use super::*;
use crate::wire::v1;

fn parsed(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("the update renders as JSON")
}

#[test]
fn a_search_that_started_reports_progress_rather_than_completion() {
    let frame = parsed(&v1::update(&in_progress(
        "r-call",
        &web_search_progress_label(&WebSearchProgress::QueryStarted("otter migration".to_owned())),
    )));

    assert_eq!(frame["sessionUpdate"], "tool_call_update");
    assert_eq!(frame["toolCallId"], "r-call");
    assert_eq!(frame["status"], "in_progress");
    assert_eq!(frame["content"][0]["content"]["text"], "Searching otter migration");
}

#[test]
fn a_search_that_came_back_says_how_much_it_found() {
    let frame = parsed(&v1::update(&in_progress(
        "t-call",
        &web_search_progress_label(&WebSearchProgress::ResultsReceived {
            query: "otters".to_owned(),
            result_count: 1,
        }),
    )));

    assert_eq!(frame["content"][0]["content"]["text"], "Found 1 result for otters");
}

#[test]
fn fetching_and_converting_are_two_steps_a_client_sees_separately() {
    let fetching = parsed(&v1::update(&in_progress(
        "u-call",
        &web_fetch_progress_label(&WebFetchProgress::Fetching("https://example.test/a".to_owned())),
    )));
    let converting = parsed(&v1::update(&in_progress(
        "u-call",
        &web_fetch_progress_label(&WebFetchProgress::Converting("https://example.test/a".to_owned())),
    )));

    assert_eq!(
        fetching["content"][0]["content"]["text"],
        "Fetching https://example.test/a"
    );
    assert_eq!(
        converting["content"][0]["content"]["text"],
        "Converting https://example.test/a"
    );
    assert_eq!(converting["status"], "in_progress");
}

#[test]
fn a_progress_frame_carries_no_command_result() {
    let frame = parsed(&v1::update(&in_progress(
        "call_4",
        &web_fetch_progress_label(&WebFetchProgress::Fetching("https://example.test/b".to_owned())),
    )));

    assert!(frame.get("command_result").is_none());
}
