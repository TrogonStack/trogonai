use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedReply, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, HttpTransport, SecretStore, Timer, Tracer};
use trogonai_harness_types::Credential;

use super::*;
use crate::HttpHeader;
use crate::authorization::Authorizer;
use crate::credential_store::CredentialStore;
use crate::elicitation::{Binding, Operation, Scope};
use crate::legacy_url_completion::{Waiter, WireCompletionIdentity};
use crate::server_runtime::catalog::{McpServerConfig, ServerState};
use crate::server_runtime::legacy_url_registry::{LegacyUrlRegistry, SourceCheck, SourceIdentity, Waiters};
use crate::tool_subscription::NotificationSource;

fn status() -> RuntimeStatus {
    RuntimeStatus {
        discovering: false,
        retiring: false,
        legacy_url_generation: 5,
    }
}

fn source(server: &McpServer) -> SourceCheck<'_> {
    SourceCheck {
        status: status(),
        server: Some(server),
        identity: SourceIdentity {
            source: NotificationSource {
                server_name: "docs",
                connection_generation: 7,
                client_generation: 7,
                auth_generation: 3,
            },
            runtime_generation: 5,
        },
    }
}

fn remote() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Http,
        url: Some("https://example.test/mcp".to_owned()),
        ..McpServerConfig::default()
    })
}

fn credentials() -> Credentials {
    Credentials {
        endpoint: "https://example.test/mcp".to_owned(),
        resource: "https://example.test/".to_owned(),
        issuer: "https://issuer.example".to_owned(),
        client_id: Some("client".to_owned()),
        client_secret: None,
        access_token: Credential::new("token").expect("a non-empty token"),
        refresh_token: None,
        scope: "read".to_owned(),
        token_type: "Bearer".to_owned(),
        token_endpoint_auth_method: "none".to_owned(),
        expires_at_ms: 0,
        authorization_endpoint: Some("https://issuer.example/authorize".to_owned()),
        token_endpoint: "https://issuer.example/token".to_owned(),
        revocation_endpoint: None,
    }
}

#[test]
fn credentials_come_off_the_server_before_anything_is_revoked() {
    let mut server = remote();
    server.auth_credentials = Some(credentials());
    let detached = detach_auth_for_logout(&mut server).expect("no logout is running");
    assert!(detached.had_credentials());
    assert!(server.auth_credentials.is_none());
    assert!(server.auth_logout_in_progress);
}

#[test]
fn a_logout_that_is_already_running_is_not_started_twice() {
    let mut server = remote();
    server.auth_credentials = Some(credentials());
    let first = detach_auth_for_logout(&mut server).expect("no logout is running");
    assert!(detach_auth_for_logout(&mut server).is_none());
    first.restore(&mut server);
    assert!(detach_auth_for_logout(&mut server).is_some());
}

#[test]
fn a_logout_that_did_not_work_leaves_the_server_as_it_found_it() {
    let mut server = remote();
    server.auth_credentials = Some(credentials());
    let detached = detach_auth_for_logout(&mut server).expect("no logout is running");
    detached.restore(&mut server);
    assert!(server.auth_credentials.is_some());
    assert!(!server.auth_logout_in_progress);
}

#[test]
fn only_a_remote_server_that_is_there_can_be_authenticated() {
    let server = remote();
    assert!(authentication_server(Some(&server), false).is_ok());
    assert_eq!(
        authentication_server(Some(&server), true).err(),
        Some(AuthenticationServerError::DiscoveryInProgress),
    );
    assert_eq!(
        authentication_server(None, false).err(),
        Some(AuthenticationServerError::ServerNotFound),
    );
    let stdio = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        ..McpServerConfig::default()
    });
    assert_eq!(
        authentication_server(Some(&stdio), false).err(),
        Some(AuthenticationServerError::NotRemote),
    );
}

#[test]
fn credentials_are_published_only_under_the_identity_they_were_got_for() {
    let mut server = remote();
    server.auth_generation = 4;
    assert_eq!(validate_interactive_auth_publication(&server, 4, false), Ok(()));
    assert_eq!(
        validate_interactive_auth_publication(&server, 4, true),
        Err(PublicationRefusedError::Retiring),
    );
    assert_eq!(
        validate_interactive_auth_publication(&server, 3, false),
        Err(PublicationRefusedError::AuthorityChanged),
    );
    server.auth_logout_in_progress = true;
    assert_eq!(
        validate_interactive_auth_publication(&server, 4, false),
        Err(PublicationRefusedError::AuthorityChanged),
    );
}

#[test]
fn a_transport_taken_away_for_a_logout_calls_off_who_was_waiting_on_it() {
    struct CalledOff(RefCell<Vec<(String, u64)>>);

    impl LegacyUrlWaiters for CalledOff {
        fn cancel_for_server(&self, server_name: &str, connection_generation: u64) {
            self.0
                .borrow_mut()
                .push((server_name.to_owned(), connection_generation));
        }
    }

    let mut server = remote();
    server.state = ServerState::Ready;
    server.connection_generation = 7;
    let called_off = CalledOff(RefCell::new(Vec::new()));
    detach_transport_for_logout(&mut server, &called_off);
    assert_eq!(server.state, ServerState::Disconnected);
    assert_eq!(called_off.0.borrow().as_slice(), [("docs".to_owned(), 7_u64)]);
}

#[test]
fn credentials_going_back_lets_through_the_answers_the_logout_fenced() {
    let mut server = remote();
    server.state = ServerState::Ready;
    server.connection_generation = 7;
    server.auth_generation = 3;
    server.auth_credentials = Some(credentials());
    let mut registry = LegacyUrlRegistry::new();
    registry
        .register_candidates(&source(&server), None, &["r-url"], 100, &Tracer::disabled())
        .expect("a candidate is written down on a current connection");
    let detached = detach_auth_for_logout(&mut server).expect("no logout is running");
    registry.journal_early(
        &WireCompletionIdentity {
            server_name: "docs",
            elicitation_id: "r-url",
            runtime_generation: 5,
            connection_generation: 7,
            client_generation: 7,
            auth_generation: 3,
        },
        true,
        100,
        &Tracer::disabled(),
    );
    let mut waiters = Waiters::new();
    let token = waiters
        .register(Waiter::new(
            Binding {
                server_name: "docs",
                scope: Scope::Operation(Operation::ToolsCall("fixture")),
                runtime_generation: 5,
                connection_generation: 7,
                client_generation: 7,
                catalog_generation: 0,
                request_generation: 1,
                auth_generation: 3,
                user_identity: None,
                deadline_ms: i64::MAX,
            },
            vec!["r-url"],
        ))
        .expect("a first waiter fits");
    let mut tracking = LegacyUrlTracking {
        registry: &mut registry,
        waiters: &mut waiters,
        sink: None,
    };
    restore_auth_after_logout(&mut tracking, &mut server, detached, status(), 200);
    assert!(server.auth_credentials.is_some());
    assert!(!server.auth_logout_in_progress);
    let waiter = waiters.get(token).expect("the waiter is still registered");
    assert_eq!(waiter.completed(), [true]);
}

const ENDPOINT: &str = "https://mcp.example.com/mcp";
const ISSUER: &str = "https://auth.example.com";

/// Writes down every connection whose URL waiters were called off.
#[derive(Default)]
struct CalledOff(RefCell<Vec<(String, u64)>>);

impl LegacyUrlWaiters for CalledOff {
    fn cancel_for_server(&self, server_name: &str, connection_generation: u64) {
        self.0
            .borrow_mut()
            .push((server_name.to_owned(), connection_generation));
    }
}

struct LogoutHarness {
    transport: Arc<ScriptedTransport>,
    timer: FixedTimer,
    home: Arc<MemoryPrivateDir>,
    cancel: CancelToken,
    waiters: CalledOff,
}

impl LogoutHarness {
    fn speaking(transport: ScriptedTransport) -> Self {
        Self {
            transport: Arc::new(transport),
            timer: FixedTimer::on(FixedClock::new()),
            home: MemoryPrivateDir::new(),
            cancel: CancelToken::default(),
            waiters: CalledOff::default(),
        }
    }

    fn silent() -> Self {
        Self::speaking(ScriptedTransport::new())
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

fn lifecycle<'call>(
    authorizer: &'call Authorizer,
    store: &'call CredentialStore,
    harness: &'call LogoutHarness,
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

fn held_credentials(revocation: Option<&str>) -> Credentials {
    Credentials {
        endpoint: ENDPOINT.to_owned(),
        resource: ENDPOINT.to_owned(),
        issuer: ISSUER.to_owned(),
        client_id: Some("client-123".to_owned()),
        client_secret: None,
        access_token: Credential::new("access-1").expect("a token"),
        refresh_token: Some(Credential::new("refresh-1").expect("a token")),
        scope: "read".to_owned(),
        token_type: "Bearer".to_owned(),
        token_endpoint_auth_method: "none".to_owned(),
        expires_at_ms: 3_600_000,
        authorization_endpoint: Some(format!("{ISSUER}/authorize")),
        token_endpoint: format!("{ISSUER}/token"),
        revocation_endpoint: revocation.map(str::to_owned),
    }
}

fn log_out(
    harness: &LogoutHarness,
    server: &mut McpServer,
    lifecycle: &CredentialLifecycle<'_>,
) -> Result<LogoutResult, LogoutError> {
    let mut registry = LegacyUrlRegistry::new();
    let mut waiters = Waiters::new();
    let mut tracking = LegacyUrlTracking {
        registry: &mut registry,
        waiters: &mut waiters,
        sink: None,
    };
    block_on(logout_server(
        server,
        &mut None,
        &mut tracking,
        lifecycle,
        harness.seams(),
        status(),
        200,
    ))
}

#[test]
fn a_server_that_was_presenting_credentials_stops_presenting_them() {
    let harness = LogoutHarness::speaking(
        ScriptedTransport::new()
            .answering(ScriptedReply::new(200))
            .answering(ScriptedReply::new(200)),
    );
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = remote_server();
    server.auth_credentials = Some(held_credentials(Some(&format!("{ISSUER}/revoke"))));

    let result = log_out(&harness, &mut server, &lifecycle).expect("the logout goes through");

    assert!(result.removed);
    assert!(!result.revocation_failed);
    assert!(server.auth_credentials.is_none());
    assert!(!server.auth_logout_in_progress);
    assert_eq!(server.state, ServerState::Failed);
    assert_eq!(server.connection.last_error.as_deref(), Some(LOGGED_OUT));
}

#[test]
fn credentials_kept_on_this_machine_are_removed_as_well() {
    let harness = LogoutHarness::silent();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    block_on(store.save("docs", &held_credentials(None), &harness.cancel)).expect("the credentials are written down");
    let mut server = remote_server();

    let result = log_out(&harness, &mut server, &lifecycle).expect("the logout goes through");

    assert!(result.removed);
    let query = crate::credential_store::CredentialQuery {
        server_identity: "docs",
        endpoint: ENDPOINT,
        resource: None,
        issuer: None,
    };
    let left = block_on(store.load(query, &harness.cancel)).expect("the store can be read");
    assert!(left.is_none());
}

#[test]
fn a_server_with_nothing_to_give_up_is_left_exactly_as_it_was() {
    let harness = LogoutHarness::silent();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = remote_server();
    server.state = ServerState::Ready;

    let result = log_out(&harness, &mut server, &lifecycle).expect("the logout goes through");

    assert_eq!(result, LogoutResult::default());
    assert!(!server.auth_logout_in_progress);
    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(server.auth_generation, 3);
}

#[test]
fn a_child_process_has_nothing_to_be_logged_out_of() {
    let harness = LogoutHarness::silent();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    });

    let refusal = log_out(&harness, &mut server, &lifecycle).expect_err("a child is refused");

    assert!(matches!(refusal, LogoutError::NotRemote));
}

#[test]
fn a_second_logout_of_the_same_server_is_refused() {
    let harness = LogoutHarness::silent();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = remote_server();
    server.auth_logout_in_progress = true;

    let refusal = log_out(&harness, &mut server, &lifecycle).expect_err("one logout at a time");

    assert!(matches!(refusal, LogoutError::AuthorityChanged));
}

#[test]
fn an_issuer_that_will_not_take_the_credential_back_is_reported() {
    let harness = LogoutHarness::speaking(
        ScriptedTransport::new()
            .answering(ScriptedReply::new(400))
            .answering(ScriptedReply::new(400)),
    );
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = remote_server();
    server.auth_credentials = Some(held_credentials(Some(&format!("{ISSUER}/revoke"))));

    let result = log_out(&harness, &mut server, &lifecycle).expect("the logout goes through");

    assert!(result.removed);
    assert!(result.revocation_failed);
}

#[test]
fn a_credential_naming_nowhere_to_give_it_back_is_not_a_failure() {
    let harness = LogoutHarness::silent();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = remote_server();
    server.auth_credentials = Some(held_credentials(None));

    let result = log_out(&harness, &mut server, &lifecycle).expect("the logout goes through");

    assert!(result.removed);
    assert!(!result.revocation_failed);
    assert_eq!(harness.transport.sent().len(), 0);
}

#[test]
fn the_headers_the_old_credentials_resolved_to_are_forgotten() {
    let harness = LogoutHarness::silent();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = remote_server();
    server.auth_credentials = Some(held_credentials(None));
    server.connection.resolved_headers = vec![HttpHeader {
        name: "x-api".to_owned(),
        value: "yes".to_owned(),
    }];

    log_out(&harness, &mut server, &lifecycle).expect("the logout goes through");

    assert!(server.connection.resolved_headers.is_empty());
}

#[test]
fn everything_granted_under_the_old_identity_is_called_off() {
    let harness = LogoutHarness::silent();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = remote_server();
    server.auth_credentials = Some(held_credentials(None));

    log_out(&harness, &mut server, &lifecycle).expect("the logout goes through");

    assert_eq!(server.auth_generation, 4);
    assert_eq!(
        harness.waiters.0.borrow().as_slice(),
        [("docs".to_owned(), 0), ("docs".to_owned(), 0)]
    );
}

#[test]
fn a_store_that_cannot_be_read_leaves_the_credentials_where_they_were() {
    let harness = LogoutHarness::silent();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Http,
        url: Some("not a url".to_owned()),
        ..McpServerConfig::default()
    });
    server.auth_credentials = Some(held_credentials(None));

    let refusal =
        log_out(&harness, &mut server, &lifecycle).expect_err("an endpoint nothing can be filed under is refused");

    assert!(matches!(refusal, LogoutError::Stored(_)));
    assert!(server.auth_credentials.is_some());
    assert!(!server.auth_logout_in_progress);
}

fn saved_by_another_terminal() -> Credentials {
    let mut saved = held_credentials(Some(&format!("{ISSUER}/revoke")));
    saved.access_token = Credential::new("access-2").expect("a token");
    saved.refresh_token = Some(Credential::new("refresh-2").expect("a token"));
    saved
}

fn revoked_bodies(harness: &LogoutHarness) -> String {
    harness
        .transport
        .sent()
        .iter()
        .filter_map(|request| request.body.as_ref())
        .map(|body| String::from_utf8_lossy(body).into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

fn accepting(revocations: usize) -> ScriptedTransport {
    (0..revocations).fold(ScriptedTransport::new(), |transport, _| {
        transport.answering(ScriptedReply::new(200))
    })
}

#[test]
fn a_login_another_terminal_saved_after_this_one_started_is_revoked_too() {
    let harness = LogoutHarness::speaking(accepting(4));
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    block_on(store.save("docs", &saved_by_another_terminal(), &harness.cancel)).expect("the other terminal signs in");
    let mut server = remote_server();
    server.auth_credentials = Some(held_credentials(Some(&format!("{ISSUER}/revoke"))));

    let result = log_out(&harness, &mut server, &lifecycle).expect("the logout goes through");

    assert!(result.removed);
    assert!(!result.revocation_failed);
    let revoked = revoked_bodies(&harness);
    assert!(revoked.contains("token=access-1"));
    assert!(revoked.contains("token=refresh-1"));
    assert!(revoked.contains("token=access-2"));
    assert!(revoked.contains("token=refresh-2"));
}

#[test]
fn a_terminal_that_held_no_login_still_revokes_the_one_it_removes() {
    let harness = LogoutHarness::speaking(accepting(2));
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    block_on(store.save("docs", &saved_by_another_terminal(), &harness.cancel)).expect("the other terminal signs in");
    let mut server = remote_server();

    let result = log_out(&harness, &mut server, &lifecycle).expect("the logout goes through");

    assert!(result.removed);
    let revoked = revoked_bodies(&harness);
    assert!(revoked.contains("token=access-2"));
    assert!(revoked.contains("token=refresh-2"));
}

#[test]
fn a_saved_login_that_is_the_held_one_is_revoked_once() {
    let harness = LogoutHarness::speaking(accepting(4));
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let held = held_credentials(Some(&format!("{ISSUER}/revoke")));
    block_on(store.save("docs", &held, &harness.cancel)).expect("the login is saved");
    let mut server = remote_server();
    server.auth_credentials = Some(held);

    log_out(&harness, &mut server, &lifecycle).expect("the logout goes through");

    assert_eq!(harness.transport.sent().len(), 2);
}
