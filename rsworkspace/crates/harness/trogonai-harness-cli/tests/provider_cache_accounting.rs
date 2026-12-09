//! Provider-inclusive cache totals stay inclusive when a session settles billing.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;

use futures_executor::block_on;
use futures_util::StreamExt;
use trogonai_harness_contracts::provider::StreamEvent;
use trogonai_harness_gateway::{StreamDecoder, decode_responses_stream, openai_codex, xai_grok};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{FixedClock, ScriptedTransport};
use trogonai_harness_types::{HttpStatus, ProviderCompletion};
use trogonai_harness_usage_ledger::session::ledger::{GatewayObservation, Ledger};
use trogonai_harness_usage_ledger::session::usage::GatewayOrigin;

fn gateway() -> ProviderCompletion {
    let wire = concat!(
        "data: {\"type\":\"response-metadata\",\"modelId\":\"rust/fixture1\",\"timestamp\":\"2026-07-29T03:31:07.000Z\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"},\"usage\":{\"inputTokens\":{\"total\":130,\"cacheRead\":20,\"cacheWrite\":10},\"outputTokens\":{\"total\":25,\"reasoning\":5}},\"providerMetadata\":{\"gateway\":{\"generationId\":\"gen_01ARZ3NDEKTSV4RRFFQ69G5FAV\",\"cost\":\"0.125\",\"routing\":{\"canonicalSlug\":\"rust/fixture1\"}}}}\n\n",
    );
    let mut decoder = StreamDecoder::new();
    let mut events = Vec::new();
    for chunk in wire.as_bytes().chunks(7) {
        events.extend(decoder.push(chunk).unwrap());
    }
    events.extend(decoder.end().unwrap());
    events
        .into_iter()
        .find_map(|event| match event {
            StreamEvent::Finished(value) => Some(*value),
            _ => None,
        })
        .expect("gateway billing")
}

#[derive(Clone, Copy)]
enum Subscription {
    Codex,
    Grok,
}

fn subscription(route: Subscription) -> ProviderCompletion {
    let wire = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"gen_01ARZ3NDEKTSV4RRFFQ69G5FAV\",\"status\":\"completed\",\"usage\":{\"input_tokens\":130,\"output_tokens\":25,\"input_tokens_details\":{\"cached_tokens\":20,\"cache_write_tokens\":10},\"output_tokens_details\":{\"reasoning_tokens\":5}}}}\n\n";
    let body = Box::pin(futures_util::stream::iter(
        wire.as_bytes()
            .chunks(7)
            .map(|bytes| Ok(bytes.to_vec().into()))
            .collect::<Vec<_>>(),
    ));
    let events = block_on(
        decode_responses_stream(
            body,
            CancelToken::new(),
            Default::default(),
            1024 * 1024,
            None,
            None,
            None,
        )
        .collect::<Vec<_>>(),
    );
    let mut completion = events
        .into_iter()
        .find_map(|event| match event.unwrap() {
            StreamEvent::Finished(value) => Some(*value),
            _ => None,
        })
        .expect("subscription billing");
    assert!(completion.generation_id.is_some());
    if matches!(route, Subscription::Codex) {
        openai_codex::CodexStreamProvider::<ScriptedTransport>::attach_subscription_billing(
            &mut completion,
            "rust/fixture1",
            0,
        );
    } else {
        xai_grok::GrokStreamProvider::<ScriptedTransport>::attach_subscription_billing(
            &mut completion,
            "rust/fixture1",
            0,
        );
    }
    completion
}

#[test]
fn cached_input_is_counted_once_when_gateway_and_subscription_billing_settle() {
    for mut completion in [
        gateway(),
        subscription(Subscription::Codex),
        subscription(Subscription::Grok),
    ] {
        assert_eq!(completion.billing.as_ref().unwrap().cache_write_tokens, 10);
        let expected_cost = completion.billing.as_ref().unwrap().total_cost;
        let mut ledger = Ledger::fresh(Arc::new(FixedClock::new()));
        GatewayObservation::begin(&mut ledger)
            .unwrap()
            .complete(
                &mut ledger,
                HttpStatus::new(200),
                &completion,
                &GatewayOrigin::new("https://fixture.example").unwrap(),
                None,
            )
            .unwrap();
        let first = ledger.snapshot();
        assert_eq!(first.tokens.input(), 130);
        assert_eq!(first.tokens.output(), 25);
        assert_eq!(first.tokens.cache_read(), 20);
        assert_eq!(first.tokens.cache_write(), 10);
        assert_eq!(first.tokens.reasoning(), Some(5));
        assert_eq!(first.cost.amount(), expected_cost);
        assert_eq!(first.request_count, Some(1));
        assert!(first.pending.is_empty());
        ledger
            .apply_gateway_billing(
                completion.generation_id.as_ref().unwrap(),
                completion.billing.as_ref().unwrap(),
            )
            .unwrap();
        let repeated = ledger.snapshot();
        assert_eq!(repeated.tokens, first.tokens);
        assert_eq!(repeated.cost, first.cost);
        assert_eq!(repeated.request_count, first.request_count);
        completion.billing.as_mut().unwrap().cache_read_tokens = 131;
        assert!(
            ledger
                .apply_gateway_billing(
                    completion.generation_id.as_ref().unwrap(),
                    completion.billing.as_ref().unwrap()
                )
                .is_err()
        );
        assert_eq!(ledger.snapshot().tokens, first.tokens);
    }
}
