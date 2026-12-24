use super::{stream_body, until_expiry, valid_stream_headers};
use futures_util::{StreamExt, stream};
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::time::{Instant, timeout};
use trogonai_harness_contracts::provider::{ProviderError, StreamEvent};

#[tokio::test]
async fn relay_completion_requires_the_final_http_chunk() {
    for confirmed in [false, true] {
        timeout(Duration::from_secs(5), relay_exchange(confirmed))
            .await
            .unwrap();
    }
}

async fn relay_exchange(confirmed: bool) {
    trogon_std::tls::install_default_crypto_provider();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = server.local_addr().unwrap();
    let (finish, ready) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let (mut socket, _) = server.accept().await.unwrap();
        let mut lines = BufReader::new(&mut socket).lines();
        while !lines.next_line().await.unwrap().unwrap().is_empty() {}
        socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntrogon-connection-response: upstream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n").await.unwrap();
        let frames = concat!(
            "data: {\"type\":\"response.created\",\"response\":{\"status\":\"in_progress\",\"model\":\"pinned\"}}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"model\":\"pinned\",",
            "\"usage\":{\"input_tokens\":3,\"output_tokens\":1},\"output\":[{\"type\":\"message\",\"role\":\"assistant\",",
            "\"status\":\"completed\",\"content\":[{\"type\":\"output_text\",\"text\":\"hi\"}]}]}}\n\n",
        );
        socket
            .write_all(format!("{:x}\r\n{frames}\r\n", frames.len()).as_bytes())
            .await
            .unwrap();
        ready.await.unwrap();
        if confirmed {
            socket.write_all(b"0\r\n\r\n").await.unwrap();
        }
        socket.shutdown().await.unwrap();
    });
    let reply = reqwest::Client::builder()
        .no_proxy()
        .http1_only()
        .build()
        .unwrap()
        .post(format!("http://{address}/"))
        .send()
        .await
        .unwrap();
    let mut events = trogonai_harness_gateway::primary_relay_text_stream(stream_body(reply).unwrap(), "pinned");
    assert!(matches!(events.next().await, Some(Ok(StreamEvent::Content(text))) if text == "hi"));
    assert!(futures_util::poll!(events.next()).is_pending());
    finish.send(()).unwrap();
    if confirmed {
        assert!(
            matches!(events.next().await,Some(Ok(StreamEvent::Finished(done))) if done.content.as_deref() == Some("hi"))
        );
    } else {
        assert!(matches!(
            events.next().await,
            Some(Err(ProviderError::OutcomeUnknown(_)))
        ));
    }
    assert!(events.next().await.is_none());
    task.await.unwrap();
}

#[test]
fn reject_ambiguous_or_unconfirmed_framing() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("trogon-connection-response", "upstream".parse().unwrap());
    headers.insert("content-type", "text/event-stream".parse().unwrap());
    assert!(!valid_stream_headers(&headers));
    headers.insert("transfer-encoding", "chunked".parse().unwrap());
    assert!(valid_stream_headers(&headers));
    for name in [
        "content-type",
        "transfer-encoding",
        "trogon-connection-response",
        "content-length",
        "trogon-connection-failure",
        "content-encoding",
        "trailer",
    ] {
        let mut ambiguous = headers.clone();
        ambiguous.append(name, "other".parse().unwrap());
        assert!(!valid_stream_headers(&ambiguous));
    }
}

#[tokio::test]
async fn expiry_terminates_silent_and_buffered_streams() {
    let second = Duration::from_secs(1);
    let mut silent = until_expiry(
        Box::pin(stream::pending()),
        Instant::now() + Duration::from_millis(5),
        SystemTime::now() + second,
    );
    assert!(matches!(
        timeout(second, silent.next()).await.unwrap(),
        Some(Err(ProviderError::OutcomeUnknown(_)))
    ));
    assert!(silent.next().await.is_none());
    let buffered = stream::iter([Ok(StreamEvent::Content("late".into()))]);
    let mut late = until_expiry(Box::pin(buffered), Instant::now() + second, SystemTime::UNIX_EPOCH);
    assert!(matches!(late.next().await, Some(Err(ProviderError::OutcomeUnknown(_)))));
    assert!(late.next().await.is_none());
}
