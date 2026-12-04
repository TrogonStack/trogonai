use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedChild, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, Command, HttpTransport, NoEnvironment, SecretStore, Timer, Tracer};

use super::*;
use crate::authorization::Authorizer;
use crate::contract::McpTransport;
use crate::credential_store::CredentialStore;
use crate::elicitation::Capabilities;
use crate::features::{prompts, resources, tools};
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::runtime::Access;
use crate::server_runtime::catalog::{McpServerConfig, ServerCapabilities};
use crate::server_runtime::connect::BareProtocolDiagnostic;
use crate::server_runtime::credential_lifecycle::CredentialLifecycle;
use crate::server_runtime::published_tools::{NoReservedToolNames, ToolPublication};
use crate::server_runtime::server::{NoLegacyUrlWaiters, ServerTransport};
use crate::stdio_dispatcher::Dispatcher;
use crate::streamable_http::PostSeams;
use crate::tool_subscription::ReaderFinish;

const RESOURCES: &str =
    r#"{"jsonrpc":"2.0","id":0,"result":{"resources":[{"uri":"file:///readme.md","name":"readme"}]}}"#;

const PROMPTS: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"prompts":[{"name":"greet"}]}}"#;

const TEMPLATES: &str =
    r#"{"jsonrpc":"2.0","id":1,"result":{"resourceTemplates":[{"uriTemplate":"file:///{path}","name":"files"}]}}"#;

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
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
    tool_limits: tools::Limits,
    resource_limits: resources::Limits,
    prompt_limits: prompts::Limits,
}

impl Harness {
    fn new() -> Self {
        Self {
            transport: Arc::new(ScriptedTransport::new()),
            timer: FixedTimer::on(FixedClock::new()),
            home: MemoryPrivateDir::new(),
            cancel: CancelToken::default(),
            waiters: NoLegacyUrlWaiters,
            reserved: NoReservedToolNames,
            attach: ScriptedChild::new(),
            diagnostic: BareProtocolDiagnostic,
            tracer: Tracer::disabled(),
            tool_limits: tools::Limits::default(),
            resource_limits: resources::Limits::default(),
            prompt_limits: prompts::Limits::default(),
        }
    }

    fn publication(&self) -> ToolPublication<'_> {
        ToolPublication {
            server_name: "docs",
            server_instructions: None,
            transport: McpTransport::Stdio,
            protocol: StdioProtocol::Modern,
            reserved: &self.reserved,
            tracer: &self.tracer,
        }
    }

    fn catalog_limits(&self) -> FeatureLimits<'_> {
        FeatureLimits {
            resources: &self.resource_limits,
            prompts: &self.prompt_limits,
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
                target: Target::FeatureServer("docs"),
            },
            waiters: &self.waiters,
            environment: &NoEnvironment,
            app_version: "1.2.3",
            limits: &self.tool_limits,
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

fn child_server(pages: &[&str], capabilities: ServerCapabilities) -> McpServer {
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
    server.connection.capabilities = capabilities;
    server
}

fn everything() -> ServerCapabilities {
    ServerCapabilities {
        resources: true,
        prompts: true,
        completion: true,
        ..ServerCapabilities::default()
    }
}

fn query<'call>(
    harness: &'call Harness,
    publication: &'call ToolPublication<'call>,
    lifecycle: &'call CredentialLifecycle<'call>,
    discovering: bool,
) -> FeatureQuery<'call, 'call> {
    FeatureQuery {
        connect: harness.connect(publication, lifecycle),
        reader: &NeverFinished,
        catalog_limits: harness.catalog_limits(),
        discovering,
    }
}

fn resources(
    server: &mut McpServer,
    listing: ResourceListing,
    harness: &Harness,
    discovering: bool,
) -> Result<ResourceCatalogResult, FeatureQueryError> {
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, harness);
    let publication = harness.publication();
    block_on(list_resources(
        server,
        listing,
        &mut None,
        &mut HashSet::new(),
        query(harness, &publication, &lifecycle, discovering),
    ))
}

fn prompts_of(
    server: &mut McpServer,
    harness: &Harness,
    discovering: bool,
) -> Result<PromptCatalogResult, FeatureQueryError> {
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, harness);
    let publication = harness.publication();
    block_on(list_prompts(
        server,
        &mut None,
        &mut HashSet::new(),
        query(harness, &publication, &lifecycle, discovering),
    ))
}

#[test]
fn the_resources_a_server_publishes_are_listed_under_its_name() {
    let harness = Harness::new();
    let mut server = child_server(&[RESOURCES], everything());

    let listed =
        resources(&mut server, ResourceListing::Concrete, &harness, false).expect("the server publishes one resource");

    assert_eq!(listed.items.len(), 1);
    assert_eq!(listed.items[0].server_name, "docs");
    assert_eq!(listed.items[0].uri, "file:///readme.md");
    assert!(!listed.items[0].is_template);
}

#[test]
fn the_templates_a_server_publishes_are_listed_without_its_resources() {
    let harness = Harness::new();
    let mut server = child_server(&[RESOURCES, TEMPLATES], everything());

    let listed =
        resources(&mut server, ResourceListing::Templates, &harness, false).expect("the server publishes one template");

    assert_eq!(listed.items.len(), 1);
    assert_eq!(listed.items[0].uri, "file:///{path}");
    assert!(listed.items[0].is_template);
}

#[test]
fn the_prompts_a_server_publishes_are_listed_under_its_name() {
    let harness = Harness::new();
    let mut server = child_server(&[PROMPTS], everything());

    let listed = prompts_of(&mut server, &harness, false).expect("the server publishes one");

    assert_eq!(listed.items.len(), 1);
    assert_eq!(listed.items[0].server_name, "docs");
    assert_eq!(listed.items[0].name, "greet");
}

#[test]
fn a_run_that_is_still_finding_servers_lists_nothing() {
    let harness = Harness::new();
    let mut server = child_server(&[], everything());

    assert!(matches!(
        resources(&mut server, ResourceListing::Concrete, &harness, true),
        Err(FeatureQueryError::DiscoveryInProgress)
    ));
    assert!(matches!(
        prompts_of(&mut server, &harness, true),
        Err(FeatureQueryError::DiscoveryInProgress)
    ));
}

#[test]
fn a_server_that_publishes_no_resources_is_not_asked_for_them() {
    let harness = Harness::new();
    let mut server = child_server(&[], ServerCapabilities::default());

    assert!(matches!(
        resources(&mut server, ResourceListing::Concrete, &harness, false),
        Err(FeatureQueryError::ResourcesUnsupported)
    ));
}

#[test]
fn a_server_that_publishes_no_prompts_is_not_asked_for_them() {
    let harness = Harness::new();
    let mut server = child_server(&[], ServerCapabilities::default());

    assert!(matches!(
        prompts_of(&mut server, &harness, false),
        Err(FeatureQueryError::PromptsUnsupported)
    ));
}
