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
use crate::elicitation::{Capabilities, LegacyUrlRetryDecision};
use crate::features::{prompts, tools};
use crate::menu_preview::{MenuPreview, PreviewSource};
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::runtime::Access;
use crate::server_runtime::catalog::{McpServerConfig, ServerCapabilities};
use crate::server_runtime::connect::BareProtocolDiagnostic;
use crate::server_runtime::credential_lifecycle::CredentialLifecycle;
use crate::server_runtime::legacy_url_interaction::{FeatureInteraction, InteractionError, Requested};
use crate::server_runtime::published_tools::{NoReservedToolNames, ToolPublication};
use crate::server_runtime::server::{NoLegacyUrlWaiters, ServerTransport};
use crate::stdio_dispatcher::Dispatcher;
use crate::streamable_http::PostSeams;
use crate::tool_subscription::ReaderFinish;

const RESOURCES: &str =
    r#"{"jsonrpc":"2.0","id":0,"result":{"resources":[{"uri":"file:///readme.md","name":"readme"}]}}"#;

const READ: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"contents":[{"uri":"file:///readme.md","text":"hello"}]}}"#;

const NO_TEMPLATES: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"resourceTemplates":[]}}"#;

const PROMPTS: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"prompts":[{"name":"greet"}]}}"#;

const RENDER: &str =
    r#"{"jsonrpc":"2.0","id":1,"result":{"messages":[{"role":"user","content":{"type":"text","text":"hello"}}]}}"#;

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

struct NeverAsked;

#[async_trait::async_trait(?Send)]
impl LegacyUrlAsk for NeverAsked {
    async fn ask(
        &mut self,
        _feature: &FeatureInteraction<'_>,
        _requested: &Requested,
    ) -> Result<LegacyUrlRetryDecision, InteractionError> {
        unreachable!("the scripted server never stops to ask for a URL")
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

fn watched(pages: &[&str], capabilities: ServerCapabilities) -> WatchedServer<'static> {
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
    WatchedServer {
        server,
        subscription: None,
    }
}

fn everything() -> ServerCapabilities {
    ServerCapabilities {
        resources: true,
        prompts: true,
        ..ServerCapabilities::default()
    }
}

fn operation<'call>(
    harness: &'call Harness,
    publication: &'call ToolPublication<'call>,
    lifecycle: &'call CredentialLifecycle<'call>,
    discovering: bool,
) -> FeatureOperation<'call, 'static> {
    FeatureOperation {
        connect: harness.connect(publication, lifecycle),
        reader: &NeverFinished,
        catalog_limits: harness.catalog_limits(),
        responder: None,
        elicitation_host: None,
        retiring: None,
        runtime: RuntimeStatus {
            discovering,
            retiring: false,
            legacy_url_generation: 0,
        },
        catalog_invalidated: false,
    }
}

fn read(
    watched: &mut WatchedServer<'static>,
    uri: &str,
    harness: &Harness,
    discovering: bool,
) -> Result<ResourceReadResult, FeatureOperationError> {
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, harness);
    let publication = harness.publication();
    block_on(read_resource(
        watched,
        uri,
        &mut HashSet::new(),
        &mut NeverAsked,
        operation(harness, &publication, &lifecycle, discovering),
    ))
}

fn render(
    watched: &mut WatchedServer<'static>,
    name: &str,
    harness: &Harness,
    discovering: bool,
) -> Result<PromptGetResult, FeatureOperationError> {
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, harness);
    let publication = harness.publication();
    block_on(get_prompt(
        watched,
        name,
        "{}",
        &mut HashSet::new(),
        &mut NeverAsked,
        operation(harness, &publication, &lifecycle, discovering),
    ))
}

#[test]
fn a_resource_the_server_publishes_is_read_under_its_uri() {
    let harness = Harness::new();
    let mut server = watched(&[RESOURCES, READ], everything());

    let answer = read(&mut server, "file:///readme.md", &harness, false).expect("the server answers the read");

    assert_eq!(answer.server_name, "docs");
    assert_eq!(answer.uri, "file:///readme.md");
    assert_eq!(answer.contents.len(), 1);
    assert!(answer.untrusted);
}

#[test]
fn a_prompt_the_server_publishes_is_rendered_under_its_name() {
    let harness = Harness::new();
    let mut server = watched(&[PROMPTS, RENDER], everything());

    let rendered = render(&mut server, "greet", &harness, false).expect("the server renders the prompt");

    assert_eq!(rendered.server_name, "docs");
    assert_eq!(rendered.name, "greet");
    assert_eq!(rendered.messages.len(), 1);
    assert!(rendered.untrusted);
}

#[test]
fn a_read_resource_previews_on_one_line_and_inserts_the_servers_bytes() {
    const MULTI_LINE_READ: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"contents":[{"uri":"file:///readme.md","text":"line one\n\nline two\u001b]0;owned\u0007"},{"uri":"file:///readme.md","blob":"AAEC"}]}}"#;
    let harness = Harness::new();
    let mut server = watched(&[RESOURCES, MULTI_LINE_READ], everything());

    let answer = read(&mut server, "file:///readme.md", &harness, false).expect("the server answers the read");
    let preview = MenuPreview::of_resource(&answer.contents);

    assert_eq!(
        preview.display(),
        "MCP resource · untrusted content\n\nline one line two\\x1b]0;owned\\x07 [binary MCP resource content omitted]"
    );
    assert_eq!(
        preview.insert(),
        "line one\n\nline two\x1b]0;owned\x07\n\n[binary MCP resource content omitted]"
    );
}

#[test]
fn a_rendered_prompt_previews_on_one_line_led_by_each_role() {
    const MULTI_LINE_RENDER: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"messages":[{"role":"user","content":{"type":"text","text":"a\nb"}},{"role":"assistant","content":{"type":"text","text":"c"}}]}}"#;
    let harness = Harness::new();
    let mut server = watched(&[PROMPTS, MULTI_LINE_RENDER], everything());

    let rendered = render(&mut server, "greet", &harness, false).expect("the server renders the prompt");
    let preview = MenuPreview::of_prompt(&rendered.messages);
    let body = preview
        .display()
        .strip_prefix(PreviewSource::Prompt.heading())
        .expect("the preview names whose words follow");

    assert!(body.starts_with("user: "), "{body}");
    assert!(body.contains(" assistant: "), "{body}");
    assert!(!body.contains('\n'), "{body}");
    assert!(preview.insert().starts_with("user: "));
    assert!(preview.insert().contains("\n\nassistant: "));
}

#[test]
fn a_run_that_is_still_finding_servers_answers_nothing() {
    let harness = Harness::new();
    let mut server = watched(&[], everything());

    assert!(matches!(
        read(&mut server, "file:///readme.md", &harness, true),
        Err(FeatureOperationError::DiscoveryInProgress)
    ));
    assert!(matches!(
        render(&mut server, "greet", &harness, true),
        Err(FeatureOperationError::DiscoveryInProgress)
    ));
}

#[test]
fn a_server_that_publishes_no_resources_is_not_read_from() {
    let harness = Harness::new();
    let mut server = watched(&[], ServerCapabilities::default());

    assert!(matches!(
        read(&mut server, "file:///readme.md", &harness, false),
        Err(FeatureOperationError::ResourcesUnsupported)
    ));
}

#[test]
fn a_server_that_publishes_no_prompts_is_not_asked_to_render() {
    let harness = Harness::new();
    let mut server = watched(&[], ServerCapabilities::default());

    assert!(matches!(
        render(&mut server, "greet", &harness, false),
        Err(FeatureOperationError::PromptsUnsupported)
    ));
}

#[test]
fn a_uri_nothing_the_server_publishes_answers_to_is_not_read() {
    let harness = Harness::new();
    let mut server = watched(&[RESOURCES, NO_TEMPLATES], everything());

    assert!(matches!(
        read(&mut server, "file:///missing.md", &harness, false),
        Err(FeatureOperationError::Identity(FeatureIdentityError::ResourceNotFound))
    ));
}

#[test]
fn a_prompt_the_server_does_not_publish_is_not_rendered() {
    let harness = Harness::new();
    let mut server = watched(&[PROMPTS], everything());

    assert!(matches!(
        render(&mut server, "farewell", &harness, false),
        Err(FeatureOperationError::Identity(FeatureIdentityError::PromptNotFound))
    ));
}
