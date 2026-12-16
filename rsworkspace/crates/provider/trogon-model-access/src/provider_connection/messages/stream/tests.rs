use axum::body::Bytes;
use futures_util::{FutureExt, StreamExt, stream};
use tokio::sync::mpsc;
use trogonai_harness_host::http::HttpError;

use super::*;

const MODEL: &str = "claude-sonnet-4-6";
const START: &str = concat!(
    "event: message_start\n",
    r#"data: {"type":"message_start","message":{"type":"message","role":"assistant","model":"claude-sonnet-4-6","content":[],"stop_reason":null,"#,
    "\n",
    r#"data: "usage":{"input_tokens":3,"cache_creation_input_tokens":2,"cache_read_input_tokens":4,"output_tokens":1}}}"#,
    "\n\n",
    r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
    "\n\n",
);
const TEXT: &str = concat!(
    "event: content_block_delta\n",
    r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi 🐦"}}"#,
    "\n\n",
);
const END: &str = concat!(
    r#"data: {"type":"content_block_stop","index":0}"#,
    "\n\n",
    r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":5}}"#,
    "\n\n",
    r#"data: {"type":"message_stop"}"#,
    "\n\n",
);

fn read(input: impl Into<Bytes>) -> EventStream {
    events(Box::pin(stream::iter([Ok(input.into())])), MODEL)
}

async fn rejected(mut events: EventStream) {
    while let Some(event) = events.next().await {
        match event {
            Ok(StreamEvent::Content(_)) => continue,
            Err(ProviderError::OutcomeUnknown(_)) => {
                assert!(events.next().await.is_none());
                return;
            }
            _ => panic!("invalid Messages stream emitted an unexpected event"),
        }
    }
    panic!("invalid Messages stream ended silently");
}

#[tokio::test]
async fn emits_text_before_next_read_and_finishes_only_after_eof() {
    let (sender, receiver) = mpsc::channel(1);
    let body = stream::unfold(receiver, |mut rx| async move { rx.recv().await.map(|v| (v, rx)) });
    let mut out = events(Box::pin(body), MODEL);
    sender.send(Ok(Bytes::from(format!("{START}{TEXT}")))).await.unwrap();
    assert!(matches!(out.next().now_or_never(), Some(Some(Ok(StreamEvent::Content(text)))) if text == "hi 🐦"));
    sender.send(Ok(Bytes::from(format!("{TEXT}{END}")))).await.unwrap();
    assert!(matches!(out.next().await, Some(Ok(StreamEvent::Content(text))) if text == "hi 🐦"));
    assert!(out.next().now_or_never().is_none());
    drop(sender);
    let Some(Ok(StreamEvent::Finished(done))) = out.next().await else {
        panic!("expected a confirmed completion");
    };
    assert_eq!(done.content.as_deref(), Some("hi 🐦hi 🐦"));
    assert_eq!(done.finish_reason, Some(FinishReason::Stop));
    assert_eq!(done.usage.input_tokens, Some(9));
    assert_eq!(done.usage.output_tokens, Some(5));
    assert_eq!(done.usage.cache_write_tokens, Some(2));
    assert_eq!(done.usage.cache_read_tokens, Some(4));
    assert!(out.next().await.is_none());
}

#[tokio::test]
async fn decodes_split_utf8_crlf_comments_multiline_data_and_pings() {
    let input = format!("\u{feff}: comment\n\n{START}event: ping\ndata: {{\"type\":\"ping\"}}\n\n{TEXT}{END}");
    for delimiter in ["\n", "\r", "\r\n"] {
        let bytes = input.replace('\n', delimiter).into_bytes();
        let body = stream::iter(bytes.into_iter().map(|byte| Ok(Bytes::copy_from_slice(&[byte]))));
        let mut out = events(Box::pin(body), MODEL);
        assert!(matches!(out.next().await, Some(Ok(StreamEvent::Content(text))) if text == "hi 🐦"));
        assert!(matches!(out.next().await, Some(Ok(StreamEvent::Finished(_)))));
        assert!(out.next().await.is_none());
    }
}

#[tokio::test]
async fn invalid_start_never_exposes_content() {
    for start in [
        START.replace(MODEL, "claude-opus-4-6"),
        START.replace("assistant", "user"),
        START.replace("event: message_start", "event: ping"),
        START.replace("event: message_start", "event: message_start\nevent: message_start"),
        START.replace(r#""role":"assistant""#, r#""role":"user","role":"assistant""#),
        START.replace("content_block_start", "content_block_delta"),
        START.replace(r#""content":[]"#, r#""content":[{}]"#),
        START.replace(r#""type":"text""#, r#""type":"tool_use""#),
        START.replace(r#""index":0"#, r#""index":1"#),
        START.replace(r#""input_tokens":3"#, r#""input_tokens":-1"#),
        START.replace(r#""output_tokens":1"#, r#""output_tokens":4097"#),
    ] {
        let mut out = read(format!("{start}{TEXT}{END}"));
        assert!(matches!(out.next().await, Some(Err(ProviderError::OutcomeUnknown(_)))));
        assert!(out.next().await.is_none());
    }
}

#[tokio::test]
async fn malformed_truncated_and_ambiguous_streams_never_finish() {
    let base = format!("{START}{TEXT}{END}");
    for invalid in [
        String::new(),
        format!("{START}{TEXT}"),
        format!("{START}{END}"),
        format!("{base}{END}"),
        format!("{base}data: {{\"type\":\"message_stop\"}}\n\n"),
        format!("{base}data: {{"),
        format!("{base}data: {{\"type\":\"error\"}}\n\n"),
        format!("{START}{TEXT}data: {{\"type\":\"error\"}}\n\n{END}"),
        base.trim_end().into(),
        base.replace("text_delta", "thinking_delta"),
        base.replace("end_turn", "refusal"),
        base.replace("end_turn", "max_tokens"),
        base.replace("hi 🐦", " "),
        base.replace("hi 🐦", &"x".repeat(PRIMARY_MAX_TEXT_BYTES + 1)),
        base.replace(r#""output_tokens":5"#, r#""output_tokens":0"#),
        base.replace(r#""output_tokens":5"#, r#""output_tokens":4097"#),
        base.replace(r#""output_tokens":5"#, r#""input_tokens":2,"output_tokens":5"#),
        base.replace(r#""input_tokens":3"#, r#""input_tokens":18446744073709551615"#),
        base.replace(r#""stop_sequence":null"#, r#""stop_sequence":"stop""#),
        base.replace("content_block_stop", "content_block_start"),
        base.replace("message_stop", "message_delta"),
    ] {
        rejected(read(invalid)).await;
    }
    let closed = stream::iter([Ok(Bytes::from(base)), Err(HttpError::StreamStalled)]);
    rejected(events(Box::pin(closed), MODEL)).await;
}

#[tokio::test]
async fn dropping_the_pending_response_releases_the_source() {
    let (sender, receiver) = mpsc::channel(1);
    let body = stream::unfold(receiver, |mut rx| async move { rx.recv().await.map(|v| (v, rx)) });
    let mut out = events(Box::pin(body), MODEL);
    assert!(out.next().now_or_never().is_none());
    drop(out);
    assert!(sender.is_closed());
}
