use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedReply, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, HttpTransport, NoEnvironment, SecretStore, Timer};
use trogonai_harness_types::Credential;

use super::*;
use crate::access_policy::{Target, View};
use crate::authorization::Authorizer;
use crate::contract::McpTransport;
use crate::credential_store::CredentialStore;
use crate::credentials::Credentials;
use crate::operation_control::OperationControl;
use crate::runtime::{Access, LiveViewProvider, ResolvedLiveView, RuntimeError, ScopedAccess};
use crate::server_runtime::catalog::{McpServerConfig, ServerState};
use crate::server_runtime::server::NoLegacyUrlWaiters;
use crate::streamable_http::{EventSinks, PROTOCOL_VERSION, ResponseLimits, StatusAllowances};

const ENDPOINT: &str = "https://example.test/mcp";
const DEADLINE_MS: i64 = 1_000;
const CHALLENGE: &str = r#"Bearer realm="mcp""#;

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

fn request_body() -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{{"_meta":{{"io.modelcontextprotocol/protocolVersion":"{PROTOCOL_VERSION}","io.modelcontextprotocol/clientInfo":{{"name":"trogonai","version":"1"}},"io.modelcontextprotocol/clientCapabilities":{{}}}}}}}}"#
    )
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

fn view() -> View {
    View {
        owner_id: "owner".to_owned(),
        parent_id: "parent".to_owned(),
        runtime_generation: 1,
        features_visible: true,
        servers: vec![crate::access_policy::ServerIdentity {
            authority_id: 0,
            name: "docs".to_owned(),
            source: crate::contract::ConfigSource::Profile,
            scope: crate::contract::ConfigScope::Profile,
            connection_generation: 1,
            catalog_generation: 1,
            auth_generation: 1,
        }],
        tools: vec![crate::access_policy::ToolIdentity {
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

struct Harness {
    transport: Arc<ScriptedTransport>,
    timer: FixedTimer,
    cancelled: AtomicBool,
    home: Arc<MemoryPrivateDir>,
    cancel: CancelToken,
    waiters: NoLegacyUrlWaiters,
}

impl Harness {
    fn answering(reply: ScriptedReply) -> Self {
        Self {
            transport: Arc::new(ScriptedTransport::new().answering(reply)),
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

    fn options<'call>(&'call self, body: &'call str) -> PostOptions<'call> {
        PostOptions {
            url: ENDPOINT,
            static_headers: &[],
            request_body: body,
            input_schema_json: None,
            limits: ResponseLimits {
                max_response_bytes: 64 * 1024,
                max_event_bytes: 8 * 1024,
            },
            allowances: StatusAllowances::default(),
            sinks: EventSinks {
                progress: None,
                notifications: None,
            },
            long_lived: false,
            control: OperationControl::until(DEADLINE_MS, Some(&self.cancelled)),
        }
    }
}

fn answered(status: u16, body: &str) -> ScriptedReply {
    ScriptedReply::new(status)
        .header("content-type", "application/json")
        .body(body.as_bytes())
}

#[test]
fn an_answered_request_comes_back_with_the_identity_it_went_out_under() {
    let harness = Harness::answering(answered(200, r#"{"jsonrpc":"2.0","id":1,"result":{}}"#));
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &harness.waiters,
        cancel: &harness.cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = remote();
    server.auth_credentials = Some(credentials("access-1"));
    let body = request_body();

    let answered = block_on(authenticated_post(
        &mut server,
        harness.seams(),
        harness.options(&body),
        PostAuthorization {
            lifecycle: &lifecycle,
            access: AuthEffectAccess {
                access: Access::Unrestricted,
                runtime_generation: 1,
                target: Target::ToolServer("docs"),
            },
            retry_policy: AuthRetryPolicy::Safe,
            environment: &NoEnvironment,
        },
        unguarded(),
    ))
    .expect("the server answered");

    assert_eq!(answered.response.body, r#"{"jsonrpc":"2.0","id":1,"result":{}}"#);
    assert_ne!(answered.identity, auth_identity_for_headers(&[]));
}

#[test]
fn an_authentication_failure_after_a_sent_tool_request_is_not_a_before_send_failure() {
    let endpoint = "http://127.0.0.1:8931/mcp";
    let mut harness = Harness::answering(ScriptedReply::new(200));
    harness.transport = Arc::new(
        ScriptedTransport::new()
            .answering(ScriptedReply::new(401).header(
                "www-authenticate",
                "Bearer resource_metadata=\"http://127.0.0.1:8931/metadata\"",
            ))
            .answering(ScriptedReply::new(503)),
    );
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &harness.waiters,
        cancel: &harness.cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = remote();
    server.config.url = Some(endpoint.to_owned());
    let mut grant = credentials("access-1");
    grant.endpoint = endpoint.to_owned();
    grant.resource = endpoint.to_owned();
    server.auth_credentials = Some(grant);
    let mut body: serde_json::Value = serde_json::from_str(&request_body()).unwrap();
    body["method"] = "tools/call".into();
    body["params"]["name"] = "read".into();
    body["params"]["arguments"] = serde_json::json!({});
    let body = body.to_string();
    let mut options = harness.options(&body);
    options.url = endpoint;
    options.input_schema_json = Some("{}");
    let environment = trogonai_harness_host::MapEnvironment::new().with("TROGONAI_AGENT_E2E_MCP_AUTH_AUTOMATE", "1");
    let refusal = block_on(authenticated_post(
        &mut server,
        harness.seams(),
        options,
        PostAuthorization {
            lifecycle: &lifecycle,
            access: AuthEffectAccess {
                access: Access::Unrestricted,
                runtime_generation: 1,
                target: Target::ToolServer("docs"),
            },
            retry_policy: AuthRetryPolicy::Never,
            environment: &environment,
        },
        unguarded(),
    ))
    .expect_err("authentication metadata is temporarily unavailable after the request was sent");
    assert!(
        matches!(
            refusal,
            AuthenticatedPostError::Credential(CredentialError::Authorization(
                crate::authorization::AuthorizationError::ResourceMetadataUnavailable
            ))
        ),
        "{refusal:?}"
    );
    assert_eq!(harness.transport.sent().len(), 2);
    let sent = harness.transport.sent();
    assert!(
        std::str::from_utf8(sent[0].body.as_deref().unwrap())
            .unwrap()
            .contains("tools/call")
    );
    assert_eq!(sent[1].url, "http://127.0.0.1:8931/metadata");
    assert!(!matches!(refusal, AuthenticatedPostError::CredentialBeforeSend(_)));
}

#[test]
fn a_refusal_nobody_can_answer_leaves_the_instruction_to_authorize_the_server() {
    let harness = Harness::answering(ScriptedReply::new(401).header("www-authenticate", CHALLENGE));
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &harness.waiters,
        cancel: &harness.cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = remote();
    server.auth_credentials = Some(credentials("access-1"));
    let body = request_body();

    let refusal = block_on(authenticated_post(
        &mut server,
        harness.seams(),
        harness.options(&body),
        PostAuthorization {
            lifecycle: &lifecycle,
            access: AuthEffectAccess {
                access: Access::Unrestricted,
                runtime_generation: 1,
                target: Target::ToolServer("docs"),
            },
            retry_policy: AuthRetryPolicy::Safe,
            environment: &NoEnvironment,
        },
        unguarded(),
    ))
    .expect_err("a server nothing can be renewed for stays refused");

    assert!(matches!(
        refusal,
        AuthenticatedPostError::Credential(CredentialError::AuthenticationRequired)
    ));
    assert_eq!(server.state, ServerState::Failed);
    assert!(server.pending_auth_challenge.is_some());
    assert_eq!(server.auth_generation, 1);
}

#[test]
fn a_narrower_caller_provoking_a_refusal_is_told_to_get_its_own_credential() {
    let harness = Harness::answering(ScriptedReply::new(401).header("www-authenticate", CHALLENGE));
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &harness.waiters,
        cancel: &harness.cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = remote();
    server.auth_credentials = Some(credentials("access-1"));
    let captured = view();
    let provider = live();
    let body = request_body();

    let refusal = block_on(authenticated_post(
        &mut server,
        harness.seams(),
        harness.options(&body),
        PostAuthorization {
            lifecycle: &lifecycle,
            access: AuthEffectAccess {
                access: Access::Scoped(ScopedAccess {
                    captured: &captured,
                    admission_authority_generation: 5,
                    live: &provider,
                    action_authority_generation: 0,
                }),
                runtime_generation: 1,
                target: Target::ToolServer("docs"),
            },
            retry_policy: AuthRetryPolicy::Safe,
            environment: &NoEnvironment,
        },
        unguarded(),
    ))
    .expect_err("a narrower caller may not renew what everybody shares");

    assert!(matches!(
        refusal,
        AuthenticatedPostError::Credential(CredentialError::AuthenticationRequired)
    ));
    assert_eq!(server.state, ServerState::Disconnected);
    assert!(server.pending_auth_challenge.is_none());
    assert_eq!(server.auth_generation, 0);
}
