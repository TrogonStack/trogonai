use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, OfflineTransport, ScriptedChild,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{
    Attached, CancelToken, Clock, Command, HttpTransport, NoEnvironment, ProcessAttach, ProcessError, SecretStore,
    Timer, Tracer,
};

use super::*;
use crate::access_policy::Target;
use crate::auth_effects::AuthEffectAccess;
use crate::authorization::Authorizer;
use crate::contract::McpTransport;
use crate::credential_store::CredentialStore;
use crate::elicitation::Capabilities;
use crate::features::tools;
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::runtime::Access;
use crate::server_runtime::catalog::{McpServerConfig, ServerState};
use crate::server_runtime::connect::BareProtocolDiagnostic;
use crate::server_runtime::connection::ConnectionControl;
use crate::server_runtime::credential_lifecycle::CredentialLifecycle;
use crate::server_runtime::published_tools::{NoReservedToolNames, ToolPublication};
use crate::server_runtime::server::{NoLegacyUrlWaiters, ServerTransport};
use crate::stdio_dispatcher::{Dispatcher, DispatcherSeams};
use crate::streamable_http::PostSeams;
use crate::tool_subscription::ReaderFinish;

const DESCRIBED_MODERN: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"docs server","version":"9.1"}}}"#;

const DESCRIBED_NOTHING_TROGONAI_SPEAKS: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["1999-01-01"],"capabilities":{}}}"#;

const CATALOG: &str =
    r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

/// A host that starts a fresh child for every attempt.
struct Runs {
    scripts: Mutex<VecDeque<ScriptedChild>>,
}

impl Runs {
    fn answering(frames: &[&[&str]]) -> Self {
        let scripts = frames
            .iter()
            .map(|run| {
                let mut child = ScriptedChild::new();
                for frame in *run {
                    child = child.saying(format!("{frame}\n"));
                }
                child
            })
            .collect();
        Self {
            scripts: Mutex::new(scripts),
        }
    }

    fn nothing() -> Self {
        Self::answering(&[])
    }
}

#[async_trait::async_trait]
impl ProcessAttach for Runs {
    async fn attach(&self, command: Command) -> Result<Attached, ProcessError> {
        let child = self
            .scripts
            .lock()
            .expect("no test holds this twice")
            .pop_front()
            .unwrap_or_default();
        child.attach(command).await
    }
}

struct Harness {
    http: Arc<dyn HttpTransport>,
    timer: FixedTimer,
    authorizer: Authorizer,
    store: CredentialStore,
    cancel: CancelToken,
    waiters: NoLegacyUrlWaiters,
    reserved: NoReservedToolNames,
    tracer: Tracer,
    limits: tools::Limits,
    diagnostic: BareProtocolDiagnostic,
}

impl Harness {
    fn offline() -> Self {
        let http = Arc::new(OfflineTransport) as Arc<dyn HttpTransport>;
        let clock = FixedClock::new();
        let home = MemoryPrivateDir::new();
        Self {
            authorizer: Authorizer::new(
                Arc::clone(&http),
                Arc::new(clock.clone()) as Arc<dyn Clock>,
                Arc::new(FixedTimer::on(clock.clone())) as Arc<dyn Timer>,
                Arc::new(FixedEntropy::repeating([7])),
            ),
            store: CredentialStore::new(
                PrivateStore::new(home as Arc<dyn PrivateDirHandle>),
                Arc::new(MemorySecretStore::new().disabled()) as Arc<dyn SecretStore>,
                Arc::new(clock.clone()) as Arc<dyn Clock>,
                Arc::new(FixedTimer::on(clock.clone())) as Arc<dyn Timer>,
            ),
            http,
            timer: FixedTimer::on(clock),
            cancel: CancelToken::default(),
            waiters: NoLegacyUrlWaiters,
            reserved: NoReservedToolNames,
            tracer: Tracer::disabled(),
            limits: tools::Limits::default(),
            diagnostic: BareProtocolDiagnostic,
        }
    }

    fn lifecycle(&self) -> CredentialLifecycle<'_> {
        CredentialLifecycle {
            authorizer: &self.authorizer,
            store: &self.store,
            waiters: &self.waiters,
            cancel: &self.cancel,
            budget: Duration::from_secs(5),
        }
    }

    fn publication(&self) -> ToolPublication<'_> {
        ToolPublication {
            server_name: "docs",
            server_instructions: None,
            transport: McpTransport::Stdio,
            protocol: StdioProtocol::Unselected,
            reserved: &self.reserved,
            tracer: &self.tracer,
        }
    }

    fn connect<'call>(
        &'call self,
        publication: &'call ToolPublication<'call>,
        lifecycle: &'call CredentialLifecycle<'call>,
        attach: &'call dyn ProcessAttach,
        access: Access<'call>,
    ) -> ServerConnect<'call> {
        ServerConnect {
            publication,
            attach,
            seams: PostSeams {
                http: self.http.as_ref(),
                clock: self.timer.clock(),
                timer: &self.timer,
            },
            control: ConnectionControl::default(),
            lifecycle,
            access: AuthEffectAccess {
                access,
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

fn child_server() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        command: Some("server".to_owned()),
        ..McpServerConfig::default()
    })
}

fn remote_server() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Http,
        url: Some("https://example.test/mcp".to_owned()),
        ..McpServerConfig::default()
    })
}

fn running(server: &mut McpServer, generation: u64) {
    let child = ScriptedChild::new();
    let dispatcher = block_on(Dispatcher::start(&child, Command::new("server"), generation, 64 * 1024))
        .expect("the scripted child starts");
    server.connection.transport = ServerTransport::Stdio(Box::new(dispatcher));
}

fn stopped(harness: &Harness, server: &mut McpServer, generation: u64) {
    running(server, generation);
    let seams = DispatcherSeams {
        clock: harness.timer.clock(),
        timer: &harness.timer,
    };
    let dispatcher = server
        .connection
        .transport
        .stdio_mut()
        .expect("the child was just attached");
    block_on(dispatcher.shutdown(seams));
}

#[test]
fn a_failure_somebody_else_already_recovered_from_is_left_alone() {
    let runs = Runs::nothing();
    let harness = Harness::offline();
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    server.last_recovery_generation = 5;
    let mut claimed = HashSet::new();

    let recovery = block_on(recover_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs, Access::Unrestricted),
        5,
        &NeverFinished,
    ))
    .expect("a failure already dealt with is not an error");

    assert!(matches!(recovery, ServerRecovery::AlreadyRecovered));
    assert_eq!(server.restart_attempts, 0);
}

#[test]
fn a_failure_on_a_connection_that_has_since_been_replaced_is_left_alone() {
    let runs = Runs::nothing();
    let harness = Harness::offline();
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    running(&mut server, 2);
    let mut claimed = HashSet::new();

    let recovery = block_on(recover_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs, Access::Unrestricted),
        1,
        &NeverFinished,
    ))
    .expect("the connection now in place is running");

    assert!(matches!(recovery, ServerRecovery::StillRunning));
    assert_eq!(server.restart_attempts, 0);
    assert_eq!(server.last_recovery_generation, 1);
}

#[test]
fn a_server_that_has_used_up_its_restarts_is_left_failed() {
    let runs = Runs::nothing();
    let harness = Harness::offline();
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    server.restart_attempts = server.config.restart_limit;
    let mut claimed = HashSet::new();

    let refusal = block_on(recover_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs, Access::Unrestricted),
        1,
        &NeverFinished,
    ))
    .expect_err("the server has been restarted as often as it may be");

    assert!(matches!(refusal, RecoverError::RestartLimitReached));
    assert_eq!(server.state, ServerState::Failed);
    assert_eq!(
        server.connection.last_error.as_deref(),
        Some("MCP restart limit reached"),
    );
    assert_eq!(server.last_recovery_generation, 1);
}

#[test]
fn restarts_wait_one_second_doubling_up_to_thirty() {
    let waits = [1, 2, 3, 4, 5, 6, 7, 40].map(|attempt| restart_delay(attempt).as_secs());

    assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30, 30]);
}

fn stamped(harness: &Harness, server: &mut McpServer, up_for: Duration) {
    let now = elapsed_millis(harness.timer.clock());
    let up_for = i64::try_from(up_for.as_millis()).expect("a test duration fits");
    server.connection.started_ms = Some(now - up_for);
}

#[test]
fn a_server_that_stayed_up_for_a_minute_is_restarted_from_zero() {
    let runs = Runs::answering(&[&[DESCRIBED_MODERN, CATALOG]]);
    let harness = Harness::offline();
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    server.restart_attempts = server.config.restart_limit;
    stamped(&harness, &mut server, Duration::from_secs(60));
    let mut claimed = HashSet::new();

    let recovery = block_on(recover_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs, Access::Unrestricted),
        1,
        &NeverFinished,
    ))
    .expect("a minute up counts the earlier failures as forgotten");

    assert!(matches!(recovery, ServerRecovery::Restarted(_)));
    assert_eq!(server.restart_attempts, 1);
}

#[test]
fn a_server_that_crashed_inside_a_minute_keeps_its_count() {
    let runs = Runs::nothing();
    let harness = Harness::offline();
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    server.restart_attempts = server.config.restart_limit;
    stamped(&harness, &mut server, Duration::from_millis(59_999));
    let mut claimed = HashSet::new();

    let refusal = block_on(recover_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs, Access::Unrestricted),
        1,
        &NeverFinished,
    ))
    .expect_err("it crashed again before it was stable");

    assert!(matches!(refusal, RecoverError::RestartLimitReached));
}

#[test]
fn a_failed_start_is_not_followed_by_another_before_its_backoff_is_over() {
    let runs = Runs::answering(&[&[DESCRIBED_MODERN, CATALOG]]);
    let harness = Harness::offline();
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    let mut claimed = HashSet::new();
    let before = harness.timer.clock().elapsed();

    let recovery = block_on(recover_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs, Access::Unrestricted),
        1,
        &NeverFinished,
    ))
    .expect("the replacement starts once the backoff is over");

    assert!(matches!(recovery, ServerRecovery::Restarted(_)));
    assert!(harness.timer.clock().elapsed() - before >= Duration::from_secs(1));
}

#[test]
fn a_child_that_died_is_started_again_and_its_connection_put_in_place() {
    let runs = Runs::answering(&[&[DESCRIBED_MODERN, CATALOG]]);
    let harness = Harness::offline();
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    server.connection_generation = 4;
    let mut claimed = HashSet::new();

    let recovery = block_on(recover_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs, Access::Unrestricted),
        1,
        &NeverFinished,
    ))
    .expect("the replacement child describes itself and lists its tools");

    assert!(matches!(recovery, ServerRecovery::Restarted(_)));
    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(server.restart_attempts, 1);
    assert_eq!(server.last_recovery_generation, 1);
    assert!(server.connection.transport.is_connected());
    assert_eq!(claimed.len(), 1);
}

#[test]
fn a_replacement_that_will_not_open_leaves_the_server_holding_the_reason() {
    let runs = Runs::answering(&[&[DESCRIBED_NOTHING_TROGONAI_SPEAKS]]);
    let harness = Harness::offline();
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    let mut claimed = HashSet::new();

    let refusal = block_on(recover_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs, Access::Unrestricted),
        1,
        &NeverFinished,
    ))
    .expect_err("nothing the replacement offers can be spoken");

    assert!(matches!(refusal, RecoverError::Connect(_)));
    assert_eq!(server.state, ServerState::Failed);
    assert_eq!(server.restart_attempts, 1);
    assert_eq!(server.last_recovery_generation, 0);
    assert!(claimed.is_empty());
}

#[test]
fn a_replacement_that_prints_a_banner_leaves_the_server_holding_why_this_attempt_failed() {
    let runs = Runs::answering(&[&["server starting up, please wait"]]);
    let harness = Harness::offline();
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    let mut claimed = HashSet::new();

    block_on(recover_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs, Access::Unrestricted),
        1,
        &NeverFinished,
    ))
    .expect_err("a banner line is not a JSON-RPC frame");

    let message = server
        .connection
        .last_error
        .as_deref()
        .expect("this attempt is left holding why it failed");
    assert!(message.contains("rejected output: server starting up"), "{message}");
}

#[test]
fn a_caller_with_no_authority_may_not_restart_anything() {
    let runs = Runs::nothing();
    let harness = Harness::offline();
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    let mut claimed = HashSet::new();

    let refusal = block_on(recover_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs, Access::Disabled),
        1,
        &NeverFinished,
    ))
    .expect_err("a disabled caller reaches nothing");

    assert!(matches!(refusal, RecoverError::Access(AccessError::Denied)));
    assert_eq!(server.restart_attempts, 0);
}

struct FixedView(crate::runtime::ResolvedLiveView);

#[async_trait::async_trait(?Send)]
impl crate::runtime::LiveViewProvider for FixedView {
    async fn resolve(&self) -> Result<crate::runtime::ResolvedLiveView, crate::runtime::RuntimeError> {
        Ok(self.0.clone())
    }
}

/// A view whose authority reaches `server_name` and nothing else.
fn view_of(server_name: &str) -> crate::access_policy::View {
    crate::access_policy::View {
        owner_id: "owner".to_owned(),
        parent_id: "parent".to_owned(),
        runtime_generation: 0,
        features_visible: true,
        servers: vec![crate::access_policy::ServerIdentity {
            authority_id: 0,
            name: server_name.to_owned(),
            source: crate::contract::ConfigSource::Profile,
            scope: crate::contract::ConfigScope::Profile,
            connection_generation: 1,
            catalog_generation: 1,
            auth_generation: 1,
        }],
        tools: Vec::new(),
    }
}

#[test]
fn a_caller_whose_authority_reaches_a_different_server_cannot_touch_this_ones_diagnostic() {
    let runs = Runs::nothing();
    let harness = Harness::offline();
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    server.fail("an earlier attempt on this server");
    let mut claimed = HashSet::new();

    let captured = view_of("notes");
    let provider = FixedView(crate::runtime::ResolvedLiveView {
        authority_generation: 3,
        view: view_of("notes"),
        action_authority_generation: 0,
    });
    let access = Access::Scoped(crate::runtime::ScopedAccess {
        captured: &captured,
        admission_authority_generation: 3,
        live: &provider,
        action_authority_generation: 0,
    });

    let refusal = block_on(recover_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs, access),
        1,
        &NeverFinished,
    ))
    .expect_err("authority over another server does not reach this one");

    assert!(matches!(refusal, RecoverError::Access(AccessError::AuthorityChanged)));
    assert_eq!(server.restart_attempts, 0);
    assert_eq!(
        server.connection.last_error.as_deref(),
        Some("an earlier attempt on this server"),
        "an unauthorized attempt neither clears nor replaces what was already there"
    );
}

#[test]
fn a_server_that_is_not_a_child_has_nothing_that_can_stop_running() {
    let runs = Runs::nothing();
    let harness = Harness::offline();
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = remote_server();
    let mut claimed = HashSet::new();

    let recovery = block_on(ensure_feature_server_running(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs, Access::Unrestricted),
        &NeverFinished,
    ))
    .expect("a remote server is never restarted");

    assert!(recovery.is_none());
}

#[test]
fn a_child_that_is_still_running_is_not_restarted_before_a_feature_call() {
    let runs = Runs::nothing();
    let harness = Harness::offline();
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    running(&mut server, 3);
    let mut claimed = HashSet::new();

    let recovery = block_on(ensure_feature_server_running(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs, Access::Unrestricted),
        &NeverFinished,
    ))
    .expect("a running child is left running");

    assert!(recovery.is_none());
    assert_eq!(server.restart_attempts, 0);
}

#[test]
fn a_child_holding_no_connection_at_all_is_reported_rather_than_restarted() {
    let runs = Runs::nothing();
    let harness = Harness::offline();
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    let mut claimed = HashSet::new();

    let refusal = block_on(ensure_feature_server_running(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs, Access::Unrestricted),
        &NeverFinished,
    ))
    .expect_err("a child that was never up is not a child that went down");

    assert!(matches!(refusal, RecoverError::NoConnection));
    assert_eq!(server.restart_attempts, 0);
}

#[test]
fn a_child_that_stopped_running_is_started_again_before_a_feature_call() {
    let runs = Runs::answering(&[&[DESCRIBED_MODERN, CATALOG]]);
    let harness = Harness::offline();
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    stopped(&harness, &mut server, 3);
    let mut claimed = HashSet::new();

    let recovery = block_on(ensure_feature_server_running(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs, Access::Unrestricted),
        &NeverFinished,
    ))
    .expect("the replacement child answers")
    .expect("a child that stopped running is restarted");

    assert!(matches!(recovery, ServerRecovery::Restarted(_)));
    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(server.restart_attempts, 1);
    assert_eq!(server.last_recovery_generation, 3);
}
