use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, RecordingUrlOpener, ScriptedChild, ScriptedLoopback,
    ScriptedReply, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{
    CancelToken, Clock, HttpTransport, LaunchOutcome, NoEnvironment, SecretStore, Timer, Tracer,
};

use super::*;
use crate::access_policy::Target;
use crate::auth_effects::AuthEffectAccess;
use crate::authorization::Authorizer;
use crate::contract::{AuthConfig, McpTransport};
use crate::credential_store::{CredentialQuery, CredentialStore};
use crate::elicitation::Capabilities;
use crate::feature_cache::{CacheKeyInput, Capability, Freshness, SnapshotMetadata, build_cache_key};
use crate::features::tools;
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::runtime::Access;
use crate::server_runtime::catalog::{McpServerConfig, ServerState};
use crate::server_runtime::connect::BareProtocolDiagnostic;
use crate::server_runtime::connection::ConnectionControl;
use crate::server_runtime::credential_lifecycle::CredentialLifecycle;
use crate::server_runtime::published_tools::{NoReservedToolNames, ToolPublication};
use crate::server_runtime::server::NoLegacyUrlWaiters;
use crate::streamable_http::PostSeams;
use crate::tool_subscription::{FinishReason, ReaderFinish, Transport};

const ENDPOINT: &str = "https://mcp.example.com/mcp";

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

fn resource_metadata() -> ScriptedReply {
    ScriptedReply::json(
        r#"{"resource":"https://mcp.example.com/mcp",
                "authorization_servers":["https://auth.example.com"],
                "scopes_supported":["read"]}"#,
    )
}

fn server_metadata(issuer: &str) -> ScriptedReply {
    ScriptedReply::json(&format!(
        r#"{{"issuer":"{issuer}",
                "authorization_endpoint":"https://auth.example.com/authorize",
                "token_endpoint":"https://auth.example.com/token",
                "registration_endpoint":"https://auth.example.com/register",
                "revocation_endpoint":"https://auth.example.com/revoke",
                "code_challenge_methods_supported":["S256"],
                "token_endpoint_auth_methods_supported":["none"],
                "grant_types_supported":["authorization_code","refresh_token"]}}"#
    ))
}

fn registered() -> ScriptedReply {
    ScriptedReply::new(201)
        .header("content-type", "application/json")
        .body(br#"{"client_id":"client-123"}"#)
}

fn issued() -> ScriptedReply {
    ScriptedReply::json(
        r#"{"access_token":"access-1","refresh_token":"refresh-1",
                "token_type":"Bearer","expires_in":3600,"scope":"read"}"#,
    )
}

/// The state the fixed entropy encodes to, which the grant has to name.
fn expected_state() -> String {
    trogonai_harness_text::base64::encode_url_safe_no_pad(&[7_u8; 32])
}

fn granting() -> ScriptedLoopback {
    ScriptedLoopback::on_port(45_123).answering(&format!("/callback?code=grant-code&state={}", expected_state()))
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
    fn speaking(transport: ScriptedTransport) -> Self {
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

    /// The four documents an interactive run reads before a browser opens.
    fn issuing(issuer: &str) -> Self {
        Self::speaking(
            ScriptedTransport::new()
                .answering(resource_metadata())
                .answering(server_metadata(issuer))
                .answering(registered())
                .answering(issued()),
        )
    }

    fn silent() -> Self {
        Self::speaking(ScriptedTransport::new())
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
            seams: PostSeams {
                http: self.transport.as_ref(),
                clock: self.timer.clock(),
                timer: &self.timer,
            },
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

fn remote_server() -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Http,
        url: Some(ENDPOINT.to_owned()),
        ..McpServerConfig::default()
    });
    server.auth_generation = 3;
    server
}

fn metadata(scope: CacheScope) -> SnapshotMetadata {
    SnapshotMetadata {
        key: build_cache_key(CacheKeyInput {
            server_identity: "docs",
            protocol_version: "2024-11-05",
            capability: Capability::ToolsList,
            normalized_arguments: "{}",
            scope,
            auth_identity: [3_u8; 32],
        }),
        connection_generation: 1,
        catalog_generation: 1,
        fetched_at_ms: 0,
        expires_at_ms: 0,
        scope,
        freshness: Freshness::default(),
        refresh_attempt: 0,
        retry_at_ms: 0,
        content_digest: [0_u8; 32],
        subscription: None,
    }
}

fn cataloged(server: &mut McpServer, scope: CacheScope) {
    server.connection.tool_catalog.metadata = Some(metadata(scope));
    server.connection.tool_catalog.available = true;
    server.connection.tool_catalog.auth_generation = server.auth_generation;
}

struct Asked {
    opener: RecordingUrlOpener,
    loopback: ScriptedLoopback,
    retiring: bool,
}

impl Asked {
    fn granting() -> Self {
        Self {
            opener: RecordingUrlOpener::new(LaunchOutcome::Opened),
            loopback: granting(),
            retiring: false,
        }
    }

    fn asking(&self) -> InteractiveAuthentication<'_> {
        InteractiveAuthentication {
            opener: &self.opener,
            loopback: &self.loopback,
            retiring: self.retiring,
        }
    }
}

fn authenticate(
    harness: &Harness,
    server: &mut McpServer,
    held: &mut Option<SubscriptionState<'static>>,
    asked: &Asked,
) -> Result<AuthenticationResult, AuthenticateError> {
    let published = harness.publication();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, harness);
    block_on(authenticate_server(
        server,
        held,
        &mut HashSet::new(),
        harness.connect(&published, &lifecycle),
        asked.asking(),
        &NeverFinished,
    ))
}

#[test]
fn a_person_who_granted_credentials_leaves_them_on_the_server() {
    let harness = Harness::issuing("https://auth.example.com");
    let mut server = remote_server();
    server.pending_auth_challenge = Some(crate::auth_challenge::Challenge::default());
    let asked = Asked::granting();

    let outcome = authenticate(&harness, &mut server, &mut None, &asked).expect("the person granted the credentials");

    assert_eq!(outcome, AuthenticationResult::Authenticated);
    assert_eq!(
        server
            .auth_credentials
            .as_ref()
            .expect("the credentials were installed")
            .access_token
            .expose(),
        "access-1"
    );
    assert!(server.pending_auth_challenge.is_none());
    assert_eq!(server.auth_generation, 4);
    assert_eq!(asked.opener.asked().len(), 1);
}

#[test]
fn credentials_a_person_granted_are_written_down() {
    let harness = Harness::issuing("https://auth.example.com");
    let mut server = remote_server();
    let asked = Asked::granting();

    authenticate(&harness, &mut server, &mut None, &asked).expect("the exchange");

    let store = credential_store(&harness.home);
    let cancel = CancelToken::default();
    let kept = block_on(store.load(
        CredentialQuery {
            server_identity: "docs",
            endpoint: ENDPOINT,
            resource: None,
            issuer: None,
        },
        &cancel,
    ))
    .expect("the store was readable")
    .expect("the credentials were kept");
    assert_eq!(kept.access_token.expose(), "access-1");
}

#[test]
fn an_authorization_server_answering_under_another_name_is_reported_rather_than_installed() {
    let harness = Harness::issuing("https://impostor.example.com");
    let mut server = remote_server();
    let asked = Asked::granting();

    let outcome = authenticate(&harness, &mut server, &mut None, &asked).expect("the run finished");

    let AuthenticationResult::IssuerMismatch(mismatch) = outcome else {
        panic!("the issuer was not the one that was asked for");
    };
    assert_eq!(mismatch.returned, "https://impostor.example.com");
    assert!(server.auth_credentials.is_none());
}

#[test]
fn a_server_being_logged_out_of_is_not_authenticated() {
    let harness = Harness::silent();
    let mut server = remote_server();
    server.auth_logout_in_progress = true;
    let asked = Asked::granting();

    let refusal =
        authenticate(&harness, &mut server, &mut None, &asked).expect_err("the credentials are being given up");

    assert!(matches!(
        refusal,
        AuthenticateError::Publication(PublicationRefusedError::AuthorityChanged)
    ));
    assert!(harness.transport.sent().is_empty());
    assert!(asked.opener.asked().is_empty());
}

#[test]
fn a_runtime_that_is_shutting_down_publishes_nothing() {
    let harness = Harness::issuing("https://auth.example.com");
    let mut server = remote_server();
    let mut asked = Asked::granting();
    asked.retiring = true;

    let refusal =
        authenticate(&harness, &mut server, &mut None, &asked).expect_err("nothing is published while shutting down");

    assert!(matches!(
        refusal,
        AuthenticateError::Publication(PublicationRefusedError::Retiring)
    ));
    assert!(server.auth_credentials.is_none());
}

#[test]
fn a_child_process_has_no_endpoint_to_authenticate_against() {
    let harness = Harness::silent();
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    });
    let asked = Asked::granting();

    let refusal = authenticate(&harness, &mut server, &mut None, &asked)
        .expect_err("a child process authenticates against nothing");

    assert!(matches!(refusal, AuthenticateError::NotRemote));
}

#[test]
fn a_configuration_naming_an_empty_secret_variable_is_refused() {
    let harness = Harness::silent();
    let mut server = remote_server();
    server.config.auth = Some(AuthConfig {
        client_secret_env: Some("TROGONAI_TEST_SECRET".to_owned()),
        ..AuthConfig::default()
    });
    let asked = Asked::granting();

    let refusal = authenticate(&harness, &mut server, &mut None, &asked).expect_err("the environment holds no secret");

    assert!(matches!(
        refusal,
        AuthenticateError::ClientSecretMissing(name) if name == "TROGONAI_TEST_SECRET"
    ));
    assert!(harness.transport.sent().is_empty());
}

#[test]
fn a_catalog_anybody_may_be_served_makes_the_server_ready_again() {
    let harness = Harness::issuing("https://auth.example.com");
    let mut server = remote_server();
    cataloged(&mut server, CacheScope::Public);
    let asked = Asked::granting();

    authenticate(&harness, &mut server, &mut None, &asked).expect("the exchange");

    assert_eq!(server.state, ServerState::Ready);
}

#[test]
fn a_catalog_that_belonged_to_somebody_else_leaves_the_server_where_it_was() {
    let harness = Harness::issuing("https://auth.example.com");
    let mut server = remote_server();
    cataloged(&mut server, CacheScope::Private);
    let asked = Asked::granting();

    authenticate(&harness, &mut server, &mut None, &asked).expect("the exchange");

    assert_eq!(server.state, ServerState::Disconnected);
}

#[test]
fn a_subscription_refused_before_is_opened_again_once_the_credentials_are_settled() {
    let harness = Harness::issuing("https://auth.example.com");
    let mut server = remote_server();
    let asked = Asked::granting();
    let mut state = SubscriptionState::new(Transport::ModernStdio, 1, Vec::new());
    state.finish(FinishReason::AuthenticationRequired);
    let mut held = Some(state);

    authenticate(&harness, &mut server, &mut held, &asked).expect("the exchange");

    assert!(held.is_none());
}

#[test]
fn a_browser_that_would_not_open_leaves_the_server_holding_nothing() {
    let harness = Harness::issuing("https://auth.example.com");
    let mut server = remote_server();
    let asked = Asked {
        opener: RecordingUrlOpener::new(LaunchOutcome::Unsupported),
        loopback: granting(),
        retiring: false,
    };

    let refusal = authenticate(&harness, &mut server, &mut None, &asked).expect_err("no browser was opened");

    assert!(matches!(refusal, AuthenticateError::Authorization(_)));
    assert!(server.auth_credentials.is_none());
}
