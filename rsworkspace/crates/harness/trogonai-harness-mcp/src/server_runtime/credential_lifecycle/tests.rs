use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedReply, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{Clock, HttpTransport, SecretStore, Timer};
use trogonai_harness_host::{MapEnvironment, NoEnvironment};

use super::*;
use crate::access_policy::{ServerIdentity, Target, ToolIdentity, View};
use crate::contract::{AuthConfig, ConfigScope, ConfigSource, McpTransport};
use crate::runtime::{Access, LiveViewProvider, ResolvedLiveView, RuntimeError, ScopedAccess};
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::server::NoLegacyUrlWaiters;

const ENDPOINT: &str = "https://mcp.example.com/mcp";
const ISSUER: &str = "https://auth.example.com";

pub(super) fn server() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Http,
        url: Some(ENDPOINT.to_owned()),
        ..McpServerConfig::default()
    })
}

pub(super) fn credentials(token: &str) -> Credentials {
    Credentials {
        endpoint: ENDPOINT.to_owned(),
        resource: ENDPOINT.to_owned(),
        issuer: ISSUER.to_owned(),
        client_id: Some("client-123".to_owned()),
        client_secret: None,
        access_token: Credential::new(token).expect("a token"),
        refresh_token: Some(Credential::new("refresh-1").expect("a token")),
        scope: "read".to_owned(),
        token_type: "Bearer".to_owned(),
        token_endpoint_auth_method: "none".to_owned(),
        expires_at_ms: 3_600_000,
        authorization_endpoint: Some(format!("{ISSUER}/authorize")),
        token_endpoint: format!("{ISSUER}/token"),
        revocation_endpoint: Some(format!("{ISSUER}/revoke")),
    }
}

pub(super) fn authorizer(http: &Arc<ScriptedTransport>) -> Authorizer {
    let clock = FixedClock::new();
    Authorizer::new(
        Arc::clone(http) as Arc<dyn HttpTransport>,
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        Arc::new(FixedTimer::on(clock)) as Arc<dyn Timer>,
        Arc::new(FixedEntropy::repeating([7])),
    )
}

fn unrestricted() -> AuthEffectAccess<'static> {
    AuthEffectAccess {
        access: Access::Unrestricted,
        runtime_generation: 1,
        target: Target::ToolServer("docs"),
    }
}

fn view() -> View {
    View {
        owner_id: "owner".to_owned(),
        parent_id: "parent".to_owned(),
        runtime_generation: 1,
        features_visible: true,
        servers: vec![ServerIdentity {
            authority_id: 0,
            name: "docs".to_owned(),
            source: ConfigSource::Profile,
            scope: ConfigScope::Profile,
            connection_generation: 1,
            catalog_generation: 1,
            auth_generation: 1,
        }],
        tools: vec![ToolIdentity {
            name: "docs__read".to_owned(),
            server_name: "docs".to_owned(),
        }],
    }
}

struct FixedView(ResolvedLiveView);

#[async_trait::async_trait(?Send)]
impl LiveViewProvider for FixedView {
    async fn resolve(&self) -> Result<ResolvedLiveView, RuntimeError> {
        Ok(self.0.clone())
    }
}

fn live() -> FixedView {
    FixedView(ResolvedLiveView {
        authority_generation: 5,
        view: view(),
        action_authority_generation: 0,
    })
}

pub(super) fn store(home: &Arc<MemoryPrivateDir>) -> CredentialStore {
    let clock = FixedClock::new();
    CredentialStore::new(
        PrivateStore::new(Arc::clone(home) as Arc<dyn PrivateDirHandle>),
        Arc::new(MemorySecretStore::new().disabled()) as Arc<dyn SecretStore>,
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        Arc::new(FixedTimer::on(clock)) as Arc<dyn Timer>,
    )
}

#[test]
fn installed_credentials_retire_everything_granted_under_the_old_ones() {
    let waiters = NoLegacyUrlWaiters;
    let mut server = server();
    server.auth_credentials = Some(credentials("access-1"));
    let before = server.auth_generation;

    install_credentials(&mut server, credentials("access-2"), &waiters);

    assert_eq!(
        server.auth_credentials.as_ref().map(|held| held.access_token.expose()),
        Some("access-2")
    );
    assert!(server.auth_generation > before);
}

#[test]
fn a_server_holding_nothing_has_nothing_to_renew() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();

    let renewed =
        block_on(refresh_shared_credentials(&mut server, &lifecycle, 0)).expect("nothing to renew is not a failure");
    assert!(!renewed);
    assert!(http.sent().is_empty());
}

#[test]
fn a_credential_with_time_left_on_it_is_left_alone() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.auth_credentials = Some(credentials("access-1"));

    let renewed =
        block_on(refresh_shared_credentials(&mut server, &lifecycle, 0)).expect("a credential with time left");
    assert!(!renewed);
    assert!(http.sent().is_empty());
}

#[test]
fn a_credential_being_given_up_is_not_renewed() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.auth_credentials = Some(credentials("access-1"));
    server.auth_logout_in_progress = true;

    let renewed =
        block_on(refresh_shared_credentials(&mut server, &lifecycle, 3_600_000)).expect("a logout is not a failure");
    assert!(!renewed);
    assert!(http.sent().is_empty());
}

#[test]
fn a_credential_that_ran_out_with_no_way_to_renew_it_fails_the_server() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    let mut held = credentials("access-1");
    held.refresh_token = None;
    server.auth_credentials = Some(held);

    let refusal =
        block_on(refresh_shared_credentials(&mut server, &lifecycle, 3_600_000)).expect_err("nothing to renew with");
    assert!(matches!(refusal, CredentialError::AuthenticationRequired));
    assert_eq!(
        server.connection.last_error.as_deref(),
        Some("MCP credentials expired. Run /mcp auth docs --open.")
    );
    assert!(http.sent().is_empty());
}

#[test]
fn a_renewed_credential_is_kept_and_takes_the_place_of_the_old_one() {
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::json(
        r#"{"access_token":"access-2","token_type":"Bearer","expires_in":3600}"#,
    )));
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.auth_credentials = Some(credentials("access-1"));
    let before = server.auth_generation;

    let renewed = block_on(refresh_shared_credentials(&mut server, &lifecycle, 3_600_000)).expect("the renewal");
    assert!(renewed);
    assert_eq!(
        server.auth_credentials.as_ref().map(|held| held.access_token.expose()),
        Some("access-2")
    );
    assert!(server.auth_generation > before);
    assert_eq!(http.sent()[0].url, format!("{ISSUER}/token"));
}

#[test]
fn a_renewal_the_issuer_refused_fails_the_server() {
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(400)));
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.auth_credentials = Some(credentials("access-1"));

    block_on(refresh_shared_credentials(&mut server, &lifecycle, 3_600_000)).expect_err("the issuer refused");
    assert_eq!(
        server.connection.last_error.as_deref(),
        Some("MCP credential refresh failed. Run /mcp auth docs --open.")
    );
}

pub(super) fn refusing(status: u16, body: &str) -> ScriptedReply {
    ScriptedReply::new(status)
        .header("content-type", "application/json")
        .body(body.as_bytes())
}

struct Renewal {
    server: McpServer,
    before: u64,
    outcome: Result<bool, CredentialError>,
}

fn renew_against(reply: Option<ScriptedReply>, held: Credentials, control: Control) -> Renewal {
    let mut http = ScriptedTransport::new();
    if let Some(reply) = reply {
        http = http.answering(reply);
    }
    let http = Arc::new(http);
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    if control == Control::Cancelled {
        cancel.cancel();
    }
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: match control {
            Control::Short => Duration::from_millis(20),
            Control::Open | Control::Cancelled => Duration::from_secs(5),
        },
    };
    let mut server = server();
    server.auth_credentials = Some(held);
    let before = server.auth_generation;
    let outcome = block_on(refresh_shared_credentials(&mut server, &lifecycle, 3_600_000));
    Renewal {
        server,
        before,
        outcome,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Control {
    Open,
    Cancelled,
    Short,
}

fn reads_as_needing_authentication(server: &McpServer) -> bool {
    let facts = crate::server_runtime::health_snapshot::server_health_facts(server, false);
    let guard = block_on(crate::server_runtime::access_guard::OperationAccessGuard::new(
        Access::Unrestricted,
        1,
    ))
    .expect("unrestricted access");
    let guidance =
        crate::server_runtime::authentication_notice::render_authentication_required([server], &guard, "docs");
    facts.connection.authentication_state(facts.config) == crate::health::AuthenticationState::Required
        && guidance.is_some_and(|text| text.contains("\"interactive\":true"))
}

fn still_trusts(renewal: &Renewal, token: &str) -> bool {
    renewal.server.has_credentials()
        && !renewal.server.has_challenge()
        && renewal.server.auth_generation == renewal.before
        && renewal
            .server
            .auth_credentials
            .as_ref()
            .map(|held| held.access_token.expose())
            == Some(token)
}

#[test]
fn an_invalid_grant_leaves_the_server_needing_a_person() {
    let renewal = renew_against(
        Some(refusing(400, r#"{"error":"invalid_grant"}"#)),
        credentials("access-1"),
        Control::Open,
    );
    assert!(matches!(renewal.outcome, Err(CredentialError::AuthenticationRequired)));
    assert_eq!(
        renewal.server.connection.last_error.as_deref(),
        Some("MCP credential refresh failed. Run /mcp auth docs --open.")
    );
    assert!(!renewal.server.has_credentials());
    assert!(renewal.server.has_challenge());
    assert!(renewal.server.auth_credentials.is_some());
    assert!(renewal.server.auth_generation > renewal.before);
    assert!(reads_as_needing_authentication(&renewal.server));
}

#[test]
fn an_expired_credential_with_no_refresh_token_needs_a_person() {
    let mut held = credentials("access-1");
    held.refresh_token = None;
    let renewal = renew_against(None, held, Control::Open);
    assert!(matches!(renewal.outcome, Err(CredentialError::AuthenticationRequired)));
    assert!(!renewal.server.has_credentials());
    assert!(renewal.server.auth_generation > renewal.before);
    assert!(reads_as_needing_authentication(&renewal.server));
}

#[test]
fn a_renewal_the_issuer_could_not_serve_keeps_the_credentials() {
    for reply in [
        refusing(429, r#"{"error":"slow_down"}"#),
        refusing(400, r#"{"error":"temporarily_unavailable"}"#),
        ScriptedReply::new(500),
        ScriptedReply::new(503).body(b"<html>503</html>"),
    ] {
        let renewal = renew_against(Some(reply), credentials("access-1"), Control::Open);
        assert!(matches!(
            renewal.outcome,
            Err(CredentialError::Authorization(AuthorizationError::RefreshUnavailable))
        ));
        assert!(still_trusts(&renewal, "access-1"));
        assert!(!reads_as_needing_authentication(&renewal.server));
    }
}

#[test]
fn a_renewal_given_up_on_says_nothing_about_the_credentials() {
    let cancelled = renew_against(
        Some(refusing(400, r#"{"error":"invalid_grant"}"#)),
        credentials("access-1"),
        Control::Cancelled,
    );
    assert!(matches!(
        cancelled.outcome,
        Err(CredentialError::Authorization(AuthorizationError::Cancelled))
    ));
    assert!(still_trusts(&cancelled, "access-1"));
    assert_eq!(cancelled.server.connection.last_error, None);

    let timed_out = renew_against(
        Some(ScriptedReply::new(400).pending_body()),
        credentials("access-1"),
        Control::Short,
    );
    assert!(matches!(
        timed_out.outcome,
        Err(CredentialError::Authorization(AuthorizationError::TimedOut))
    ));
    assert!(still_trusts(&timed_out, "access-1"));
    assert_eq!(timed_out.server.connection.last_error, None);
}

#[test]
fn a_refusal_of_credentials_already_replaced_is_not_recorded() {
    let waiters = NoLegacyUrlWaiters;
    let mut server = server();
    server.auth_credentials = Some(credentials("access-1"));
    let refused_under = server.auth_generation;
    install_credentials(&mut server, credentials("access-2"), &waiters);
    let renewed_under = server.auth_generation;

    mark_reauthentication_required(&mut server, refused_under, &waiters);

    assert!(server.has_credentials());
    assert!(!server.has_challenge());
    assert_eq!(server.auth_generation, renewed_under);
}

#[test]
fn credentials_installed_after_a_refusal_settle_it() {
    let waiters = NoLegacyUrlWaiters;
    let mut server = server();
    server.auth_credentials = Some(credentials("access-1"));
    let generation = server.auth_generation;
    mark_reauthentication_required(&mut server, generation, &waiters);
    assert!(!server.has_credentials());

    install_credentials(&mut server, credentials("access-2"), &waiters);

    assert!(server.has_credentials());
    assert!(!server.has_challenge());
}

#[test]
fn a_client_secret_the_environment_does_not_hold_stops_the_exchange() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.config.auth = Some(AuthConfig {
        client_secret_env: Some("TROGONAI_TEST_SECRET".to_owned()),
        ..AuthConfig::default()
    });

    let refusal = block_on(authorize_for_challenge(
        &mut server,
        &Challenge::default(),
        &lifecycle,
        &NoEnvironment,
    ))
    .expect_err("no secret to present");
    match refusal {
        CredentialError::ClientSecretMissing(name) => assert_eq!(name, "TROGONAI_TEST_SECRET"),
        other => panic!("the missing secret is named: {other}"),
    }
    assert!(http.sent().is_empty());
}

#[test]
fn an_environment_holding_an_empty_secret_is_one_holding_none() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.config.auth = Some(AuthConfig {
        client_secret_env: Some("TROGONAI_TEST_SECRET".to_owned()),
        ..AuthConfig::default()
    });
    let environment = MapEnvironment::new().with("TROGONAI_TEST_SECRET", "");

    let refusal = block_on(authorize_for_challenge(
        &mut server,
        &Challenge::default(),
        &lifecycle,
        &environment,
    ))
    .expect_err("an empty secret is no secret");
    assert!(matches!(refusal, CredentialError::ClientSecretMissing(_)));
}

#[test]
fn an_endpoint_nobody_automates_is_left_for_a_person() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();

    let attempted = block_on(authorize_pending_challenge_if_automated(
        &mut server,
        &lifecycle,
        &NoEnvironment,
    ))
    .expect("declining to automate is not a failure");
    assert!(!attempted);
    assert!(http.sent().is_empty());
}

#[test]
fn a_stdio_server_has_no_endpoint_to_authenticate_against() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = McpServer::configured(McpServerConfig {
        name: "local".to_owned(),
        ..McpServerConfig::default()
    });

    let refusal = block_on(authorize_pending_challenge_if_automated(
        &mut server,
        &lifecycle,
        &NoEnvironment,
    ))
    .expect_err("a stdio server is reached without credentials");
    assert!(matches!(refusal, CredentialError::NotRemote));
}

fn remembering(home: &Arc<MemoryPrivateDir>, identity: &str) {
    let cancel = CancelToken::default();
    block_on(store(home).save(identity, &credentials("access-kept"), &cancel))
        .expect("a store that keeps what it is handed");
}

#[test]
fn credentials_kept_for_a_server_are_put_back_onto_it() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    remembering(&home, "docs");
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.config.allow_stored_credentials = true;

    let loaded = block_on(load_stored_credentials(
        &mut server,
        &ConnectionControl::default(),
        &FixedClock::new(),
        &lifecycle,
    ))
    .expect("a store that can be read");

    assert!(loaded);
    assert_eq!(
        server.auth_credentials.as_ref().map(|held| held.access_token.expose()),
        Some("access-kept")
    );
}

#[test]
fn a_store_holding_nothing_for_this_server_leaves_it_with_nothing() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    remembering(&home, "other");
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.config.allow_stored_credentials = true;

    let loaded = block_on(load_stored_credentials(
        &mut server,
        &ConnectionControl::default(),
        &FixedClock::new(),
        &lifecycle,
    ))
    .expect("a store that can be read");

    assert!(!loaded);
    assert!(server.auth_credentials.is_none());
}

#[test]
fn a_server_that_was_not_told_to_use_what_was_kept_loads_nothing() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    remembering(&home, "docs");
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();

    let loaded = block_on(load_stored_credentials(
        &mut server,
        &ConnectionControl::default(),
        &FixedClock::new(),
        &lifecycle,
    ))
    .expect("a configuration that says not to is not a failure");

    assert!(!loaded);
    assert!(server.auth_credentials.is_none());
}

#[test]
fn a_server_already_holding_credentials_keeps_the_ones_it_holds() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    remembering(&home, "docs");
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.config.allow_stored_credentials = true;
    server.auth_credentials = Some(credentials("access-in-hand"));

    let loaded = block_on(load_stored_credentials(
        &mut server,
        &ConnectionControl::default(),
        &FixedClock::new(),
        &lifecycle,
    ))
    .expect("a server holding credentials is not a failure");

    assert!(!loaded);
    assert_eq!(
        server.auth_credentials.as_ref().map(|held| held.access_token.expose()),
        Some("access-in-hand")
    );
}

#[test]
fn a_server_reached_over_a_pipe_has_nothing_kept_for_it() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = McpServer::configured(McpServerConfig {
        name: "local".to_owned(),
        allow_stored_credentials: true,
        ..McpServerConfig::default()
    });

    let loaded = block_on(load_stored_credentials(
        &mut server,
        &ConnectionControl::default(),
        &FixedClock::new(),
        &lifecycle,
    ))
    .expect("a stdio server is reached without credentials");

    assert!(!loaded);
    assert!(server.auth_credentials.is_none());
}

#[test]
fn an_attempt_that_was_given_up_on_reads_nothing() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    remembering(&home, "docs");
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.config.allow_stored_credentials = true;
    let given_up = AtomicBool::new(true);

    let refusal = block_on(load_stored_credentials(
        &mut server,
        &ConnectionControl {
            cancel_flag: Some(&given_up),
            ..ConnectionControl::default()
        },
        &FixedClock::new(),
        &lifecycle,
    ))
    .expect_err("an abandoned attempt loads nothing");

    assert!(matches!(
        refusal,
        CredentialError::Halted(OperationHaltedError::Cancelled(_))
    ));
    assert!(server.auth_credentials.is_none());
}

#[test]
fn the_headers_a_request_goes_out_with_carry_the_credential_in_hand() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.auth_credentials = Some(credentials("access-1"));

    let resolved = block_on(resolved_headers_for_post(
        &mut server,
        &lifecycle,
        unrestricted(),
        &NoEnvironment,
        0,
    ))
    .expect("a credential nowhere near expiry needs nothing done to it");

    assert_eq!(
        resolved
            .authorization
            .as_ref()
            .map(|value| value.expose_text().to_owned()),
        Some("Bearer access-1".to_owned())
    );
    assert!(http.sent().is_empty());
}

#[test]
fn a_caller_holding_no_authority_is_refused_before_any_credential_work() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.auth_credentials = Some(credentials("access-1"));
    let access = AuthEffectAccess {
        access: Access::Disabled,
        runtime_generation: 1,
        target: Target::ToolServer("docs"),
    };

    let refusal = block_on(resolved_headers_for_post(
        &mut server,
        &lifecycle,
        access,
        &NoEnvironment,
        0,
    ))
    .expect_err("a caller with no authority reaches nothing");

    assert!(matches!(refusal, CredentialError::Access(AccessError::Denied)));
    assert!(http.sent().is_empty());
}

#[test]
fn a_narrower_caller_holding_a_credential_about_to_expire_is_told_to_get_its_own() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.auth_credentials = Some(credentials("access-1"));
    let captured = view();
    let provider = live();
    let access = AuthEffectAccess {
        access: Access::Scoped(ScopedAccess {
            captured: &captured,
            admission_authority_generation: 5,
            live: &provider,
            action_authority_generation: 0,
        }),
        runtime_generation: 1,
        target: Target::ToolServer("docs"),
    };

    let refusal = block_on(resolved_headers_for_post(
        &mut server,
        &lifecycle,
        access,
        &NoEnvironment,
        3_600_000,
    ))
    .expect_err("a narrower caller may not replace what everybody shares");

    assert!(matches!(refusal, CredentialError::AuthenticationRequired));
    assert!(http.sent().is_empty());
    assert_eq!(
        server.auth_credentials.as_ref().map(|held| held.access_token.expose()),
        Some("access-1")
    );
}

#[test]
fn two_callers_presenting_different_credentials_are_two_identities() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();

    server.auth_credentials = Some(credentials("access-1"));
    let one = block_on(current_auth_identity_for_access(
        &mut server,
        &lifecycle,
        unrestricted(),
        &NoEnvironment,
        0,
    ))
    .expect("the headers resolve");

    server.auth_credentials = Some(credentials("access-2"));
    let other = block_on(current_auth_identity_for_access(
        &mut server,
        &lifecycle,
        unrestricted(),
        &NoEnvironment,
        0,
    ))
    .expect("the headers resolve");

    assert_ne!(one, other);
}

fn signed_in_here(home: &Arc<MemoryPrivateDir>, lifecycle: &CredentialLifecycle<'_>) -> McpServer {
    remembering(home, "docs");
    let mut server = server();
    server.config.allow_stored_credentials = true;
    block_on(load_stored_credentials(
        &mut server,
        &ConnectionControl::default(),
        &FixedClock::new(),
        lifecycle,
    ))
    .expect("a store that can be read");
    server
}

pub(super) fn stored_access_token(store: &CredentialStore) -> Option<String> {
    let query = CredentialQuery {
        server_identity: "docs",
        endpoint: ENDPOINT,
        resource: None,
        issuer: None,
    };
    block_on(store.load(query, &CancelToken::default()))
        .expect("a store that can be read")
        .map(|stored| stored.access_token.expose().to_owned())
}

#[test]
fn a_login_another_terminal_logged_out_of_is_not_renewed_and_saved_back() {
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::json(
        r#"{"access_token":"access-2","token_type":"Bearer","expires_in":3600}"#,
    )));
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = signed_in_here(&home, &lifecycle);
    block_on(store.delete("docs", ENDPOINT, &cancel)).expect("the other terminal logs out");
    let before = server.auth_generation;

    let outcome = block_on(refresh_shared_credentials(&mut server, &lifecycle, 3_600_000));

    assert!(matches!(outcome, Err(CredentialError::AuthenticationRequired)));
    assert!(http.sent().is_empty());
    assert_eq!(stored_access_token(&store), None);
    assert!(server.auth_credentials.is_none());
    assert!(!server.auth_credentials_stored);
    assert!(server.auth_generation > before);
    assert_eq!(
        server.connection.last_error.as_deref(),
        Some(crate::server_runtime::logout::LOGGED_OUT)
    );
}

#[test]
fn a_login_never_stored_is_renewed_and_saved_as_before() {
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::json(
        r#"{"access_token":"access-2","token_type":"Bearer","expires_in":3600}"#,
    )));
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.auth_credentials = Some(credentials("access-1"));

    let renewed = block_on(refresh_shared_credentials(&mut server, &lifecycle, 3_600_000)).expect("the renewal");

    assert!(renewed);
    assert_eq!(stored_access_token(&store).as_deref(), Some("access-2"));
    assert!(server.auth_credentials_stored);
}

#[test]
fn a_newer_login_another_terminal_saved_is_adopted_instead_of_renewing() {
    let http = Arc::new(ScriptedTransport::new().answering(refusing(400, r#"{"error":"invalid_grant"}"#)));
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = signed_in_here(&home, &lifecycle);
    let mut newer = credentials("access-newer");
    newer.refresh_token = Some(Credential::new("refresh-newer").expect("a token"));
    newer.expires_at_ms = 10_000_000;
    block_on(store.save("docs", &newer, &cancel)).expect("the other terminal renews");
    let before = server.auth_generation;

    let renewed =
        block_on(refresh_shared_credentials(&mut server, &lifecycle, 3_600_000)).expect("the newer login is taken");

    assert!(renewed);
    assert!(http.sent().is_empty());
    assert_eq!(server.auth_credentials, Some(newer));
    assert!(server.auth_generation > before);
    assert_eq!(server.credential_standing, CredentialStanding::Usable);
}

#[test]
fn a_newer_login_that_is_also_due_is_what_gets_renewed() {
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::json(
        r#"{"access_token":"access-3","token_type":"Bearer","expires_in":3600}"#,
    )));
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = signed_in_here(&home, &lifecycle);
    let mut newer = credentials("access-newer");
    newer.refresh_token = Some(Credential::new("refresh-newer").expect("a token"));
    block_on(store.save("docs", &newer, &cancel)).expect("the other terminal renews");

    let renewed = block_on(refresh_shared_credentials(&mut server, &lifecycle, 3_600_000)).expect("the renewal");

    assert!(renewed);
    let body = http.sent()[0].body.clone().expect("a token request");
    let body = String::from_utf8_lossy(&body).into_owned();
    assert!(body.contains("refresh_token=refresh-newer"));
    assert_eq!(stored_access_token(&store).as_deref(), Some("access-3"));
}

#[test]
fn a_workload_credential_that_ran_out_waits_for_the_refusal_a_fresh_grant_answers() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.config.auth = Some(AuthConfig {
        workload_grant_command: vec!["wag_mint".to_owned()],
        ..AuthConfig::default()
    });
    let mut held = credentials("access-1");
    held.refresh_token = None;
    server.auth_credentials = Some(held);

    let renewed = block_on(refresh_shared_credentials(&mut server, &lifecycle, 3_600_000))
        .expect("an expired workload credential is not a failure");
    assert!(!renewed);
    assert_eq!(server.connection.last_error, None, "nobody is told to sign in");
    assert!(http.sent().is_empty());
}

#[test]
fn a_configured_grant_command_outranks_the_automation_switch() {
    let loopback = "http://127.0.0.1:8080/mcp";
    let automated = MapEnvironment::new().with("TROGONAI_AGENT_E2E_MCP_AUTH_AUTOMATE", "1");
    let mut config = server().config;

    assert_eq!(
        credential_source(&config, loopback, &automated),
        CredentialSource::Automated
    );
    assert_eq!(
        credential_source(&config, ENDPOINT, &automated),
        CredentialSource::Browser
    );
    assert_eq!(
        credential_source(&config, loopback, &NoEnvironment),
        CredentialSource::Browser
    );

    config.auth = Some(AuthConfig {
        workload_grant_command: vec!["wag_mint".to_owned()],
        ..AuthConfig::default()
    });
    let command = ["wag_mint".to_owned()];
    assert_eq!(
        credential_source(&config, loopback, &automated),
        CredentialSource::WorkloadGrant { command: &command }
    );
    assert_eq!(
        credential_source(&config, ENDPOINT, &NoEnvironment),
        CredentialSource::WorkloadGrant { command: &command }
    );
}

/// A grant source that remembers what it was asked for.
#[derive(Default)]
struct RecordingGrants {
    asked: std::sync::Mutex<Vec<(String, Vec<String>)>>,
}

#[async_trait::async_trait]
impl crate::authorization::WorkloadGrantSource for RecordingGrants {
    async fn grant(
        &self,
        request: &crate::authorization::WorkloadGrantRequest<'_>,
        _cancel: &CancelToken,
    ) -> Result<Credential, AuthorizationError> {
        self.asked
            .lock()
            .expect("a test lock")
            .push((request.audience.to_owned(), request.command.to_vec()));
        Ok(Credential::new("platform-signed-wag").expect("a grant"))
    }
}

#[test]
fn a_refusal_is_answered_with_the_grant_source_the_runtime_was_given() {
    let http = Arc::new(
        ScriptedTransport::new()
            .answering(ScriptedReply::json(
                r#"{"resource":"https://mcp.example.com/mcp",
                    "authorization_servers":["https://auth.example.com"]}"#,
            ))
            .answering(ScriptedReply::json(
                r#"{"issuer":"https://auth.example.com",
                    "token_endpoint":"https://auth.example.com/token",
                    "grant_types_supported":["urn:ietf:params:oauth:grant-type:jwt-bearer"]}"#,
            ))
            .answering(ScriptedReply::json(
                r#"{"access_token":"access-wag","token_type":"Bearer","expires_in":300}"#,
            )),
    );
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let grants = Arc::new(RecordingGrants::default());
    let authorizer = authorizer(&http).with_workload_grant_source(Arc::clone(&grants) as _);
    let store = store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();
    server.config.auth = Some(AuthConfig {
        workload_grant_command: vec!["wag_mint".to_owned(), "--agent".to_owned()],
        ..AuthConfig::default()
    });

    let attempted = block_on(authorize_pending_challenge_if_automated(
        &mut server,
        &lifecycle,
        &NoEnvironment,
    ))
    .expect("the grant is traded for a token");

    assert!(attempted);
    assert_eq!(
        *grants.asked.lock().expect("a test lock"),
        [(ISSUER.to_owned(), vec!["wag_mint".to_owned(), "--agent".to_owned()])]
    );
    let held = server.auth_credentials.as_ref().expect("credentials are installed");
    assert_eq!(held.access_token.expose(), "access-wag");
    assert_eq!(held.client_id, None);
    assert_eq!(held.refresh_token, None);
}
