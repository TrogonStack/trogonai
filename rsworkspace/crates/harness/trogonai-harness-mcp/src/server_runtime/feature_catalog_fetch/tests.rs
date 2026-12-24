use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedChild, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, Command, HttpTransport, NoEnvironment, SecretStore, Timer};

use super::*;
use crate::access_policy::Target;
use crate::authorization::Authorizer;
use crate::contract::McpTransport;
use crate::credential_store::CredentialStore;
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::runtime::Access;
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::server::{NoLegacyUrlWaiters, ServerTransport};
use crate::stdio_dispatcher::Dispatcher;

const DEADLINE_MS: i64 = 1_000;

const FIRST_RESOURCES: &str =
    r#"{"jsonrpc":"2.0","id":0,"result":{"resources":[{"uri":"file:///a","name":"a"}],"nextCursor":"r-page"}}"#;

const LAST_RESOURCES: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"resources":[{"uri":"file:///b","name":"b"}]}}"#;

const TEMPLATES: &str =
    r#"{"jsonrpc":"2.0","id":0,"result":{"resourceTemplates":[{"uriTemplate":"file:///{path}","name":"files"}]}}"#;

const PROMPTS: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"prompts":[{"name":"greet"}]}}"#;

struct Harness {
    transport: Arc<ScriptedTransport>,
    timer: FixedTimer,
    cancelled: AtomicBool,
    home: Arc<MemoryPrivateDir>,
    cancel: CancelToken,
    waiters: NoLegacyUrlWaiters,
    resource_limits: resources::Limits,
    prompt_limits: prompts::Limits,
}

impl Harness {
    fn new() -> Self {
        Self {
            transport: Arc::new(ScriptedTransport::new()),
            timer: FixedTimer::on(FixedClock::new()),
            cancelled: AtomicBool::new(false),
            home: MemoryPrivateDir::new(),
            cancel: CancelToken::default(),
            waiters: NoLegacyUrlWaiters,
            resource_limits: resources::Limits::default(),
            prompt_limits: prompts::Limits::default(),
        }
    }

    fn fetch<'call>(&'call self, lifecycle: &'call CredentialLifecycle<'call>) -> FeatureCatalogFetch<'call> {
        FeatureCatalogFetch {
            seams: PostSeams {
                http: self.transport.as_ref(),
                clock: self.timer.clock(),
                timer: &self.timer,
            },
            control: OperationControl::until(DEADLINE_MS, Some(&self.cancelled)),
            lifecycle,
            access: AuthEffectAccess {
                access: Access::Unrestricted,
                runtime_generation: 1,
                target: Target::ToolServer("docs"),
            },
            environment: &NoEnvironment,
            app_version: "1",
            resource_limits: &self.resource_limits,
            prompt_limits: &self.prompt_limits,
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

fn child_server(pages: &[&str]) -> McpServer {
    let mut child = ScriptedChild::new();
    for page in pages {
        child = child.saying(format!("{page}\n"));
    }
    let dispatcher =
        block_on(Dispatcher::start(&child, Command::new("server"), 1, 64 * 1024)).expect("the scripted child starts");
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    });
    server.stdio_protocol = StdioProtocol::Modern;
    server.connection.transport = ServerTransport::Stdio(Box::new(dispatcher));
    server
}

#[test]
fn a_resource_listing_that_pages_comes_back_as_one_catalog() {
    let harness = Harness::new();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = child_server(&[FIRST_RESOURCES, LAST_RESOURCES]);

    let fetched = block_on(fetch_resources(&mut server, harness.fetch(&lifecycle))).expect("both pages were answered");

    let uris: Vec<&str> = fetched
        .catalog
        .items
        .iter()
        .map(|resource| resource.uri.as_str())
        .collect();
    assert_eq!(uris, ["file:///a", "file:///b"]);
    assert!(fetched.auth_identity.is_none());
}

#[test]
fn a_template_listing_comes_back_as_one_catalog() {
    let harness = Harness::new();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = child_server(&[TEMPLATES]);

    let fetched =
        block_on(fetch_resource_templates(&mut server, harness.fetch(&lifecycle))).expect("the page was answered");

    assert_eq!(fetched.catalog.items.len(), 1);
}

#[test]
fn a_prompt_listing_comes_back_as_one_catalog() {
    let harness = Harness::new();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = child_server(&[PROMPTS]);

    let fetched = block_on(fetch_prompts(&mut server, harness.fetch(&lifecycle))).expect("the page was answered");

    assert_eq!(fetched.catalog.prompts.len(), 1);
}

#[test]
fn the_kind_picks_the_listing_that_is_read() {
    let harness = Harness::new();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = child_server(&[PROMPTS]);

    let fetched = block_on(fetch_feature_catalog_with_auth_retry(
        &mut server,
        FeatureCatalogKind::Prompts,
        harness.fetch(&lifecycle),
    ))
    .expect("the page was answered");

    assert_eq!(fetched.kind(), FeatureCatalogKind::Prompts);
}

#[test]
fn a_child_process_that_is_gone_has_no_listing_to_read() {
    let harness = Harness::new();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    });

    let refusal =
        block_on(fetch_resources(&mut server, harness.fetch(&lifecycle))).expect_err("there is nothing to ask");

    assert!(matches!(
        refusal,
        FeatureCatalogError::Request(RequestError::ConnectionClosed)
    ));
}
