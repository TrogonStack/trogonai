use std::collections::{BTreeMap, VecDeque};
use std::io::Cursor;
use std::sync::atomic::AtomicUsize;

use futures_executor::block_on;
use futures_util::{StreamExt as _, task::noop_waker_ref};
use trogonai_harness_host::memory::ScriptedTransport;

use super::*;
use std::os::unix::fs::PermissionsExt as _;
use trogonai_harness_contracts::provider::{RequestData, RequestOptions, ToolChoice, ToolSelection, VerifiedImages};
use trogonai_harness_gateway::chat_completions_protocol::{ChatCompletionsStreamSink, Limits, consume_stream_wrapper};
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_types::{Message, ModelId};

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);
impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Buffer {
    fn reader(&self) -> Cursor<Vec<u8>> {
        Cursor::new(self.0.lock().unwrap().clone())
    }
}

struct Script {
    chunks: Mutex<VecDeque<Result<Bytes, HttpError>>>,
    polls: Arc<AtomicUsize>,
}
struct Body {
    chunks: VecDeque<Result<Bytes, HttpError>>,
    polls: Arc<AtomicUsize>,
}
impl Stream for Body {
    type Item = Result<Bytes, HttpError>;
    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.polls.fetch_add(1, Ordering::Relaxed);
        Poll::Ready(self.chunks.pop_front())
    }
}
#[async_trait]
impl HttpTransport for Script {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse {
            status: 201,
            headers: BTreeMap::from([
                ("content-type".into(), "text/event-stream".into()),
                ("x-account-id".into(), "account-test-47".into()),
            ]),
            body: Box::pin(Body {
                chunks: std::mem::take(&mut *self.chunks.lock().unwrap()),
                polls: self.polls.clone(),
            }),
        })
    }
}

fn recording(
    chunks: Vec<Result<Bytes, HttpError>>,
) -> (RecordingHttpTransport, HttpRecorder, Buffer, Arc<AtomicUsize>) {
    let buffer = Buffer::default();
    let recorder = HttpRecorder::with_writer(buffer.clone()).unwrap();
    let polls = Arc::new(AtomicUsize::new(0));
    let script = Arc::new(Script {
        chunks: Mutex::new(chunks.into()),
        polls: polls.clone(),
    });
    (
        RecordingHttpTransport::new(script, recorder.clone()),
        recorder,
        buffer,
        polls,
    )
}

#[test]
fn recording_and_replay_preserve_headers_bytes_chunk_boundaries_and_errors() {
    let chunks = vec![
        Ok(Bytes::from_static(b"{\"count\":1}")),
        Ok(Bytes::from_static(b"{\"large\":9007199254740993,\"decimal\":1.2300}")),
        Ok(Bytes::from_static(b" \n{ \"count\": 2 } \n")),
        Ok(Bytes::from_static(&[0xff, 0x80, 0])),
        Ok(Bytes::new()),
        Err(HttpError::Transport {
            message: "connection lost".into(),
            possibly_delivered: true,
        }),
        Ok(Bytes::from_static(b"after error")),
    ];
    let (transport, recorder, buffer, polls) = recording(chunks.clone());
    let request = HttpRequest::post_json("https://provider.example/v1/chat", "{ \"model\": \"small\" }")
        .header("authorization", "Bearer r-test-001");
    let response = block_on(transport.send(request.clone())).unwrap();
    assert_eq!(polls.load(Ordering::Relaxed), 0);
    let headers = response.headers.clone();
    assert_eq!(block_on(response.body.collect::<Vec<_>>()), chunks);
    recorder.flush().unwrap();
    let replay = ReplayHttpTransport::from_reader(buffer.reader()).unwrap();
    let response = block_on(replay.send(request)).unwrap();
    assert_eq!(response.status, 201);
    assert_eq!(response.headers, headers);
    assert_eq!(block_on(response.body.collect::<Vec<_>>()), chunks);
    assert_eq!(replay.remaining_requests(), 0);
}

#[test]
fn dropping_a_body_records_cancellation_without_consuming_more_bytes() {
    let (transport, recorder, buffer, polls) = recording(vec![
        Ok(Bytes::from_static(b"first")),
        Ok(Bytes::from_static(b"unread")),
    ]);
    let request = HttpRequest::get("https://provider.example/stream");
    let mut response = block_on(transport.send(request.clone())).unwrap();
    assert_eq!(block_on(response.body.next()), Some(Ok(Bytes::from_static(b"first"))));
    drop(response);
    assert_eq!(polls.load(Ordering::Relaxed), 1);
    recorder.flush().unwrap();
    let replay = ReplayHttpTransport::from_reader(buffer.reader()).unwrap();
    let response = block_on(replay.send(request)).unwrap();
    assert_eq!(
        block_on(response.body.collect::<Vec<_>>()),
        vec![Ok(Bytes::from_static(b"first")), Err(HttpError::Cancelled)]
    );
    assert!(
        !String::from_utf8(buffer.reader().into_inner())
            .unwrap()
            .contains("unread")
    );
}

struct NeverResponds;
#[async_trait]
impl HttpTransport for NeverResponds {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        std::future::pending().await
    }
}

#[test]
fn dropping_the_send_future_records_cancellation_before_headers() {
    let buffer = Buffer::default();
    let recorder = HttpRecorder::with_writer(buffer.clone()).unwrap();
    let transport = RecordingHttpTransport::new(Arc::new(NeverResponds), recorder.clone());
    let request = HttpRequest::get("https://provider.example/pending");
    let mut pending = transport.send(request.clone());
    assert!(
        pending
            .as_mut()
            .poll(&mut Context::from_waker(noop_waker_ref()))
            .is_pending()
    );
    drop(pending);
    recorder.flush().unwrap();
    let replay = ReplayHttpTransport::from_reader(buffer.reader()).unwrap();
    assert_eq!(block_on(replay.send(request)).unwrap_err(), HttpError::Cancelled);
}

#[test]
fn request_failures_keep_their_retry_certainty() {
    for error in [
        HttpError::Transport {
            message: "offline".into(),
            possibly_delivered: false,
        },
        HttpError::Timeout,
        HttpError::Cancelled,
        HttpError::StreamStalled,
        HttpError::InvalidRequest("invalid header".into()),
    ] {
        let buffer = Buffer::default();
        let recorder = HttpRecorder::with_writer(buffer.clone()).unwrap();
        let transport = RecordingHttpTransport::new(
            Arc::new(ScriptedTransport::new().refusing(error.clone())),
            recorder.clone(),
        );
        let request = HttpRequest::get("https://provider.example/error");
        assert_eq!(block_on(transport.send(request.clone())).unwrap_err(), error);
        recorder.flush().unwrap();
        let replay = ReplayHttpTransport::from_reader(buffer.reader()).unwrap();
        assert_eq!(block_on(replay.send(request)).unwrap_err(), error);
    }
}

struct BrokenWriter;
impl Write for BrokenWriter {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::other("disk unavailable"))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_recording_failure_never_changes_the_live_http_result() {
    let recorder = HttpRecorder::with_writer(BrokenWriter).unwrap();
    let original = HttpError::Timeout;
    let transport = RecordingHttpTransport::new(
        Arc::new(ScriptedTransport::new().refusing(original.clone())),
        recorder.clone(),
    );
    assert_eq!(
        block_on(transport.send(HttpRequest::get("https://provider.example"))).unwrap_err(),
        original
    );
    assert!(recorder.flush().is_err());
    assert_eq!(recorder.failure().as_deref(), Some("disk unavailable"));
}

#[test]
fn concurrent_exchanges_keep_one_contiguous_sequence() {
    let (transport, recorder, buffer, _) = recording(vec![]);
    std::thread::scope(|scope| {
        for index in 0..16 {
            let transport = &transport;
            scope.spawn(move || {
                let request = HttpRequest::get(format!("https://provider.example/{index}"));
                let response = block_on(transport.send(request)).unwrap();
                block_on(response.body.collect::<Vec<_>>());
            });
        }
    });
    recorder.flush().unwrap();
    let replay = ReplayHttpTransport::from_reader(buffer.reader()).unwrap();
    let records = super::records::read_records(buffer.reader()).unwrap();
    for record in records {
        if let Event::Request { path, .. } = record.event {
            let response = block_on(replay.send(HttpRequest::get(path))).unwrap();
            assert!(block_on(response.body.collect::<Vec<_>>()).is_empty());
        }
    }
    assert_eq!(replay.remaining_requests(), 0);
}

struct BlockedWriter {
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
    started: bool,
}

impl Write for BlockedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if !self.started {
            self.started = true;
            self.entered.send(()).unwrap();
            self.release.recv().unwrap();
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_saturated_recorder_drops_observations_without_blocking_http() {
    let (entered, started) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let recorder = HttpRecorder::with_writer(BlockedWriter {
        entered,
        release: released,
        started: false,
    })
    .unwrap();
    let inner = Arc::new(Script {
        chunks: Mutex::new(VecDeque::new()),
        polls: Arc::new(AtomicUsize::new(0)),
    });
    let transport = RecordingHttpTransport::new(inner, recorder.clone());
    let response = block_on(transport.send(HttpRequest::get("https://provider.example/0"))).unwrap();
    block_on(response.body.collect::<Vec<_>>());
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    for index in 1..150 {
        let response = block_on(transport.send(HttpRequest::get(format!("https://provider.example/{index}")))).unwrap();
        assert!(block_on(response.body.collect::<Vec<_>>()).is_empty());
    }
    assert!(recorder.failure().is_some());
    release.send(()).unwrap();
    assert!(recorder.flush().is_err());
}

#[test]
fn a_mismatching_request_does_not_consume_the_recording() {
    let (transport, recorder, buffer, _) = recording(vec![]);
    let request = HttpRequest::get("https://provider.example/correct").unredirected();
    block_on(transport.send(request.clone())).unwrap().body = Box::pin(futures_util::stream::empty());
    recorder.flush().unwrap();
    let replay = ReplayHttpTransport::from_reader(buffer.reader()).unwrap();
    assert!(block_on(replay.send(HttpRequest::get("https://provider.example/correct"))).is_err());
    assert_eq!(replay.remaining_requests(), 1);
    assert!(block_on(replay.send(request.clone())).is_ok());
    assert!(block_on(replay.send(request)).is_err());
}

#[test]
fn malformed_truncated_and_out_of_order_recordings_are_rejected() {
    let (transport, recorder, buffer, _) = recording(vec![Ok(Bytes::from_static(b"{}"))]);
    let response = block_on(transport.send(HttpRequest::get("https://provider.example/"))).unwrap();
    block_on(response.body.collect::<Vec<_>>());
    recorder.flush().unwrap();
    let text = String::from_utf8(buffer.reader().into_inner()).unwrap();
    let lines = text.lines().collect::<Vec<_>>();
    assert!(ReplayHttpTransport::from_reader(Cursor::new(lines[..lines.len() - 1].join("\n"))).is_err());
    for (from, to) in [
        ("\"sequence\":2", "\"sequence\":7"),
        ("\"payload_bytes\":2", "\"payload_bytes\":1"),
        ("\"schema_version\":2", "\"schema_version\":9"),
    ] {
        assert!(ReplayHttpTransport::from_reader(Cursor::new(text.replace(from, to))).is_err());
    }
}

#[test]
fn export_scrubs_reflected_secrets_and_account_ids_across_chunk_boundaries() {
    let body = b"data: {\"account_id\":\"account-test-47\",\"content\":\"r-test-001 and account-test-47 and private-tenant\"}\n\ndata: [DONE]\n\n";
    let chunks = body.chunks(11).map(|chunk| Ok(Bytes::copy_from_slice(chunk))).collect();
    let (transport, recorder, buffer, _) = recording(chunks);
    let request = HttpRequest::post_json(
        "https://test-user:test-password@provider.example/stream?token=url-secret",
        r#"{"model":"small","account_id":"account-test-47"}"#,
    )
    .header("authorization", "Bearer r-test-001")
    .header("cookie", "session=cookie-secret");
    let response = block_on(transport.send(request)).unwrap();
    block_on(response.body.collect::<Vec<_>>());
    recorder.flush().unwrap();
    let mut clean = Vec::new();
    scrub_recording(
        buffer.reader(),
        &mut clean,
        // Credential headers are hashed at record time, so the export can no
        // longer learn a token from them; a token echoed in a response body
        // has to be named in the policy.
        &ScrubPolicy::default().redact("private-tenant").redact("r-test-001"),
    )
    .unwrap();
    let text = String::from_utf8(clean.clone()).unwrap();
    for secret in [
        "account-test-47",
        "r-test-001",
        "test-user",
        "test-password",
        "url-secret",
        "cookie-secret",
        "private-tenant",
    ] {
        assert!(!text.contains(secret), "leaked {secret}");
    }
    let replay = ReplayHttpTransport::from_reader(Cursor::new(clean)).unwrap();
    let request = HttpRequest::post_json(
        "https://provider.example/stream?token=different",
        r#"{"model":"small","account_id":"different-account"}"#,
    )
    .header("authorization", "Bearer different");
    let response = block_on(replay.send(request)).unwrap();
    let chunks = block_on(response.body.collect::<Vec<_>>());
    let bytes = chunks.into_iter().flat_map(Result::unwrap).collect::<Vec<_>>();
    let body = String::from_utf8(bytes).unwrap();
    assert!(body.contains("[REDACTED]"));
    assert!(!body.contains("r-test-001"));
}

#[test]
fn unsafe_payload_export_fails_before_writing_any_output() {
    for bytes in [
        b"plain private text".as_slice(),
        &[0xff, 0],
        b"data: {\"token\":\"unfinished",
    ] {
        let (transport, recorder, buffer, _) = recording(vec![Ok(Bytes::copy_from_slice(bytes))]);
        let response = block_on(transport.send(HttpRequest::get("https://provider.example"))).unwrap();
        block_on(response.body.collect::<Vec<_>>());
        recorder.flush().unwrap();
        let mut output = Vec::new();
        assert!(scrub_recording(buffer.reader(), &mut output, &ScrubPolicy::default()).is_err());
        assert!(output.is_empty());
    }
}

#[test]
fn recordings_use_private_permissions_and_never_replace_existing_files() {
    let tree = crate::scratch::TempTree::new("http-capture");
    let path = tree.path("capture.jsonl");
    let recorder = HttpRecorder::create(&path).unwrap();
    recorder.flush().unwrap();
    assert!(HttpRecorder::create(&path).is_err());
    #[cfg(unix)]
    {
        assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn replay_drives_the_real_gateway_sse_reducer_without_network_access() {
    let wire = b"data: {\"id\":\"fixture-chat\",\"model\":\"small\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hello\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":1,\"total_tokens\":6}}\n\ndata: [DONE]\n\n";
    let (transport, recorder, buffer, _) =
        recording(wire.chunks(7).map(|part| Ok(Bytes::copy_from_slice(part))).collect());
    let request = HttpRequest::post_json("https://provider.example/chat/completions", "{\"model\":\"small\"}");
    let response = block_on(transport.send(request.clone())).unwrap();
    block_on(response.body.collect::<Vec<_>>());
    recorder.flush().unwrap();
    let mut clean = Vec::new();
    scrub_recording(buffer.reader(), &mut clean, &ScrubPolicy::default()).unwrap();
    let replay = ReplayHttpTransport::from_reader(Cursor::new(clean)).unwrap();
    let response = block_on(replay.send(request)).unwrap();
    let bytes = block_on(response.body.collect::<Vec<_>>())
        .into_iter()
        .flat_map(Result::unwrap)
        .collect::<Vec<_>>();
    let input = RequestData {
        model: ModelId::new("small").unwrap(),
        instructions: vec![],
        messages: vec![Message::user("Hello")],
        tools: ToolSelection::default(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    };
    struct Sink(String);
    impl ChatCompletionsStreamSink for Sink {
        fn content_delta(&mut self, chunk: &str) {
            self.0.push_str(chunk);
        }
    }
    let mut sink = Sink(String::new());
    let completion = consume_stream_wrapper(
        &mut bytes.as_slice(),
        &input,
        Limits::default(),
        &mut sink,
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(completion.content.as_deref(), Some("Hello"));
    assert_eq!(sink.0, "Hello");
    assert_eq!(replay.remaining_requests(), 0);
}

#[test]
fn recording_forwards_semantic_completion_to_the_inner_transport() {
    struct CompletionTransport(Mutex<Option<ResponseCompletion>>);
    #[async_trait]
    impl HttpTransport for CompletionTransport {
        async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
            panic!("semantic completion must reach the inner transport")
        }

        async fn send_with_completion(
            &self,
            _: HttpRequest,
            completion: ResponseCompletion,
        ) -> Result<HttpResponse, HttpError> {
            *self.0.lock().unwrap() = Some(completion);
            Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: Box::pin(futures_util::stream::empty()),
            })
        }
    }

    let inner = Arc::new(CompletionTransport(Mutex::new(None)));
    let recorder = HttpRecorder::with_writer(Buffer::default()).unwrap();
    let transport = RecordingHttpTransport::new(inner.clone(), recorder);
    let completion = ResponseCompletion::default();
    let response =
        block_on(transport.send_with_completion(HttpRequest::get("https://provider.example"), completion.clone()))
            .unwrap();
    completion.succeed();
    assert!(inner.0.lock().unwrap().as_ref().unwrap().is_successful());
    drop(response);
}

#[test]
fn recorded_requests_never_store_raw_credentials() {
    let tree = crate::scratch::TempTree::new("http-capture-credentials");
    let path = tree.path("capture.jsonl");
    let recorder = HttpRecorder::create(&path).unwrap();
    let transport = RecordingHttpTransport::new(Arc::new(ScriptedTransport::new()), recorder.clone());
    let secrets = [
        ("Authorization", "Bearer bearer-secret-001"),
        ("PROXY-AUTHORIZATION", "Basic proxy-secret-002"),
        ("X-Api-Key", "api-secret-003"),
        ("api-key", "azure-secret-004"),
        ("Cookie", "session=cookie-secret-005"),
    ];
    for _ in 0..2 {
        let request = secrets.iter().fold(
            HttpRequest::get("https://provider.example/v1/models").header("accept", "application/json"),
            |request, (name, value)| request.header(*name, *value),
        );
        let _ = block_on(transport.send(request));
    }
    recorder.flush().unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(!raw.contains("-secret-"), "a credential reached the capture file");
    let requests = raw
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|record| record["kind"] == "request")
        .collect::<Vec<_>>();
    assert_eq!(requests.len(), 2);
    for record in &requests {
        assert_eq!(record["redaction"], "credentials");
        assert_eq!(record["headers"]["accept"], "application/json");
        for (name, _) in secrets {
            assert!(
                record["headers"][name].as_str().unwrap().starts_with("sha256:"),
                "{name} was not hashed"
            );
        }
    }
    assert_eq!(
        requests[0]["headers"], requests[1]["headers"],
        "hashes correlate requests"
    );
}
