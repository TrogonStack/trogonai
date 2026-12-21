use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use futures_executor::block_on;
use serde_json::Value;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedReply, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, HttpTransport, NoEnvironment, SecretStore, Timer};

use super::*;
use crate::authorization::Authorizer;
use crate::contract::NotificationSink;
use crate::credential_store::CredentialStore;
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::server::NoLegacyUrlWaiters;
use crate::stdio::Deadline;
use crate::streamable_http::PROTOCOL_VERSION;

const ENDPOINT: &str = "https://example.test/mcp";

fn listen_body() -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"subscriptions/listen","params":{{"_meta":{{"io.modelcontextprotocol/protocolVersion":"{PROTOCOL_VERSION}","io.modelcontextprotocol/clientInfo":{{"name":"trogonai","version":"1"}},"io.modelcontextprotocol/clientCapabilities":{{}}}}}}}}"#
    )
}

#[derive(Default)]
struct Heard {
    notifications: RefCell<Vec<String>>,
}

impl NotificationSink for Heard {
    fn notify(&self, notification: &Value) {
        self.notifications.borrow_mut().push(notification.to_string());
    }
}

struct Harness {
    transport: Arc<ScriptedTransport>,
    timer: FixedTimer,
    home: Arc<MemoryPrivateDir>,
    cancel: CancelToken,
    waiters: NoLegacyUrlWaiters,
    cancelled: AtomicBool,
}

impl Harness {
    fn answering(reply: ScriptedReply) -> Self {
        Self {
            transport: Arc::new(ScriptedTransport::new().answering(reply)),
            timer: FixedTimer::on(FixedClock::new()),
            home: MemoryPrivateDir::new(),
            cancel: CancelToken::default(),
            waiters: NoLegacyUrlWaiters,
            cancelled: AtomicBool::new(false),
        }
    }

    fn seams(&self) -> PostSeams<'_> {
        PostSeams {
            http: self.transport.as_ref(),
            clock: self.timer.clock(),
            timer: &self.timer,
        }
    }
}

fn authorizer(http: &Arc<ScriptedTransport>) -> Authorizer {
    let clock = FixedClock::new();
    Authorizer::new(
        Arc::clone(http) as Arc<dyn HttpTransport>,
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        Arc::new(FixedTimer::on(clock)) as Arc<dyn Timer>,
        Arc::new(FixedEntropy::repeating([7])),
    )
}

fn credential_store(home: &Arc<MemoryPrivateDir>) -> CredentialStore {
    let clock = FixedClock::new();
    CredentialStore::new(
        PrivateStore::new(Arc::clone(home) as Arc<dyn PrivateDirHandle>),
        Arc::new(MemorySecretStore::new().disabled()) as Arc<dyn SecretStore>,
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        Arc::new(FixedTimer::on(clock)) as Arc<dyn Timer>,
    )
}

fn answered(body: &str) -> ScriptedReply {
    ScriptedReply::new(200)
        .header("content-type", "application/json")
        .body(body.as_bytes())
}

fn streamed(body: &str) -> ScriptedReply {
    ScriptedReply::new(200)
        .header("content-type", "text/event-stream")
        .body(body.as_bytes())
}

fn subscribed() -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Http,
        url: Some(ENDPOINT.to_owned()),
        ..McpServerConfig::default()
    });
    server.connection_generation = 4;
    server.connection.negotiated_protocol_version = MODERN_PROTOCOL_VERSION.to_owned();
    server
}

fn listened(
    harness: &Harness,
    server: &mut McpServer,
    heard: &Heard,
    server_name: &str,
    connection_generation: u64,
) -> Result<String, ListenerRefusalError> {
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &harness.waiters,
        cancel: &harness.cancel,
        budget: Duration::from_secs(5),
    };
    let listener = ModernHttpListener::over(server, harness.seams(), &lifecycle, &NoEnvironment);
    let body = listen_body();
    block_on(listener.listen(HttpListen {
        server_name,
        connection_generation,
        request_body: &body,
        notifications: heard,
        deadline: Deadline::after(harness.timer.clock(), Duration::from_secs(30)),
        cancel_flag: &harness.cancelled,
    }))
}

#[test]
fn a_listen_on_the_connection_it_names_is_carried_out() {
    let harness = Harness::answering(answered(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
    let mut server = subscribed();
    let heard = Heard::default();

    let body = listened(&harness, &mut server, &heard, "docs", 4).expect("the server answers the listen");

    assert_eq!(body, r#"{"jsonrpc":"2.0","id":1,"result":{}}"#);
    assert_eq!(harness.transport.sent().len(), 1);
}

#[test]
fn everything_the_server_says_while_the_listen_is_open_reaches_the_subscription() {
    let stream = concat!(
        "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\n",
        "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n",
    );
    let harness = Harness::answering(streamed(stream));
    let mut server = subscribed();
    let heard = Heard::default();

    listened(&harness, &mut server, &heard, "docs", 4).expect("the stream ends in an answer");

    assert_eq!(heard.notifications.borrow().len(), 1);
}

#[test]
fn a_listen_for_a_connection_that_has_since_been_replaced_asks_for_nothing() {
    let harness = Harness::answering(answered(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
    let mut server = subscribed();
    let heard = Heard::default();

    let refusal = listened(&harness, &mut server, &heard, "docs", 3).expect_err("the connection it named is gone");

    assert!(matches!(refusal, ListenerRefusalError::Refused { .. }));
    assert!(harness.transport.sent().is_empty());
}

#[test]
fn a_listen_for_somebody_elses_server_asks_for_nothing() {
    let harness = Harness::answering(answered(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
    let mut server = subscribed();
    let heard = Heard::default();

    let refusal = listened(&harness, &mut server, &heard, "notes", 4).expect_err("this listener speaks for one server");

    assert!(matches!(refusal, ListenerRefusalError::Refused { .. }));
    assert!(harness.transport.sent().is_empty());
}

#[test]
fn a_server_on_the_older_revision_carries_no_listener() {
    let harness = Harness::answering(answered(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
    let mut server = subscribed();
    server.connection.negotiated_protocol_version = "2024-11-05".to_owned();
    let heard = Heard::default();

    let refusal =
        listened(&harness, &mut server, &heard, "docs", 4).expect_err("the older revision has no listen request");

    assert!(matches!(refusal, ListenerRefusalError::Refused { .. }));
    assert!(harness.transport.sent().is_empty());
}

#[test]
fn a_child_process_carries_no_http_listener() {
    let harness = Harness::answering(answered(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
    let mut server = subscribed();
    server.config.transport = McpTransport::Stdio;
    let heard = Heard::default();

    let refusal =
        listened(&harness, &mut server, &heard, "docs", 4).expect_err("a child process is not listened to over HTTP");

    assert!(matches!(refusal, ListenerRefusalError::Refused { .. }));
    assert!(harness.transport.sent().is_empty());
}

#[test]
fn the_server_is_handed_back_once_nothing_is_listening_on_it() {
    let harness = Harness::answering(answered(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
    let mut server = subscribed();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &harness.waiters,
        cancel: &harness.cancel,
        budget: Duration::from_secs(5),
    };
    let listener = ModernHttpListener::over(&mut server, harness.seams(), &lifecycle, &NoEnvironment);

    let handed_back = listener.into_server().expect("no listen is in flight");

    assert_eq!(handed_back.config.name, "docs");
}
