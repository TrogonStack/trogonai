//! Public gateway completion and native pooled HTTP cleanup acceptance.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use futures_executor::block_on;
use futures_util::StreamExt;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderRequest, RequestOptions, StreamEvent, StreamProvider, ToolChoice,
};
use trogonai_harness_contracts::tool::{PermissionTarget, ToolRisk, ToolSpec};
use trogonai_harness_gateway::{GatewayEndpoint, GatewayProvider};
use trogonai_harness_host_native::http::NativeHttpTransport;
use trogonai_harness_host_native::http_pool::{DestroyDisposition, HttpPool};
use trogonai_harness_types::{Credential, FinishReason, Message, ModelId, ToolName, ToolStatus};

const WAIT: Duration = Duration::from_secs(8);
const ABORT_BOUND: Duration = Duration::from_millis(750);
const TEXT: &str = "data: {\"type\":\"text-delta\",\"id\":\"t\",\"delta\":\"answer\"}\n\n";
const FINISH: &str = "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\ndata: [DONE]\n\n";

type Provider = GatewayProvider<NativeHttpTransport>;

fn fixture() -> (TcpListener, Provider, Arc<HttpPool>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let pool = Arc::new(HttpPool::new());
    let provider = GatewayProvider::new(
        NativeHttpTransport::pooled_with_timeout(Arc::clone(&pool), WAIT),
        Credential::new("http-cleanup-fixture-key").unwrap(),
    )
    .at(GatewayEndpoint::from_override(&origin).unwrap());
    (listener, provider, pool)
}

fn accept(listener: &TcpListener) -> TcpStream {
    let start = Instant::now();
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(WAIT)).unwrap();
                stream.set_write_timeout(Some(WAIT)).unwrap();
                return stream;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(start.elapsed() < WAIT, "no request arrived");
                thread::sleep(Duration::from_millis(2));
            }
            Err(error) => panic!("{error}"),
        }
    }
}

fn request(stream: &mut TcpStream) -> serde_json::Value {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).unwrap();
    assert!(head.starts_with("POST /v4/ai/language-model "));
    let length: usize = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().unwrap())
        })
        .unwrap();
    let mut body = vec![0; length];
    stream.read_exact(&mut body).unwrap();
    assert!(
        !body
            .windows(b"http-cleanup-fixture-key".len())
            .any(|part| part == b"http-cleanup-fixture-key")
    );
    serde_json::from_slice(&body).unwrap()
}

fn begin(stream: &mut TcpStream, frames: &str) {
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n")
        .unwrap();
    chunk(stream, frames.as_bytes()).unwrap();
}

fn chunk(stream: &mut TcpStream, bytes: &[u8]) -> std::io::Result<()> {
    write!(stream, "{:x}\r\n", bytes.len())?;
    stream.write_all(bytes)?;
    stream.write_all(b"\r\n")?;
    stream.flush()
}

fn closed(stream: &mut TcpStream) -> Duration {
    let start = Instant::now();
    let result = stream.read(&mut [0]);
    assert!(
        matches!(result, Ok(0))
            || result.is_err_and(|error| matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
            )),
        "peer did not close"
    );
    start.elapsed()
}

fn turn() -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("native/http-cleanup-model").unwrap(),
        messages: vec![Message::user("hello")],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: trogonai_harness_contracts::VerifiedImages::none(),
    }
}

fn finish(events: &mut EventStream) -> trogonai_harness_types::ProviderCompletion {
    block_on(async {
        while let Some(event) = events.next().await {
            if let StreamEvent::Finished(completion) = event.unwrap() {
                return *completion;
            }
        }
        panic!("completion missing")
    })
}

fn worker_finished(pool: &Arc<HttpPool>) {
    let start = Instant::now();
    while Arc::strong_count(pool) > 2 {
        assert!(start.elapsed() < WAIT, "request worker still owns the pool");
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn text_and_completion_precede_delayed_eof_and_short_tails_reuse_the_socket() {
    let (listener, provider, pool) = fixture();
    let (release, released) = mpsc::channel();
    let server = thread::spawn(move || {
        let mut socket = accept(&listener);
        request(&mut socket);
        begin(&mut socket, TEXT);
        released.recv_timeout(WAIT).unwrap();
        chunk(&mut socket, FINISH.as_bytes()).unwrap();
        released.recv_timeout(WAIT).unwrap();
        thread::sleep(Duration::from_millis(150));
        let tail = format!("{TEXT}:{}\n\n", "x".repeat(24 * 1024));
        chunk(&mut socket, tail.as_bytes()).unwrap();
        socket.write_all(b"0\r\n\r\n").unwrap();
        request(&mut socket);
        begin(&mut socket, &format!("{TEXT}{FINISH}"));
        socket.write_all(b"0\r\n\r\n").unwrap();
        tail.len()
    });
    let start = Instant::now();
    let mut events = block_on(provider.stream(turn())).unwrap();
    assert_eq!(
        block_on(events.next()).unwrap().unwrap(),
        StreamEvent::Content("answer".into())
    );
    release.send(()).unwrap();
    assert_eq!(finish(&mut events).content.as_deref(), Some("answer"));
    assert!(start.elapsed() < ABORT_BOUND);
    assert!(block_on(events.next()).is_none());
    drop(events);
    release.send(()).unwrap();
    let drain_start = Instant::now();
    worker_finished(&pool);
    let second = block_on(provider.stream(turn())).unwrap();
    let events = block_on(second.collect::<Vec<_>>());
    assert_eq!(events.len(), 2, "stale tail text must not enter the next request");
    assert_eq!(events[0].as_ref().unwrap(), &StreamEvent::Content("answer".into()));
    let bytes = server.join().unwrap();
    eprintln!(
        "short successful tail: {bytes} bytes, drain {:?}",
        drain_start.elapsed()
    );
}

#[test]
fn a_successful_stalled_tail_is_released_within_the_time_budget() {
    let (listener, provider, pool) = fixture();
    let server = thread::spawn(move || {
        let mut socket = accept(&listener);
        request(&mut socket);
        begin(&mut socket, &format!("{TEXT}{FINISH}"));
        closed(&mut socket)
    });
    let mut events = block_on(provider.stream(turn())).unwrap();
    assert_eq!(finish(&mut events).content.as_deref(), Some("answer"));
    let elapsed = server.join().unwrap();
    assert!(block_on(events.next()).is_none());
    worker_finished(&pool);
    eprintln!("stalled successful tail: {elapsed:?}");
    assert!(elapsed >= Duration::from_millis(1500));
    assert!(elapsed < Duration::from_millis(2500));
}

#[test]
fn a_large_successful_tail_is_released_before_the_byte_budget_is_exceeded() {
    let (listener, provider, pool) = fixture();
    let (release, released) = mpsc::channel();
    let server = thread::spawn(move || {
        let mut socket = accept(&listener);
        request(&mut socket);
        begin(&mut socket, &format!("{TEXT}{FINISH}"));
        released.recv_timeout(WAIT).unwrap();
        let start = Instant::now();
        let mut sent = 0;
        for _ in 0..1024 {
            if chunk(&mut socket, &[b'x'; 8192]).is_err() {
                break;
            }
            sent += 8192;
            thread::sleep(Duration::from_millis(1));
        }
        (sent, start.elapsed())
    });
    let events = block_on(provider.stream(turn())).unwrap();
    assert_eq!(block_on(events.collect::<Vec<_>>()).len(), 2);
    release.send(()).unwrap();
    let (sent, elapsed) = server.join().unwrap();
    worker_finished(&pool);
    eprintln!("large successful tail: peer wrote {sent} bytes in {elapsed:?}");
    assert!(
        sent <= 512 * 1024,
        "cleanup must stop before reading an arbitrary tail: {sent}"
    );
    assert!(elapsed < ABORT_BOUND);
}

#[test]
fn provider_failure_cannot_inherit_successful_tail_cleanup() {
    for frames in [
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"error\"}}\n\ndata: [DONE]\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"invalid\"}}\n\n",
    ] {
        let (listener, provider, pool) = fixture();
        let server = thread::spawn(move || {
            let mut socket = accept(&listener);
            request(&mut socket);
            begin(&mut socket, frames);
            closed(&mut socket)
        });
        let events = block_on(provider.stream(turn())).unwrap();
        let result = block_on(events.collect::<Vec<_>>());
        assert!(result.iter().any(|event| match event {
            Err(_) => true,
            Ok(StreamEvent::Finished(completion)) => completion.finish_reason == Some(FinishReason::ProviderError),
            _ => false,
        }));
        let elapsed = server.join().unwrap();
        worker_finished(&pool);
        eprintln!("failed provider tail: {elapsed:?}");
        assert!(
            elapsed < ABORT_BOUND,
            "failure must abort without a success drain: {elapsed:?}"
        );
    }
}

#[test]
fn cancelling_a_partial_provider_stream_aborts_without_a_success_drain() {
    let (listener, provider, pool) = fixture();
    let server = thread::spawn(move || {
        let mut socket = accept(&listener);
        request(&mut socket);
        begin(&mut socket, &format!("{TEXT}{FINISH}"));
        socket.write_all(b"0\r\n\r\n").unwrap();
        request(&mut socket);
        begin(&mut socket, TEXT);
        closed(&mut socket)
    });
    let first = block_on(provider.stream(turn())).unwrap();
    assert_eq!(block_on(first.collect::<Vec<_>>()).len(), 2);
    worker_finished(&pool);
    let mut events = block_on(provider.stream(turn())).unwrap();
    assert_eq!(
        block_on(events.next()).unwrap().unwrap(),
        StreamEvent::Content("answer".into())
    );
    drop(events);
    let elapsed = server.join().unwrap();
    worker_finished(&pool);
    eprintln!("cancelled provider tail: {elapsed:?}");
    assert!(
        elapsed < ABORT_BOUND,
        "cancellation must abort immediately: {elapsed:?}"
    );
}

#[test]
fn pool_teardown_interrupts_remaining_success_cleanup() {
    let (listener, provider, pool) = fixture();
    let server = thread::spawn(move || {
        let mut socket = accept(&listener);
        request(&mut socket);
        begin(&mut socket, &format!("{TEXT}{FINISH}"));
        closed(&mut socket)
    });
    let events = block_on(provider.stream(turn())).unwrap();
    assert_eq!(block_on(events.collect::<Vec<_>>()).len(), 2);
    assert_eq!(pool.deinit(), DestroyDisposition::Destroyed);
    let elapsed = server.join().unwrap();
    worker_finished(&pool);
    eprintln!("teardown of successful tail: {elapsed:?}");
    assert!(
        elapsed < ABORT_BOUND,
        "teardown owns the remaining cleanup: {elapsed:?}"
    );
}

#[test]
fn a_second_tool_step_runs_while_the_first_successful_tail_is_stalled() {
    let (listener, provider, pool) = fixture();
    let (first_closed, closed_rx) = mpsc::channel();
    let server = thread::spawn(move || {
        let mut first = accept(&listener);
        let body = request(&mut first);
        assert!(body.to_string().contains("lookup"));
        begin(
            &mut first,
            concat!(
                "data: {\"type\":\"tool-call\",\"toolCallId\":\"lookup_call\",\"toolName\":\"lookup\",\"input\":{\"key\":\"alpha\"}}\n\n",
                "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\ndata: [DONE]\n\n",
            ),
        );
        let closing = thread::spawn(move || first_closed.send(closed(&mut first)).unwrap());
        let mut second = accept(&listener);
        let body = request(&mut second);
        assert!(body.to_string().contains("value:alpha"));
        begin(&mut second, &format!("{TEXT}{FINISH}"));
        second.write_all(b"0\r\n\r\n").unwrap();
        closing.join().unwrap();
    });
    let mut request = turn();
    request.tools.push(ToolSpec {
        name: ToolName::new("lookup").unwrap(),
        description: "Find a value".into(),
        input_schema: serde_json::json!({"type":"object","properties":{"key":{"type":"string"}},"required":["key"]}),
        risk: ToolRisk::ReadOnly,
        permission_target: PermissionTarget::ToolName,
        permission_category: None,
    });
    let mut first = block_on(provider.stream(request.clone())).unwrap();
    let completion = finish(&mut first);
    assert_eq!(completion.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(completion.tool_calls.len(), 1);
    drop(first);
    request
        .messages
        .push(Message::assistant(None, completion.tool_calls.clone()));
    let call = &completion.tool_calls[0];
    request.messages.push(Message::tool_result(
        call.id.clone(),
        call.name.clone(),
        "value:alpha",
        ToolStatus::Success,
    ));
    let start = Instant::now();
    let mut second = block_on(provider.stream(request)).unwrap();
    assert_eq!(finish(&mut second).content.as_deref(), Some("answer"));
    drop(second);
    assert!(
        start.elapsed() < ABORT_BOUND,
        "the next step does not wait for the prior tail"
    );
    assert!(closed_rx.recv_timeout(WAIT).unwrap() < Duration::from_millis(2500));
    server.join().unwrap();
    worker_finished(&pool);
}

#[test]
fn cancelling_before_delivering_a_queued_completion_cannot_grant_success_cleanup() {
    let (listener, provider, pool) = fixture();
    let server = thread::spawn(move || {
        let mut socket = accept(&listener);
        request(&mut socket);
        begin(&mut socket, &format!("{TEXT}{FINISH}"));
        closed(&mut socket)
    });
    let mut events = block_on(provider.stream(turn())).unwrap();
    assert_eq!(
        block_on(events.next()).unwrap().unwrap(),
        StreamEvent::Content("answer".into())
    );
    drop(events);
    let elapsed = server.join().unwrap();
    worker_finished(&pool);
    assert!(
        elapsed < ABORT_BOUND,
        "undelivered completion is cancellation: {elapsed:?}"
    );
}

#[test]
fn pool_teardown_releases_a_worker_blocked_by_an_unread_provider_body() {
    let (listener, provider, pool) = fixture();
    let (written, written_rx) = mpsc::channel();
    let server = thread::spawn(move || {
        let mut socket = accept(&listener);
        request(&mut socket);
        begin(&mut socket, &TEXT.repeat(16384));
        written.send(()).unwrap();
        closed(&mut socket)
    });
    let events = block_on(provider.stream(turn())).unwrap();
    written_rx.recv_timeout(WAIT).unwrap();
    thread::sleep(Duration::from_millis(50));
    let start = Instant::now();
    assert_eq!(pool.deinit(), DestroyDisposition::Destroyed);
    assert!(start.elapsed() < ABORT_BOUND);
    worker_finished(&pool);
    assert!(server.join().unwrap() < ABORT_BOUND);
    drop(events);
}

#[test]
fn explicit_cancellation_before_queued_completion_aborts_the_tail() {
    let (listener, provider, pool) = fixture();
    let cancel = trogonai_harness_host::CancelToken::new();
    let provider = provider.retrying(
        trogonai_harness_gateway::provider::Attempts::new(
            std::num::NonZeroUsize::new(1).unwrap(),
            Arc::new(trogonai_harness_host_native::clock::SystemClock::new()),
            Arc::new(trogonai_harness_host_native::clock::BlockingTimer),
        )
        .stopped_by(cancel.clone()),
    );
    let server = thread::spawn(move || {
        let mut socket = accept(&listener);
        request(&mut socket);
        begin(&mut socket, &format!("{TEXT}{FINISH}"));
        closed(&mut socket)
    });
    let mut events = block_on(provider.stream(turn())).unwrap();
    assert_eq!(
        block_on(events.next()).unwrap().unwrap(),
        StreamEvent::Content("answer".into())
    );
    cancel.cancel();
    let next = block_on(events.next());
    drop(events);
    let elapsed = server.join().unwrap();
    worker_finished(&pool);
    assert!(matches!(
        next,
        Some(Err(trogonai_harness_contracts::provider::ProviderError::Cancelled))
    ));
    assert!(
        elapsed < ABORT_BOUND,
        "explicit cancellation must not grant success cleanup: {elapsed:?}"
    );
}
