use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedChild, ScriptedReply, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, Command, HttpTransport, NoEnvironment, SecretStore, Timer};
use trogonai_harness_types::Credential;

use super::*;
use crate::access_policy::Target;
use crate::authorization::Authorizer;
use crate::credential_store::CredentialStore;
use crate::credentials::Credentials;
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::runtime::Access;
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::server::NoLegacyUrlWaiters;
use crate::streamable_http::PROTOCOL_VERSION;

const ENDPOINT: &str = "https://example.test/mcp";
const DEADLINE_MS: i64 = 1_000;
const ANSWER: &str = r#"{"jsonrpc":"2.0","id":7,"result":{"contents":[]}}"#;

fn asking() -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":7,"method":"resources/read","params":{{"_meta":{{"io.modelcontextprotocol/protocolVersion":"{PROTOCOL_VERSION}","io.modelcontextprotocol/clientInfo":{{"name":"trogonai","version":"1"}},"io.modelcontextprotocol/clientCapabilities":{{}}}}}}}}"#
    )
}

struct OpenGuard;

#[async_trait::async_trait(?Send)]
impl PrecommitGuard for &OpenGuard {
    type Error = &'static str;

    async fn acquire(&self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn release(&self) {}
}

fn unguarded() -> Option<&'static mut TransportPrecommit<&'static OpenGuard>> {
    None
}

struct Harness {
    asking: String,
    transport: Arc<ScriptedTransport>,
    timer: FixedTimer,
    cancelled: AtomicBool,
    home: Arc<MemoryPrivateDir>,
    cancel: CancelToken,
    waiters: NoLegacyUrlWaiters,
}

impl Harness {
    fn scripted(transport: ScriptedTransport) -> Self {
        Self {
            asking: asking(),
            transport: Arc::new(transport),
            timer: FixedTimer::on(FixedClock::new()),
            cancelled: AtomicBool::new(false),
            home: MemoryPrivateDir::new(),
            cancel: CancelToken::default(),
            waiters: NoLegacyUrlWaiters,
        }
    }

    fn seams(&self) -> PostSeams<'_> {
        PostSeams {
            http: self.transport.as_ref(),
            clock: self.timer.clock(),
            timer: &self.timer,
        }
    }

    fn request<'call>(&'call self, lifecycle: &'call CredentialLifecycle<'call>) -> FeatureRequest<'call> {
        FeatureRequest {
            request_id: 7,
            body: &self.asking,
            seams: self.seams(),
            control: OperationControl::until(DEADLINE_MS, Some(&self.cancelled)),
            lifecycle,
            access: AuthEffectAccess {
                access: Access::Unrestricted,
                runtime_generation: 1,
                target: Target::ToolServer("docs"),
            },
            environment: &NoEnvironment,
            elicitation: None,
            host: None,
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

fn lifecycle<'call>(
    authorizer: &'call Authorizer,
    store: &'call CredentialStore,
    harness: &'call Harness,
) -> CredentialLifecycle<'call> {
    CredentialLifecycle {
        authorizer,
        store,
        waiters: &harness.waiters,
        cancel: &harness.cancel,
        budget: Duration::from_secs(5),
    }
}

fn credentials(token: &str) -> Credentials {
    Credentials {
        endpoint: ENDPOINT.to_owned(),
        resource: ENDPOINT.to_owned(),
        issuer: "https://auth.example.com".to_owned(),
        client_id: Some("client-123".to_owned()),
        client_secret: None,
        access_token: Credential::new(token).expect("a token"),
        refresh_token: None,
        scope: "read".to_owned(),
        token_type: "Bearer".to_owned(),
        token_endpoint_auth_method: "none".to_owned(),
        expires_at_ms: 3_600_000,
        authorization_endpoint: Some("https://auth.example.com/authorize".to_owned()),
        token_endpoint: "https://auth.example.com/token".to_owned(),
        revocation_endpoint: None,
    }
}

fn remote() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Http,
        url: Some(ENDPOINT.to_owned()),
        ..McpServerConfig::default()
    })
}

fn child_server() -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    });
    server.stdio_protocol = StdioProtocol::Modern;
    server
}

#[test]
fn a_child_process_answers_the_request_it_was_given() {
    let harness = Harness::scripted(ScriptedTransport::new());
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let child = ScriptedChild::new().saying(format!("{ANSWER}\n"));
    let dispatcher =
        block_on(Dispatcher::start(&child, Command::new("server"), 1, 64 * 1024)).expect("the scripted child starts");
    let mut server = child_server();
    server.connection.transport = ServerTransport::Stdio(Box::new(dispatcher));

    let response = block_on(send_feature_request(
        &mut server,
        harness.request(&lifecycle),
        unguarded(),
    ))
    .expect("the child answered");

    assert_eq!(response.body, ANSWER);
    assert!(response.auth_identity.is_none());
    assert!(!response.has_legacy_terminal());
    drop(response);
    assert!(matches!(server.connection.transport, ServerTransport::Stdio(_)));
}

#[test]
fn a_child_process_that_is_gone_has_nothing_to_ask() {
    let harness = Harness::scripted(ScriptedTransport::new());
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = child_server();

    let refusal = block_on(send_feature_request(
        &mut server,
        harness.request(&lifecycle),
        unguarded(),
    ))
    .expect_err("there is nothing to ask");

    assert!(matches!(
        refusal,
        FeatureRequestError::Request(RequestError::ConnectionClosed)
    ));
}

#[test]
fn a_remote_with_nothing_open_is_posted_to() {
    let harness = Harness::scripted(
        ScriptedTransport::new().answering(
            ScriptedReply::new(200)
                .header("content-type", "application/json")
                .body(ANSWER.as_bytes()),
        ),
    );
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = remote();
    server.auth_credentials = Some(credentials("access-1"));

    let response = block_on(send_feature_request(
        &mut server,
        harness.request(&lifecycle),
        unguarded(),
    ))
    .expect("the remote answered");

    assert_eq!(response.body, ANSWER);
    assert!(response.auth_identity.is_some());
    assert_eq!(harness.transport.sent().len(), 1);
}

#[test]
fn an_event_stream_server_with_nothing_open_has_nothing_to_ask() {
    let harness = Harness::scripted(ScriptedTransport::new());
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Sse,
        url: Some(ENDPOINT.to_owned()),
        ..McpServerConfig::default()
    });

    let refusal = block_on(send_feature_request(
        &mut server,
        harness.request(&lifecycle),
        unguarded(),
    ))
    .expect_err("there is nothing to ask");

    assert!(matches!(
        refusal,
        FeatureRequestError::Request(RequestError::ConnectionClosed)
    ));
}
