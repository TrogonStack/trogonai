use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedTransport};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, HttpTransport, NoEnvironment, SecretStore, Timer};
use trogonai_harness_types::Credential;

use super::*;
use crate::access_policy::Target;
use crate::authorization::Authorizer;
use crate::call_result::InputRequired;
use crate::credential_store::CredentialStore;
use crate::credentials::Credentials;
use crate::elicitation::Wire;
use crate::runtime::{Access, RuntimeError};
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::server::NoLegacyUrlWaiters;

const ENDPOINT: &str = "https://mcp.example.com/mcp";

fn stdio_server() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        ..McpServerConfig::default()
    })
}

fn remote() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Http,
        url: Some(ENDPOINT.to_owned()),
        ..McpServerConfig::default()
    })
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

fn unrestricted() -> AuthEffectAccess<'static> {
    AuthEffectAccess {
        access: Access::Unrestricted,
        runtime_generation: 1,
        target: Target::FeatureServer("docs"),
    }
}

fn prompts(scope: CacheScope) -> FeatureCacheRequest<'static> {
    FeatureCacheRequest {
        capability: Capability::PromptGet,
        normalized_arguments: "{}",
        scope,
    }
}

#[test]
fn a_page_that_names_nothing_is_accepted_whatever_came_before() {
    let mut producing = Some([1u8; 32]);
    assert_eq!(accept_page_identity(&mut producing, None), Ok(()));
    assert_eq!(producing, Some([1u8; 32]));
}

#[test]
fn the_first_page_that_names_an_identity_settles_it() {
    let mut producing = None;
    assert_eq!(accept_page_identity(&mut producing, Some([2u8; 32])), Ok(()));
    assert_eq!(producing, Some([2u8; 32]));
}

#[test]
fn a_page_that_disagrees_stops_the_pagination() {
    let mut producing = Some([2u8; 32]);
    assert_eq!(
        accept_page_identity(&mut producing, Some([3u8; 32])),
        Err(AuthIdentityChangedDuringPaginationError)
    );
}

#[test]
fn only_a_call_that_ran_finished_its_questions() {
    assert_eq!(
        terminal_outcome_for_call_status(CallStatus::Success),
        ContinuationTerminal::Completed
    );
    assert_eq!(
        terminal_outcome_for_call_status(CallStatus::ToolFailure),
        ContinuationTerminal::Completed
    );
    assert_eq!(
        terminal_outcome_for_call_status(CallStatus::ProtocolFailure),
        ContinuationTerminal::Abandoned
    );
    assert_eq!(
        terminal_outcome_for_call_status(CallStatus::InputRequired),
        ContinuationTerminal::Abandoned
    );
}

#[derive(Default)]
struct RecordingResponder {
    terminals: RefCell<Vec<ContinuationTerminal>>,
}

#[async_trait::async_trait(?Send)]
impl InputResponder for RecordingResponder {
    async fn respond(&self, _origin: &InputOrigin<'_>, _request: &InputRequired) -> Result<String, RuntimeError> {
        Ok(String::new())
    }

    fn continuation_terminal(&self, _origin: &InputOrigin<'_>, terminal: ContinuationTerminal) {
        self.terminals.borrow_mut().push(terminal);
    }
}

fn origin() -> InputOrigin<'static> {
    InputOrigin {
        wire: Wire::ModernMcp,
        server_name: "docs",
        operation: elicitation::Operation::ToolsCall("read"),
        runtime_generation: 1,
        connection_generation: 1,
        client_generation: 1,
        catalog_generation: 1,
        request_generation: 1,
        auth_generation: 1,
        deadline_ms: i64::MAX,
        lifecycle_cancel_flag: None,
    }
}

#[test]
fn a_finished_response_tells_the_responder_once() {
    let responder = RecordingResponder::default();
    {
        let mut response = FeatureResponse::new("{}".to_owned()).with_legacy_terminal(LegacyDirectTerminal {
            responder: &responder,
            origin: origin(),
        });
        assert!(response.has_legacy_terminal());
        response.finish_legacy(ContinuationTerminal::Completed);
        assert!(!response.has_legacy_terminal());
    }
    assert_eq!(*responder.terminals.borrow(), vec![ContinuationTerminal::Completed]);
}

#[test]
fn a_dropped_response_abandons_the_run_it_never_finished() {
    let responder = RecordingResponder::default();
    drop(
        FeatureResponse::new("{}".to_owned()).with_legacy_terminal(LegacyDirectTerminal {
            responder: &responder,
            origin: origin(),
        }),
    );
    assert_eq!(*responder.terminals.borrow(), vec![ContinuationTerminal::Abandoned]);
}

#[test]
fn a_response_with_nothing_attached_tells_nobody() {
    let responder = RecordingResponder::default();
    drop(FeatureResponse::new("{}".to_owned()));
    assert!(responder.terminals.borrow().is_empty());
}

#[test]
fn a_negotiated_modern_server_speaks_modern_whatever_stdio_found() {
    let identity = ServerProtocolIdentity {
        name: "docs",
        negotiated_protocol_version: MODERN_PROTOCOL_VERSION,
        stdio_protocol: StdioProtocol::Legacy,
    };
    assert_eq!(identity.feature_protocol(), FeatureProtocol::Modern);
}

#[test]
fn an_unfinished_handshake_counts_as_legacy() {
    let identity = ServerProtocolIdentity {
        name: "docs",
        negotiated_protocol_version: "",
        stdio_protocol: StdioProtocol::Unselected,
    };
    assert_eq!(identity.feature_protocol(), FeatureProtocol::Legacy);
    assert_eq!(identity.cache_protocol_version(), LEGACY_PROTOCOL_VERSION);
}

#[test]
fn a_discovered_modern_stdio_server_names_the_modern_revision() {
    let identity = ServerProtocolIdentity {
        name: "docs",
        negotiated_protocol_version: "",
        stdio_protocol: StdioProtocol::Modern,
    };
    assert_eq!(identity.feature_protocol(), FeatureProtocol::Modern);
    assert_eq!(identity.cache_protocol_version(), MODERN_PROTOCOL_VERSION);
}

#[test]
fn a_negotiated_version_wins_over_the_discovered_one() {
    let identity = ServerProtocolIdentity {
        name: "docs",
        negotiated_protocol_version: "2025-06-18",
        stdio_protocol: StdioProtocol::Modern,
    };
    assert_eq!(identity.cache_protocol_version(), "2025-06-18");
}

#[test]
fn two_servers_do_not_share_a_cache_key() {
    let docs = ServerProtocolIdentity {
        name: "docs",
        negotiated_protocol_version: MODERN_PROTOCOL_VERSION,
        stdio_protocol: StdioProtocol::Modern,
    };
    let notes = ServerProtocolIdentity { name: "notes", ..docs };
    assert_ne!(
        docs.cache_key(Capability::ResourcesList, "", CacheScope::Public, [0u8; 32]),
        notes.cache_key(Capability::ResourcesList, "", CacheScope::Public, [0u8; 32])
    );
}

#[test]
fn a_public_key_ignores_the_identity_a_private_one_keeps() {
    let identity = ServerProtocolIdentity {
        name: "docs",
        negotiated_protocol_version: MODERN_PROTOCOL_VERSION,
        stdio_protocol: StdioProtocol::Modern,
    };
    let public = identity.cache_key(Capability::PromptsList, "", CacheScope::Public, [7u8; 32]);
    let private = identity.cache_key(Capability::PromptsList, "", CacheScope::Private, [7u8; 32]);
    assert_eq!(public.private_auth_identity, None);
    assert_eq!(private.private_auth_identity, Some([7u8; 32]));
}

#[test]
fn a_private_feature_answer_is_filed_under_the_credential_the_request_would_carry() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let credential_store = credential_store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &credential_store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = remote();

    server.auth_credentials = Some(credentials("access-1"));
    let one = block_on(current_feature_cache_key(
        &mut server,
        prompts(CacheScope::Private),
        &lifecycle,
        unrestricted(),
        &NoEnvironment,
        0,
    ))
    .expect("the headers resolve");

    server.auth_credentials = Some(credentials("access-2"));
    let other = block_on(current_feature_cache_key(
        &mut server,
        prompts(CacheScope::Private),
        &lifecycle,
        unrestricted(),
        &NoEnvironment,
        0,
    ))
    .expect("the headers resolve");

    assert_ne!(one, other);
    assert_eq!(one.capability, Capability::PromptGet);
    assert!(http.sent().is_empty());
}

#[test]
fn a_public_feature_answer_is_the_same_answer_whoever_asks() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let credential_store = credential_store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &credential_store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = remote();

    server.auth_credentials = Some(credentials("access-1"));
    let one = block_on(current_feature_cache_key(
        &mut server,
        prompts(CacheScope::Public),
        &lifecycle,
        unrestricted(),
        &NoEnvironment,
        0,
    ))
    .expect("nothing has to be resolved for a public answer");

    server.auth_credentials = Some(credentials("access-2"));
    let other = block_on(current_feature_cache_key(
        &mut server,
        prompts(CacheScope::Public),
        &lifecycle,
        unrestricted(),
        &NoEnvironment,
        0,
    ))
    .expect("nothing has to be resolved for a public answer");

    assert_eq!(one, other);
    assert_eq!(one.private_auth_identity, None);
}

#[test]
fn every_caller_of_a_child_process_trogonai_started_files_under_the_same_identity() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let credential_store = credential_store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &credential_store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = stdio_server();

    let private = block_on(current_feature_cache_key(
        &mut server,
        prompts(CacheScope::Private),
        &lifecycle,
        unrestricted(),
        &NoEnvironment,
        0,
    ))
    .expect("a pipe has no headers to resolve");

    assert_eq!(private.private_auth_identity, Some(auth_identity_for_headers(&[])));
}
