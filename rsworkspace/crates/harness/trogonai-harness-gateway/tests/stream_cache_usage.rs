#![allow(clippy::expect_used, clippy::unwrap_used)]
//! Cache accounting must distinguish unreported counts from reported zero.

use serde_json::{Value, json};
use trogonai_harness_contracts::provider::StreamEvent;
use trogonai_harness_gateway::stream::StreamDecoder;
use trogonai_harness_types::ProviderUsage;

fn finish(usage: Value, chunk: usize) -> ProviderUsage {
    let wire = format!(
        "data: {}\n\n",
        json!({"type":"finish","finishReason":{"unified":"stop"},"usage":usage})
    );
    let mut decoder = StreamDecoder::new();
    let mut events = Vec::new();
    for part in wire.as_bytes().chunks(chunk) {
        events.extend(decoder.push(part).unwrap());
    }
    events.extend(decoder.end().unwrap());
    let mut finished = events.into_iter().filter_map(|event| match event {
        StreamEvent::Finished(completion) => Some(completion.usage),
        _ => None,
    });
    let usage = finished.next().expect("one completion");
    assert!(finished.next().is_none());
    usage
}

#[test]
fn cache_counts_reach_the_public_completion_for_every_stream_split() {
    for chunk in [1, 7, 4096] {
        let usage = finish(
            json!({"inputTokens":{"total":10,"cacheRead":6,"cacheWrite":1},"outputTokens":{"total":25,"reasoning":5}}),
            chunk,
        );
        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.output_tokens, Some(25));
        assert_eq!(usage.cache_read_tokens, Some(6));
        assert_eq!(usage.cache_write_tokens, Some(1));
        assert_eq!(usage.reasoning_tokens, Some(5));
    }
}

#[test]
fn reported_zero_is_not_an_unreported_cache_count() {
    let absent = finish(json!({"inputTokens":{"total":10}}), 3);
    assert_eq!(absent.cache_read_tokens, None);
    assert_eq!(absent.cache_write_tokens, None);
    let zero = finish(json!({"inputTokens":{"total":0,"cacheRead":0,"cacheWrite":0}}), 3);
    assert_eq!(zero.cache_read_tokens, Some(0));
    assert_eq!(zero.cache_write_tokens, Some(0));
}

#[test]
fn malformed_cache_details_do_not_invent_usage() {
    for value in [Value::Null, json!(-1), json!("5"), json!(1.5), json!([]), json!({})] {
        let usage = finish(
            json!({"inputTokens":{"total":10,"cacheRead":value,"cacheWrite":value},"outputTokens":{"total":5}}),
            5,
        );
        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.output_tokens, Some(5));
        assert_eq!(usage.cache_read_tokens, None);
        assert_eq!(usage.cache_write_tokens, None);
    }
}
