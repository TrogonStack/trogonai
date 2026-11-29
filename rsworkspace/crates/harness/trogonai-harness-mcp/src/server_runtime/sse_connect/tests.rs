use std::sync::{Arc, Mutex};

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedReply, ScriptedTransport};
use trogonai_harness_host::{HttpError, HttpRequest, HttpResponse, HttpTransport, NoEnvironment, Tracer};

use super::*;
use crate::access_policy::Target;
use crate::contract::McpTransport;
use crate::runtime::Access;
use crate::server_runtime::catalog::{McpServerConfig, ServerState};
use crate::server_runtime::published_tools::NoReservedToolNames;
use crate::server_runtime::server::NoLegacyUrlWaiters;
use crate::tool_subscription::ReaderFinish;

const STREAM: &str = "https://example.test/sse";

const ENDPOINT_EVENT: &str = "event: endpoint\ndata: https://example.test/messages\n\n";

const HANDSHAKE: &str = "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2024-11-05\",\"capabilities\":{\"tools\":{\"listChanged\":true}},\"serverInfo\":{\"name\":\"docs server\",\"version\":\"9.1\"},\"instructions\":\"ask about invoices\"}}\n\n";

const CATALOG: &str = "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"read\",\"inputSchema\":{\"type\":\"object\"}}]}}\n\n";

const REFUSAL: &str = "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{\"code\":-32601,\"message\":\"no tools\"}}\n\n";

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

/// A server that answers the first request with an event stream delivered
/// one chunk at a time, and takes every posted message afterwards.
///
/// The scripted transport hands a whole body over in one chunk, which would
/// deliver every answer before the requests they belong to had been sent.
/// A stream that gives up one chunk per read is what the transport is
/// written against.
#[derive(Default)]
struct Streaming {
    chunks: Mutex<Vec<&'static str>>,
    opened: Mutex<bool>,
    posted: Mutex<Vec<String>>,
}

impl Streaming {
    fn saying(chunks: &[&'static str]) -> Self {
        Self {
            chunks: Mutex::new(chunks.to_vec()),
            opened: Mutex::new(false),
            posted: Mutex::new(Vec::new()),
        }
    }

    fn posted(&self) -> Vec<String> {
        self.posted.lock().expect("the recorder is not poisoned").clone()
    }
}

#[async_trait::async_trait]
impl HttpTransport for Streaming {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let mut opened = self.opened.lock().expect("the recorder is not poisoned");
        if *opened {
            self.posted
                .lock()
                .expect("the recorder is not poisoned")
                .push(String::from_utf8_lossy(request.body.as_deref().unwrap_or_default()).into_owned());
            return Ok(HttpResponse {
                status: 202,
                headers: std::collections::BTreeMap::new(),
                body: Box::pin(futures_util::stream::empty()),
            });
        }
        *opened = true;
        let chunks = std::mem::take(&mut *self.chunks.lock().expect("the recorder is not poisoned"));
        let items: Vec<Result<_, HttpError>> = chunks.into_iter().map(|chunk| Ok(chunk.into())).collect();
        let mut headers = std::collections::BTreeMap::new();
        headers.insert("content-type".to_owned(), "text/event-stream".to_owned());
        Ok(HttpResponse {
            status: 200,
            headers,
            body: Box::pin(futures_util::stream::iter(items)),
        })
    }
}

fn remote() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Sse,
        url: Some(STREAM.to_owned()),
        ..McpServerConfig::default()
    })
}

struct Harness {
    transport: Arc<dyn HttpTransport>,
    timer: FixedTimer,
    waiters: NoLegacyUrlWaiters,
    reserved: NoReservedToolNames,
    tracer: Tracer,
    limits: tools::Limits,
}

impl Harness {
    fn over(transport: Arc<dyn HttpTransport>) -> Self {
        Self {
            transport,
            timer: FixedTimer::on(FixedClock::new()),
            waiters: NoLegacyUrlWaiters,
            reserved: NoReservedToolNames,
            tracer: Tracer::disabled(),
            limits: tools::Limits::default(),
        }
    }

    fn publication(&self) -> ToolPublication<'_> {
        ToolPublication {
            server_name: "docs",
            server_instructions: None,
            transport: McpTransport::Sse,
            protocol: StdioProtocol::Unselected,
            reserved: &self.reserved,
            tracer: &self.tracer,
        }
    }

    fn handshake<'call>(&'call self, publication: &'call ToolPublication<'call>) -> SseHandshake<'call> {
        SseHandshake {
            publication,
            seams: PostSeams {
                http: self.transport.as_ref(),
                clock: self.timer.clock(),
                timer: &self.timer,
            },
            control: ConnectionControl::default(),
            access: AuthEffectAccess {
                access: Access::Unrestricted,
                runtime_generation: 0,
                target: Target::ToolServer("docs"),
            },
            waiters: &self.waiters,
            environment: &NoEnvironment,
            app_version: "1.2.3",
            limits: &self.limits,
        }
    }
}

#[test]
fn a_server_that_names_its_endpoint_is_left_ready_with_its_catalog() {
    let stream = Arc::new(Streaming::saying(&[ENDPOINT_EVENT, HANDSHAKE, CATALOG]));
    let harness = Harness::over(Arc::clone(&stream) as Arc<dyn HttpTransport>);
    let published = harness.publication();
    let mut server = remote();
    let mut claimed = HashSet::new();

    let subscription = block_on(connect_server_sse(
        &mut server,
        &mut claimed,
        harness.handshake(&published),
        &NeverFinished,
    ))
    .expect("the stream carries every answer");

    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(server.connection.negotiated_protocol_version, SSE_PROTOCOL_VERSION,);
    assert_eq!(server.connection.negotiated_server_name.as_deref(), Some("docs server"),);
    assert_eq!(server.connection.instructions.as_deref(), Some("ask about invoices"),);
    assert!(matches!(server.connection.transport, ServerTransport::LegacySse(_),));
    assert_eq!(claimed.len(), 1);
    assert!(subscription.is_some());
    assert_eq!(server.http_next_request_id, 3);
}

#[test]
fn the_handshake_is_followed_by_the_notification_that_says_it_is_done() {
    let stream = Arc::new(Streaming::saying(&[ENDPOINT_EVENT, HANDSHAKE, CATALOG]));
    let harness = Harness::over(Arc::clone(&stream) as Arc<dyn HttpTransport>);
    let published = harness.publication();
    let mut server = remote();
    let mut claimed = HashSet::new();

    block_on(connect_server_sse(
        &mut server,
        &mut claimed,
        harness.handshake(&published),
        &NeverFinished,
    ))
    .expect("the stream carries every answer");

    let posted = stream.posted();
    assert_eq!(posted.len(), 3);
    assert!(posted[0].contains("\"method\":\"initialize\""));
    assert_eq!(posted[1], INITIALIZED_NOTIFICATION);
    assert!(posted[2].contains("\"method\":\"tools/list\""));
}

#[test]
fn a_stream_that_wants_credentials_is_left_holding_the_challenge() {
    let transport = Arc::new(
        ScriptedTransport::new().answering(ScriptedReply::new(401).header("www-authenticate", "Bearer realm=\"docs\"")),
    );
    let harness = Harness::over(transport as Arc<dyn HttpTransport>);
    let published = harness.publication();
    let mut server = remote();
    let mut claimed = HashSet::new();

    let error = block_on(connect_server_sse(
        &mut server,
        &mut claimed,
        harness.handshake(&published),
        &NeverFinished,
    ))
    .expect_err("a refusal is not a stream");

    assert!(matches!(
        error,
        SseConnectError::Transport(HttpSseError::McpAuthenticationRequired { .. }),
    ));
    assert!(server.has_challenge());
    assert!(claimed.is_empty());
}

#[test]
fn a_server_that_will_not_list_its_tools_leaves_nothing_connected() {
    let stream = Arc::new(Streaming::saying(&[ENDPOINT_EVENT, HANDSHAKE, REFUSAL]));
    let harness = Harness::over(Arc::clone(&stream) as Arc<dyn HttpTransport>);
    let published = harness.publication();
    let mut server = remote();
    let mut claimed = HashSet::new();

    let error = block_on(connect_server_sse(
        &mut server,
        &mut claimed,
        harness.handshake(&published),
        &NeverFinished,
    ))
    .expect_err("a refusal is not a catalog");

    assert!(matches!(error, SseConnectError::Catalog(_)));
    assert!(matches!(server.connection.transport, ServerTransport::Detached,));
    assert!(claimed.is_empty());
}
