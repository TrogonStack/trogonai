use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_executor::block_on;
use futures_util::FutureExt;
use trogonai_harness_host::http::HttpError;

use super::*;

const DELTA: &str =
    "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"delta\":\"hello\"}\n\n";
const COMPLETED: &str = "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n";

fn decode(chunks: impl IntoIterator<Item = Bytes>) -> Vec<Result<StreamEvent, ProviderError>> {
    let chunks: Vec<_> = chunks.into_iter().map(Ok).collect();
    block_on(primary_text_stream(Box::pin(stream::iter(chunks)), "pinned").collect())
}

fn assert_unknown(events: &[Result<StreamEvent, ProviderError>]) {
    let [Err(error @ ProviderError::OutcomeUnknown(message))] = events else {
        panic!("expected exactly one unknown outcome");
    };
    assert_eq!(message, "the managed provider response did not complete");
    assert!(!error.is_retryable());
}

#[test]
fn arbitrary_splits_preserve_utf8_crlf_and_multiline_data() {
    let wire = format!(
        "\u{feff}: keepalive\r\n\r\nevent: response.output_text.delta\r\ndata: {{\"type\":\"response.output_text.delta\",\r\ndata: \"delta\":\"héllo\"}}\r\n\r\n{COMPLETED}"
    );
    for index in 0..=wire.len() {
        let chunks = [&wire.as_bytes()[..index], &wire.as_bytes()[index..]].map(Bytes::copy_from_slice);
        let events = decode(chunks);
        assert!(
            matches!(events.as_slice(),
                [Ok(StreamEvent::Content(text)), Ok(StreamEvent::Finished(done))]
                    if text == "héllo" && done.content.as_deref() == Some("héllo")
            ),
            "split at byte {index}"
        );
    }
}

#[test]
fn full_lifecycle_only_exposes_text_and_usage() {
    let wire = [
        r#"{"type":"response.created","sequence_number":0,"response":{"id":"r","status":"in_progress","output":[]}}"#,
        r#"{"type":"response.in_progress","sequence_number":1,"response":{"id":"r","status":"in_progress"}}"#,
        r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"m","type":"message","status":"in_progress","role":"assistant","content":[]}}"#,
        r#"{"type":"response.content_part.added","item_id":"m","content_index":0,"part":{"type":"output_text","text":""}}"#,
        r#"{"type":"response.output_text.delta","item_id":"m","delta":"hé"}"#,
        r#"{"type":"response.output_text.delta","item_id":"m","delta":"llo"}"#,
        r#"{"type":"response.output_text.done","item_id":"m","text":"héllo"}"#,
        r#"{"type":"response.content_part.done","item_id":"m","part":{"type":"output_text","text":"héllo"}}"#,
        r#"{"type":"response.output_item.done","item":{"id":"m","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"héllo"}]}}"#,
        r#"{"type":"response.completed","response":{"id":"r","status":"completed","output":[{"id":"m","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"héllo"}]}],"usage":{"input_tokens":3,"output_tokens":2}}}"#,
    ].map(|event| format!("data: {event}\r\r")).concat();
    let events = decode(wire.as_bytes().chunks(1).map(Bytes::copy_from_slice));
    let [
        Ok(StreamEvent::Content(first)),
        Ok(StreamEvent::Content(second)),
        Ok(StreamEvent::Finished(done)),
    ] = events.as_slice()
    else {
        panic!("expected two deltas and a confirmed completion");
    };
    assert_eq!(first, "hé");
    assert_eq!(second, "llo");
    assert_eq!(
        **done,
        ProviderCompletion {
            content: Some("héllo".to_owned()),
            finish_reason: Some(FinishReason::Stop),
            usage: ProviderUsage {
                input_tokens: Some(3),
                output_tokens: Some(2),
                ..ProviderUsage::default()
            },
            ..ProviderCompletion::default()
        }
    );
}

#[test]
fn malformed_and_unsupported_events_stop_before_later_success() {
    for bad in [
        "[DONE]",
        "{",
        r#"{"type":"response.output_text.delta","delta":"x","delta":"y"}"#,
        r#"{"type":"response.output_text.delta","delta":7}"#,
        r#"{"type":"response.output_text.delta","output_index":1,"delta":"x"}"#,
        r#"{"type":"response.output_text.delta","content_index":1,"delta":"x"}"#,
        r#"{"type":"response.output_item.added","item":{"type":"function_call"}}"#,
        r#"{"type":"response.content_part.added","part":{"type":"refusal"}}"#,
        r#"{"type":"response.function_call_arguments.delta","delta":"x"}"#,
        r#"{"type":"response.reasoning_summary_text.delta","delta":"x"}"#,
        r#"{"type":"response.refusal.delta","delta":"x"}"#,
        r#"{"type":"response.failed","response":{"error":{"message":"provider diagnostic"}}}"#,
        r#"{"type":"response.incomplete"}"#,
        r#"{"type":"error","message":"provider diagnostic"}"#,
    ] {
        assert_unknown(&decode([Bytes::from(format!("data: {bad}\n\n{DELTA}{COMPLETED}"))]));
    }
    assert_unknown(&decode([Bytes::from(format!("event: error\n{DELTA}{COMPLETED}"))]));
    assert_unknown(&decode([Bytes::from_static(b"data: \xff\n\n")]));
    assert_unknown(&decode([Bytes::from_static(COMPLETED.as_bytes())]));
}

#[test]
fn partial_text_never_implies_success() {
    for tail in [
        "",
        "data: [DONE]\n\n",
        COMPLETED.trim_end(),
        "data: {\"type\":\"response.completed\",\"response\":{\"model\":\"other\",\"status\":\"completed\"}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"failed\"}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"error\":{}}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"incomplete_details\":{}}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":-1}}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[{\"type\":\"reasoning\"}]}}\n\n",
        "data: {\"type\":\"response.output_text.done\",\"text\":\"conflicting\"}\n\n",
    ] {
        let events = decode([Bytes::from(format!("{DELTA}{tail}"))]);
        assert!(matches!(events.first(), Some(Ok(StreamEvent::Content(text))) if text == "hello"));
        assert_unknown(&events[1..]);
    }
}

#[test]
fn transport_errors_are_opaque_even_before_a_delta() {
    let body = stream::iter([Err(HttpError::Transport {
        message: "transport diagnostic".to_owned(),
        possibly_delivered: false,
    })]);
    assert_unknown(&block_on(
        primary_text_stream(Box::pin(body), "pinned").collect::<Vec<_>>(),
    ));
}

#[test]
fn event_and_text_limits_are_independent() {
    assert_unknown(&decode([Bytes::from(vec![b'x'; MAX_EVENT_BYTES + 1])]));
    let wire = DELTA.replace("hello", &"x".repeat(PRIMARY_MAX_TEXT_BYTES + 1));
    assert_unknown(&decode([Bytes::from(wire)]));
}

#[test]
fn accepts_exact_text_limit_across_deltas_without_usage() {
    let prefix = "x".repeat(64 * 1024 - "é".len());
    let events = decode([
        Bytes::from(DELTA.replace("hello", &prefix)),
        Bytes::from(DELTA.replace("hello", "é")),
        Bytes::from_static(b"data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n"),
    ]);
    assert!(matches!(events.as_slice(),
        [Ok(StreamEvent::Content(first)), Ok(StreamEvent::Content(last)), Ok(StreamEvent::Finished(done))]
            if first == &prefix && last == "é" && done.content.as_ref().is_some_and(|text| text.len() == PRIMARY_MAX_TEXT_BYTES)
                && done.usage == ProviderUsage::default()
    ));
}

#[test]
fn rejects_entire_utf8_delta_that_would_exceed_remaining_byte_budget() {
    let prefix = "x".repeat(PRIMARY_MAX_TEXT_BYTES - 1);
    let events = decode([
        Bytes::from(DELTA.replace("hello", &prefix)),
        Bytes::from(DELTA.replace("hello", "é")),
        Bytes::from_static(COMPLETED.as_bytes()),
    ]);
    assert!(matches!(events.first(), Some(Ok(StreamEvent::Content(text))) if text == &prefix));
    assert_unknown(&events[1..]);
}

#[test]
fn reported_output_tokens_must_fit_the_managed_limit() {
    let reported = |tokens| {
        let event = serde_json::json!({
            "type": "response.completed",
            "response": {"status": "completed", "usage": {"input_tokens": 5000, "output_tokens": tokens}}
        });
        decode([Bytes::from(format!("{DELTA}data: {event}\n\n"))])
    };
    assert!(matches!(reported(4096).as_slice(),
        [Ok(StreamEvent::Content(_)), Ok(StreamEvent::Finished(done))]
            if done.usage.output_tokens == Some(PRIMARY_MAX_OUTPUT_TOKENS) && done.usage.input_tokens == Some(5000)
    ));
    let events = reported(4097);
    assert!(matches!(events.first(), Some(Ok(StreamEvent::Content(_)))));
    assert_unknown(&events[1..]);
}

struct OnDrop(Arc<AtomicBool>);

impl Drop for OnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
fn pending_read_is_cancelled_by_drop_and_terminal_releases_body_immediately() {
    for terminal in [false, true] {
        let released = Arc::new(AtomicBool::new(false));
        let guard = OnDrop(released.clone());
        let mut chunks = [DELTA, COMPLETED].into_iter().take(if terminal { 2 } else { 1 });
        let body = stream::poll_fn(move |_| {
            let _guard = &guard;
            match chunks.next() {
                Some(chunk) => std::task::Poll::Ready(Some(Ok(Bytes::from_static(chunk.as_bytes())))),
                None if terminal => panic!("read beyond completion"),
                None => std::task::Poll::Pending,
            }
        });
        let mut events = primary_text_stream(Box::pin(body), "pinned");
        assert!(matches!(
            events.next().now_or_never(),
            Some(Some(Ok(StreamEvent::Content(_))))
        ));
        assert!(!released.load(Ordering::SeqCst));
        if terminal {
            assert!(matches!(
                events.next().now_or_never(),
                Some(Some(Ok(StreamEvent::Finished(_))))
            ));
            assert!(released.load(Ordering::SeqCst));
            assert!(block_on(events.next()).is_none());
        } else {
            assert!(events.next().now_or_never().is_none());
        }
        drop(events);
        assert!(released.load(Ordering::SeqCst));
    }
}

#[test]
fn contradicting_identity_sequence_or_finalization_is_rejected() {
    let first = r#"{"type":"response.output_text.delta","item_id":"a","sequence_number":1,"delta":"hello"}"#;
    for second in [
        r#"{"type":"response.output_text.delta","item_id":"b","delta":"x"}"#,
        r#"{"type":"response.output_text.delta","sequence_number":1,"delta":"x"}"#,
        r#"{"type":"response.output_text.done","text":"hello"}"#,
    ] {
        let wire = format!("data: {first}\n\ndata: {second}\n\n{DELTA}{COMPLETED}");
        let events = decode([Bytes::from(wire)]);
        assert!(matches!(events.first(), Some(Ok(StreamEvent::Content(text))) if text == "hello"));
        assert_unknown(&events[1..]);
    }
}

#[test]
fn empty_transport_reads_are_bounded() {
    assert_unknown(&decode(
        std::iter::repeat_n(Bytes::new(), 1025).chain([Bytes::from(format!("{DELTA}{COMPLETED}"))]),
    ));
}

const RELAY_START: &str = concat!(
    r#"data: {"type":"response.created","response":{"status":"in_progress","model":"pinned","output":[]}}"#,
    "\n\n",
);
const RELAY_END: &str = concat!(
    r#"data: {"type":"response.completed","response":{"status":"completed","model":"pinned","#,
    r#""usage":{"input_tokens":3,"output_tokens":1},"output":[{"type":"message","role":"assistant","#,
    r#""status":"completed","content":[{"type":"output_text","text":"hello"}]}]}}"#,
    "\n\n",
);

fn relay(input: String) -> Vec<Result<StreamEvent, ProviderError>> {
    let body = stream::iter([Ok(Bytes::from(input))]);
    block_on(primary_relay_text_stream(Box::pin(body), "pinned").collect())
}

#[test]
fn relay_requires_model_evidence_before_text_and_at_confirmation() {
    for start in [
        String::new(),
        RELAY_START.replace("pinned", "different"),
        RELAY_START.replace(r#""model":"pinned","#, ""),
        RELAY_START.replace("response.created", "response.output_item.added"),
    ] {
        assert_unknown(&relay(format!("{start}{DELTA}{RELAY_END}")));
    }
    for end in [
        RELAY_END.replace("pinned", "different"),
        RELAY_END.replace(r#""model":"pinned","#, ""),
        RELAY_END.replace("input_tokens", "unknown"),
        RELAY_END.replace("output_tokens", "unknown"),
        RELAY_END.replace("output\"", "other\""),
        RELAY_END.replace("hello", "conflict"),
    ] {
        let events = relay(format!("{RELAY_START}{DELTA}{end}"));
        assert!(matches!(events.first(), Some(Ok(StreamEvent::Content(_)))));
        assert_unknown(&events[1..]);
    }
}

#[test]
fn relay_emits_deltas_immediately_and_waits_for_eof_to_confirm() {
    let wire = format!("{RELAY_START}{DELTA}{RELAY_END}").replace('\n', "\r\n");
    let chunks = stream::iter(wire.into_bytes().into_iter().map(|b| Ok(Bytes::copy_from_slice(&[b]))));
    let mut events = primary_relay_text_stream(Box::pin(chunks.chain(stream::pending())), "pinned");
    assert!(matches!(events.next().now_or_never(), Some(Some(Ok(StreamEvent::Content(text)))) if text == "hello"));
    assert!(events.next().now_or_never().is_none());

    let success = relay(format!("{RELAY_START}{DELTA}{RELAY_END}: keepalive\n\n"));
    assert!(matches!(success.as_slice(),
        [Ok(StreamEvent::Content(text)), Ok(StreamEvent::Finished(done))]
            if text == "hello" && done.content.as_deref() == Some("hello")
            && done.usage.input_tokens == Some(3) && done.usage.output_tokens == Some(1)
    ));
}

#[test]
fn relay_never_confirms_a_broken_or_ambiguous_tail() {
    for tail in [
        RELAY_END,
        DELTA,
        "data: {\"type\":\"error\"}\n\n",
        "data: {",
        "data: {}\n",
        "event: error\n\n",
        "not an event\n\n",
    ] {
        let events = relay(format!("{RELAY_START}{DELTA}{RELAY_END}{tail}"));
        assert!(matches!(events.first(), Some(Ok(StreamEvent::Content(_)))));
        assert_unknown(&events[1..]);
    }
    let body = stream::iter([
        Ok(Bytes::from(format!("{RELAY_START}{DELTA}{RELAY_END}"))),
        Err(HttpError::StreamStalled),
    ]);
    let events = block_on(primary_relay_text_stream(Box::pin(body), "pinned").collect::<Vec<_>>());
    assert!(matches!(events.first(), Some(Ok(StreamEvent::Content(_)))));
    assert_unknown(&events[1..]);
}

#[test]
fn relay_framing_bounds_include_comments_and_delimiters() {
    let profile = Frames::new(Box::pin(stream::empty()), Source::Relay);
    for prefix in [
        vec![0xff, b'\n'],
        vec![b'\n'; profile.limits.aggregate_bytes + 1],
        format!(":{}\n\n", "x".repeat(profile.event_bytes)).into_bytes(),
    ] {
        let wire = stream::iter([
            Ok(Bytes::from(prefix)),
            Ok(Bytes::from(format!("{RELAY_START}{DELTA}{RELAY_END}"))),
        ]);
        assert_unknown(&block_on(
            primary_relay_text_stream(Box::pin(wire), "pinned").collect::<Vec<_>>(),
        ));
    }
    let bounded = stream::iter([Ok(Bytes::from("data: {}\n\n".repeat(profile.limits.events + 1)))]);
    let frames = block_on(primary_relay_sse(Box::pin(bounded)).collect::<Vec<_>>());
    assert_eq!(frames.len(), profile.limits.events + 1);
    assert!(matches!(frames.last(), Some(Err(ProviderError::OutcomeUnknown(_)))));
}
