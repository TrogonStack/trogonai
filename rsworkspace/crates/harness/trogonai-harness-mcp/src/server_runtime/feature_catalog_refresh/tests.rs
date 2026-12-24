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
use crate::credential_store::CredentialStore;
use crate::elicitation::Capabilities;
use crate::feature_cache::CacheKey;
use crate::features::tools;
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::connect::BareProtocolDiagnostic;
use crate::server_runtime::credential_lifecycle::CredentialLifecycle;
use crate::server_runtime::digest::auth_identity_for_headers;
use crate::server_runtime::published_tools::{NoReservedToolNames, ToolPublication};
use crate::server_runtime::server::{NoLegacyUrlWaiters, ServerTransport};
use crate::stdio_dispatcher::Dispatcher;
use crate::streamable_http::PostSeams;
use crate::tool_subscription::ReaderFinish;

const PROMPTS: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"prompts":[{"name":"greet"}]}}"#;

const TEMPLATES: &str =
    r#"{"jsonrpc":"2.0","id":0,"result":{"resourceTemplates":[{"uriTemplate":"file:///{path}","name":"files"}]}}"#;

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
    limits: tools::Limits,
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
            limits: tools::Limits::default(),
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

    fn limits(&self) -> FeatureLimits<'_> {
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

fn cache_key(server: &McpServer, kind: FeatureCatalogKind, scope: CacheScope) -> CacheKey {
    protocol_identity(server).cache_key(kind.capability(), NO_ARGUMENTS, scope, auth_identity_for_headers(&[]))
}

fn refresh(server: &mut McpServer, kind: FeatureCatalogKind, harness: &Harness) -> Result<bool, FeatureRefreshError> {
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let mut held = None;
    let mut claimed = HashSet::new();
    block_on(refresh_feature_catalog(
        server,
        kind,
        &mut held,
        &mut claimed,
        connect,
        &NeverFinished,
        harness.limits(),
    ))
}

#[test]
fn a_prompt_catalog_nobody_holds_yet_is_fetched() {
    let harness = Harness::new();
    let mut server = child_server(&[PROMPTS]);

    assert_eq!(
        block_on(refresh_prompt_catalog(
            &mut server,
            &mut None,
            &mut HashSet::new(),
            harness.connect(
                &harness.publication(),
                &lifecycle(
                    &authorizer(&harness.transport),
                    &credential_store(&harness.home),
                    &harness,
                ),
            ),
            &NeverFinished,
            harness.limits(),
        ))
        .ok(),
        Some(true)
    );
    assert_eq!(
        server
            .connection
            .features
            .prompts
            .catalog
            .as_ref()
            .map(|catalog| catalog.prompts.len()),
        Some(1)
    );
    assert_eq!(
        server
            .connection
            .features
            .prompts
            .metadata
            .map(|metadata| metadata.catalog_generation),
        Some(1)
    );
}

#[test]
fn a_catalog_that_is_still_fresh_is_served_without_asking_the_server() {
    let harness = Harness::new();
    let mut server = child_server(&[]);
    let key = cache_key(&server, FeatureCatalogKind::Prompts, CacheScope::Public);
    server.connection.features.prompts.available = true;
    server.connection.features.prompts.metadata = Some(SnapshotMetadata {
        key,
        connection_generation: 0,
        catalog_generation: 4,
        fetched_at_ms: 0,
        expires_at_ms: 600_000,
        scope: CacheScope::Public,
        freshness: Freshness::Fresh,
        refresh_attempt: 0,
        retry_at_ms: 0,
        content_digest: [1; 32],
        subscription: None,
    });

    assert_eq!(
        refresh(&mut server, FeatureCatalogKind::Prompts, &harness).ok(),
        Some(true)
    );
    assert!(server.connection.features.prompts.catalog.is_none());
    assert_eq!(
        server
            .connection
            .features
            .prompts
            .metadata
            .map(|metadata| metadata.catalog_generation),
        Some(4)
    );
}

#[test]
fn the_kind_picks_which_listing_is_refreshed() {
    let harness = Harness::new();
    let mut server = child_server(&[TEMPLATES]);

    assert_eq!(
        block_on(refresh_resource_catalog(
            &mut server,
            true,
            &mut None,
            &mut HashSet::new(),
            harness.connect(
                &harness.publication(),
                &lifecycle(
                    &authorizer(&harness.transport),
                    &credential_store(&harness.home),
                    &harness,
                ),
            ),
            &NeverFinished,
            harness.limits(),
        ))
        .ok(),
        Some(true)
    );
    assert_eq!(
        server
            .connection
            .features
            .resource_templates
            .catalog
            .as_ref()
            .map(|catalog| catalog.items.len()),
        Some(1)
    );
    assert!(server.connection.features.resources.catalog.is_none());
}

#[test]
fn a_server_that_answers_nothing_leaves_a_caller_holding_nothing_with_the_failure() {
    let harness = Harness::new();
    let mut server = child_server(&[]);

    assert!(refresh(&mut server, FeatureCatalogKind::Resources, &harness).is_err());
    assert!(server.connection.features.resources.catalog.is_none());
}
