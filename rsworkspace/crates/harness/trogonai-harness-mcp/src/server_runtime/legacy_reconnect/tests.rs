use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedChild, ScriptedReply, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, HttpTransport, NoEnvironment, SecretStore, Timer, Tracer};

use super::*;
use crate::access_policy::Target;
use crate::auth_effects::AuthEffectAccess;
use crate::authorization::Authorizer;
use crate::contract::McpTransport;
use crate::credential_store::CredentialStore;
use crate::credentials::Credentials;
use crate::elicitation::Capabilities;
use crate::features::tools;
use crate::legacy_streamable_http::{Control as LegacyControl, InitializeOptions, initialize};
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::runtime::Access;
use crate::server_runtime::catalog::{McpServerConfig, ServerState};
use crate::server_runtime::connect::BareProtocolDiagnostic;
use crate::server_runtime::connection::ConnectionControl;
use crate::server_runtime::credential_lifecycle::CredentialLifecycle;
use crate::server_runtime::published_tools::{NoReservedToolNames, ToolPublication};
use crate::server_runtime::server::NoLegacyUrlWaiters;
use crate::streamable_http::{PostSeams, ResponseLimits};
use crate::tool_subscription::ReaderFinish;
use trogonai_harness_types::Credential;

const ENDPOINT: &str = "https://example.test/mcp";

const HANDSHAKE: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{"listChanged":true}},"serverInfo":{"name":"docs server","version":"9.1"}}}"#;

const CATALOG: &str =
    r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

fn answered(body: &str) -> ScriptedReply {
    ScriptedReply::new(200)
        .header("content-type", "application/json")
        .body(body.as_bytes())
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

struct Harness {
    transport: Arc<ScriptedTransport>,
    timer: FixedTimer,
    home: Arc<MemoryPrivateDir>,
    cancel: CancelToken,
    waiters: NoLegacyUrlWaiters,
    reserved: NoReservedToolNames,
    attach: ScriptedChild,
    diagnostic: BareProtocolDiagnostic,
    tracer: Tracer,
    limits: tools::Limits,
}

impl Harness {
    fn scripted(transport: ScriptedTransport) -> Self {
        Self {
            transport: Arc::new(transport),
            timer: FixedTimer::on(FixedClock::new()),
            home: MemoryPrivateDir::new(),
            cancel: CancelToken::default(),
            waiters: NoLegacyUrlWaiters,
            reserved: NoReservedToolNames,
            attach: ScriptedChild::new(),
            diagnostic: BareProtocolDiagnostic,
            tracer: Tracer::disabled(),
            limits: tools::Limits::default(),
        }
    }

    fn seams(&self) -> PostSeams<'_> {
        PostSeams {
            http: self.transport.as_ref(),
            clock: self.timer.clock(),
            timer: &self.timer,
        }
    }

    fn publication(&self) -> ToolPublication<'_> {
        ToolPublication {
            server_name: "docs",
            server_instructions: None,
            transport: McpTransport::Http,
            protocol: StdioProtocol::Modern,
            reserved: &self.reserved,
            tracer: &self.tracer,
        }
    }

    fn connect<'call>(
        &'call self,
        publication: &'call ToolPublication<'call>,
        lifecycle: &'call CredentialLifecycle<'call>,
    ) -> ServerConnect<'call> {
        ServerConnect {
            publication,
            attach: &self.attach,
            seams: self.seams(),
            control: ConnectionControl::default(),
            lifecycle,
            access: AuthEffectAccess {
                access: Access::Unrestricted,
                runtime_generation: 0,
                target: Target::ToolServer("docs"),
            },
            waiters: &self.waiters,
            environment: &NoEnvironment,
            app_version: "1.2.3",
            limits: &self.limits,
            elicitation: Capabilities::default(),
            diagnostic: &self.diagnostic,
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

fn remote() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Http,
        url: Some(ENDPOINT.to_owned()),
        ..McpServerConfig::default()
    })
}

fn opened(harness: &Harness) -> crate::legacy_streamable_http::Client {
    block_on(initialize(
        harness.seams(),
        InitializeOptions {
            url: ENDPOINT,
            static_headers: &[],
            request_body: r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
            request_id: 1,
            limits: ResponseLimits {
                max_response_bytes: 64 * 1024,
                max_event_bytes: 8 * 1024,
            },
            control: LegacyControl::until(1_000),
        },
    ))
    .expect("the handshake succeeds")
    .client
}

#[test]
fn a_server_holding_nothing_open_has_no_connection_to_replace() {
    let harness = Harness::scripted(ScriptedTransport::new());
    let published = harness.publication();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = remote();
    let mut claimed = HashSet::new();

    let subscription = block_on(reconnect_legacy(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle),
        Reconnect::Always,
        &NeverFinished,
    ))
    .expect("there was nothing to do");

    assert!(subscription.is_none());
    assert_eq!(server.state, ServerState::Disconnected);
}

#[test]
fn a_connection_presenting_what_it_should_is_left_where_it_is() {
    let harness = Harness::scripted(ScriptedTransport::new().answering(ScriptedReply::json(HANDSHAKE)));
    let published = harness.publication();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let client = opened(&harness);
    let mut server = remote();
    server.connection.transport = ServerTransport::LegacyHttp(Box::new(client));
    server.connection_generation = 4;
    let mut claimed = HashSet::new();

    let subscription = block_on(reconnect_legacy(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle),
        Reconnect::WhenCredentialsChanged,
        &NeverFinished,
    ))
    .expect("nothing needed replacing");

    assert!(subscription.is_none());
    assert_eq!(server.connection_generation, 4);
}

#[test]
fn a_server_holding_nothing_open_has_no_expired_session_to_reinitialize() {
    let harness = Harness::scripted(ScriptedTransport::new());
    let published = harness.publication();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = remote();
    let mut claimed = HashSet::new();

    let subscription = block_on(recover_legacy_http_session(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle),
        &NeverFinished,
    ))
    .expect("there was nothing to do");

    assert!(subscription.is_none());
    assert_eq!(server.state, ServerState::Disconnected);
}

#[test]
fn an_expired_session_is_replaced_by_one_speaking_the_same_revision() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(ScriptedReply::json(HANDSHAKE))
            .answering(answered(HANDSHAKE))
            .answering(ScriptedReply::new(202))
            .answering(answered(CATALOG)),
    );
    let published = harness.publication();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let client = opened(&harness);
    let expired = client.version();
    let mut server = remote();
    server.connection.transport = ServerTransport::LegacyHttp(Box::new(client));
    server.connection_generation = 4;
    let mut claimed = HashSet::new();

    let subscription = block_on(recover_legacy_http_session(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle),
        &NeverFinished,
    ))
    .expect("the server answered the new handshake");

    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(server.connection_generation, 5);
    assert_eq!(
        server
            .connection
            .transport
            .legacy_http()
            .expect("a replacement connection")
            .version(),
        expired
    );
    assert!(subscription.is_some());
}

#[test]
fn a_connection_holding_credentials_that_have_moved_on_is_opened_again() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(ScriptedReply::json(HANDSHAKE))
            .answering(answered(HANDSHAKE))
            .answering(ScriptedReply::new(202))
            .answering(answered(CATALOG)),
    );
    let published = harness.publication();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let client = opened(&harness);
    let mut server = remote();
    server.connection.transport = ServerTransport::LegacyHttp(Box::new(client));
    server.auth_credentials = Some(credentials("access-1"));
    server.connection_generation = 4;
    let mut claimed = HashSet::new();

    let subscription = block_on(reconnect_legacy(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle),
        Reconnect::WhenCredentialsChanged,
        &NeverFinished,
    ))
    .expect("the server answered the new handshake");

    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(server.connection_generation, 5);
    assert!(matches!(server.connection.transport, ServerTransport::LegacyHttp(_)));
    assert!(subscription.is_some());
}
