use std::future::pending;
use std::time::Duration;

use axum::body::to_bytes;
use futures_util::FutureExt;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use super::*;

const MODEL: &str = "claude-sonnet-4-6";

fn producer() -> AbortOnDropHandle<()> {
    AbortOnDropHandle::new(tokio::spawn(pending()))
}

fn complete(text: &str, input_tokens: u64, output_tokens: u64) -> Update {
    Update::Complete {
        text: text.into(),
        input_tokens,
        output_tokens,
    }
}

async fn reply(updates: impl IntoIterator<Item = Update>) -> Response {
    let (tx, rx) = mpsc::channel(4);
    for update in updates {
        tx.try_send(update).unwrap();
    }
    drop(tx);
    response(MODEL.into(), Uuid::nil(), rx, producer()).await
}

fn parse(bytes: &[u8]) -> Value {
    let frame = std::str::from_utf8(bytes).unwrap().strip_suffix("\n\n").unwrap();
    let (event, data) = frame.split_once('\n').unwrap();
    let json: Value = serde_json::from_str(data.strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(event.strip_prefix("event: ").unwrap(), json["type"]);
    json
}

fn check_headers(response: &Response) {
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["x-should-retry"], "false");
}

#[tokio::test]
async fn streams_each_delta_before_confirmation_and_then_reports_sealed_usage() {
    let (tx, rx) = mpsc::channel(1);
    let id = Uuid::new_v4();
    let mut opening = Box::pin(response(MODEL.into(), id, rx, producer()));
    assert!(opening.as_mut().now_or_never().is_none());
    let first = "🐦\r\n\nevent: message_stop\n\ndata: \"quoted\"\\";
    tx.send(Update::Text(first.into())).await.unwrap();
    let response = opening.await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    check_headers(&response);
    let mut body = response.into_body().into_data_stream();
    let start = parse(&body.next().await.unwrap().unwrap());
    assert_eq!(start["type"], "message_start");
    assert_eq!(start["message"]["model"], MODEL);
    assert_eq!(start["message"]["id"], format!("msg_{}", id.simple()));
    assert_eq!(start["message"]["type"], "message");
    assert_eq!(start["message"]["role"], "assistant");
    assert!(start["message"]["content"].as_array().unwrap().is_empty());
    assert_eq!(start["message"].get("stop_reason"), Some(&Value::Null));
    assert_eq!(start["message"].get("stop_sequence"), Some(&Value::Null));
    assert_eq!(start["message"]["usage"]["input_tokens"], 0);
    assert_eq!(start["message"]["usage"]["output_tokens"], 0);
    let block = parse(&body.next().await.unwrap().unwrap());
    assert_eq!(block["type"], "content_block_start");
    assert_eq!(block["content_block"]["type"], "text");
    assert_eq!(block["content_block"]["text"], "");
    for (index, piece) in [first, " tail"].into_iter().enumerate() {
        if index > 0 {
            tx.send(Update::Text(piece.into())).await.unwrap();
        }
        let event = parse(&body.next().await.unwrap().unwrap());
        assert_eq!(event["type"], "content_block_delta");
        assert_eq!(event["index"], 0);
        assert_eq!(event["delta"]["type"], "text_delta");
        assert_eq!(event["delta"]["text"], piece);
        assert!(body.next().now_or_never().is_none());
    }
    tx.send(complete(&format!("{first} tail"), 17, 4)).await.unwrap();
    assert_eq!(
        parse(&body.next().await.unwrap().unwrap())["type"],
        "content_block_stop"
    );
    let stop = parse(&body.next().await.unwrap().unwrap());
    assert_eq!(stop["type"], "message_delta");
    assert_eq!(stop["delta"]["stop_reason"], "end_turn");
    assert_eq!(stop["delta"].get("stop_sequence"), Some(&Value::Null));
    assert_eq!(stop["usage"]["input_tokens"], 17);
    assert_eq!(stop["usage"]["output_tokens"], 4);
    assert_eq!(parse(&body.next().await.unwrap().unwrap())["type"], "message_stop");
    assert!(body.next().await.is_none());
}

fn assert_failure(data: &Value) {
    assert_eq!(data["type"], "error");
    assert_eq!(data["error"]["type"], "api_error");
    assert_eq!(data["error"]["message"], "The managed turn did not complete.");
    assert_eq!(data.as_object().unwrap().len(), 2);
    assert_eq!(data["error"].as_object().unwrap().len(), 2);
}

#[tokio::test]
async fn denied_and_already_sealed_turns_do_not_open_a_stream_or_replay_text() {
    for (update, status, kind) in [
        (Update::Denied, StatusCode::FORBIDDEN, "permission_error"),
        (
            complete("buffered private response", 1, 1),
            StatusCode::CONFLICT,
            "invalid_request_error",
        ),
    ] {
        let response = reply([update]).await;
        assert_eq!(response.status(), status);
        check_headers(&response);
        assert_eq!(response.headers()["content-type"], "application/json");
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        let data: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(data["type"], "error");
        assert_eq!(data["error"]["type"], kind);
        assert!(
            !std::str::from_utf8(&bytes)
                .unwrap()
                .contains("buffered private response")
        );
    }
}

#[tokio::test]
async fn no_valid_first_delta_returns_non_retryable_bad_gateway() {
    for update in [
        None,
        Some(Update::Failed),
        Some(Update::Text(String::new())),
        Some(Update::Text("x".repeat(PRIMARY_MAX_TEXT_BYTES + 1))),
    ] {
        let response = reply(update).await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        check_headers(&response);
        assert_eq!(response.headers()["content-type"], "application/json");
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_failure(&serde_json::from_slice::<Value>(&bytes).unwrap());
    }
}

#[tokio::test]
async fn failed_or_unconfirmed_turn_ends_with_one_sanitized_error() {
    for update in [
        None,
        Some(Update::Failed),
        Some(Update::Denied),
        Some(complete("different private text", 2, 1)),
        Some(complete("a", 0, 1)),
        Some(complete("a", 2, 0)),
        Some(complete("a", 2, PRIMARY_MAX_OUTPUT_TOKENS + 1)),
        Some(Update::Text("x".repeat(PRIMARY_MAX_TEXT_BYTES))),
    ] {
        let response = reply(std::iter::once(Update::Text("a".into())).chain(update)).await;
        let mut body = response.into_body().into_data_stream();
        for kind in ["message_start", "content_block_start", "content_block_delta"] {
            assert_eq!(parse(&body.next().await.unwrap().unwrap())["type"], kind);
        }
        assert_failure(&parse(&body.next().await.unwrap().unwrap()));
        assert!(body.next().await.is_none());
    }
}

#[tokio::test]
async fn disconnect_aborts_the_producer_before_or_after_stream_start() {
    for started in [false, true] {
        let (tx, rx) = mpsc::channel(1);
        let (guard, cancelled) = oneshot::channel::<()>();
        let task = AbortOnDropHandle::new(tokio::spawn(async move {
            let _guard = guard;
            pending::<()>().await;
        }));
        let mut opening = Box::pin(response(MODEL.into(), Uuid::nil(), rx, task));
        if started {
            tx.send(Update::Text("hello".into())).await.unwrap();
            let mut body = opening.await.into_body().into_data_stream();
            assert!(body.next().await.is_some());
            assert!(!tx.is_closed());
            drop(body);
        } else {
            assert!(opening.as_mut().now_or_never().is_none());
            drop(opening);
        }
        assert!(tx.is_closed());
        assert!(
            tokio::time::timeout(Duration::from_secs(5), cancelled)
                .await
                .unwrap()
                .is_err()
        );
    }
}
