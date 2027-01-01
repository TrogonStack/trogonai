//! Serving the ADR#0057 binding.
//!
//! Startup and request handling are separate on purpose. Everything that can
//! be wrong about a deployment (a module that will not load, two modules
//! claiming one command type, an events stream that does not capture a
//! module's subtree) is resolved in [`DeciderHost::start`] and refuses to
//! produce a host. What remains at request time is only what a caller can get
//! wrong, and every one of those answers with a reply rather than with
//! silence.
//!
//! Who a command runs for is read from the subject it arrived on, per
//! [ADR#0082](../../../../../docs/adr/0082-bus-principal-from-subject-and-edge-proof-of-possession.md),
//! and every execution answers to an authorizer. A deployment that configures
//! no policy of its own gets [`AdmitAnyPrincipal`], never the absence of one.

use std::collections::HashMap;
use std::error::Error as StdError;
use std::sync::Arc;

use async_nats::{Client, HeaderMap, Message, SubscribeError, jetstream};
use futures::{StreamExt as _, stream::BoxStream};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use trogon_decider_nats::{
    DuplicateWindowExceedsMaxAgeError, EnsureBucketError, EnsureStreamError, JetStreamStore, apply_duplicate_window,
    ensure_bucket, ensure_stream,
};
use trogon_decider_runtime::{
    CommandAuthorizer, CommandPrincipal, ConcurrencyAdmission, DeciderRuntime, DrainableSnapshotTaskScheduler,
    ReplayLimit, SnapshotCadence, SnapshotTaskScheduler as _,
};
use trogon_decider_wasm_runtime::{
    CommandType, DeciderRegistry, DeciderRegistryHandle, LoadWasmDeciderError, ModuleName, RegisterModuleError, Wasm,
    WasmDeciderEngine, WasmDeciderModule, WasmEngineConfig, WasmEngineError, WithSnapshotStore,
};
use trogon_decider_wit::host::CommandEnvelope;

use crate::authorizer::AdmitAnyPrincipal;
use crate::config::ServerConfig;
use crate::constants::{
    CONTENT_TYPE_HEADER, ENV_DECIDER_TENANT_POSITION, NATS_SERVICE_ERROR_CODE_HEADER, NATS_SERVICE_ERROR_HEADER,
    PROTOBUF_CONTENT_TYPE, TENANT_POSITION_ABSENT,
};
use crate::endpoint::CommandEndpoint;
use crate::event_subject::{EventSubjectError, ModuleEventSubjects};
use crate::module_reference::ModuleReference;
use crate::module_source::ModuleSource;
use crate::outcome::CommandReply;
use crate::query::{QueryDispatcher, QueryHandler};
use crate::request::CommandRequest;
use crate::tenant_position::TenantPosition;

/// Resolves one inbound message onto the module that owns it.
///
/// Separate from the execution side so every way a request can fail to route
/// is exercisable without a NATS server or a loaded module.
pub struct CommandRouter {
    endpoint: CommandEndpoint,
    registry: Arc<DeciderRegistryHandle>,
}

impl CommandRouter {
    /// Binds a router to the endpoint whose subjects name the principal, and
    /// to the routable set.
    pub const fn new(endpoint: CommandEndpoint, registry: Arc<DeciderRegistryHandle>) -> Self {
        Self { endpoint, registry }
    }

    /// The endpoint this router reads principals against, and the one the
    /// host subscribes on, so the two cannot disagree about where the
    /// principal sits.
    pub const fn endpoint(&self) -> &CommandEndpoint {
        &self.endpoint
    }

    /// The routable set this router reads. Shared, so a later activation is visible here.
    pub fn registry(&self) -> &Arc<DeciderRegistryHandle> {
        &self.registry
    }

    /// Resolves a delivery into the principal, the module and the inputs one
    /// execution needs.
    ///
    /// The principal is read from the subject first, and a subject that names
    /// nobody is refused without its payload ever being decoded: nothing a
    /// caller wrote is worth reading once it is known that nobody is acting.
    /// The request is decoded before the route is resolved: a caller that sent
    /// an unreadable envelope learns that, rather than learning "unroutable"
    /// and going to look at a deployment that is fine.
    pub fn route(
        &self,
        subject: &str,
        payload: &[u8],
        headers: Option<&HeaderMap>,
    ) -> Result<RoutedCommand, CommandReply> {
        let principal = self
            .endpoint
            .derive_principal(subject)
            .map_err(|error| CommandReply::unauthenticated(&error))?;
        let request = CommandRequest::parse(payload, headers).map_err(|error| CommandReply::invalid_request(&error))?;
        let command_type =
            CommandType::new(request.command().type_.clone()).map_err(|error| CommandReply::invalid_request(&error))?;
        let module = self
            .registry
            .route(&command_type)
            .map_err(|error| CommandReply::unroutable(&error))?;

        Ok(RoutedCommand {
            principal,
            module,
            request,
        })
    }
}

/// One delivery, resolved onto the module that will execute it.
///
/// Holds the resolved `Arc` for the rest of the dispatch, so a concurrent
/// activation cannot move this command to a different module partway through.
pub struct RoutedCommand {
    principal: CommandPrincipal,
    module: Arc<WasmDeciderModule>,
    request: CommandRequest,
}

impl std::fmt::Debug for RoutedCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoutedCommand")
            .field("principal", &self.principal)
            .field("module", self.module.name())
            .field("command_type", &self.request.command().type_)
            .finish_non_exhaustive()
    }
}

impl RoutedCommand {
    /// Who the subject named as acting.
    pub const fn principal(&self) -> &CommandPrincipal {
        &self.principal
    }

    /// The module this command resolved to.
    pub fn module(&self) -> &WasmDeciderModule {
        &self.module
    }

    /// The command as the transport delivered it.
    pub const fn request(&self) -> &CommandRequest {
        &self.request
    }
}

/// A running host: the routable set, one store per module, and the limits
/// every execution runs under.
pub struct DeciderHost {
    router: CommandRouter,
    authorizer: Box<dyn CommandAuthorizer<CommandEnvelope> + Send + Sync>,
    stores: HashMap<ModuleName, JetStreamStore<ModuleEventSubjects>>,
    snapshots: DrainableSnapshotTaskScheduler,
    snapshot_cadence: SnapshotCadence,
    admission: ConcurrencyAdmission,
    replay_limit: Option<ReplayLimit>,
    queries: Vec<QueryDispatcher>,
}

impl DeciderHost {
    /// Fetches every configured module, provisions its storage, and assembles the host.
    ///
    /// Provisioning happens once, here, against the union of every module's
    /// event subtree. A module added to the configuration later widens that
    /// union, and [`ensure_stream`] refuses an existing stream that does not
    /// already cover it, so the mismatch surfaces at startup rather than as a
    /// command whose events land nowhere.
    ///
    /// A host configured to serve several tenants is refused before anything
    /// is fetched or provisioned. Its events stream, its snapshot bucket and
    /// the principal it authorizes carry no tenant, so every tenant reaching
    /// it would read and append to the same streams.
    pub async fn start<S: ModuleSource>(
        config: &ServerConfig,
        modules: &S,
        js: jetstream::Context,
    ) -> Result<Self, StartupError> {
        ensure_one_tenant_account(config)?;
        let engine = WasmDeciderEngine::new(WasmEngineConfig::default())?;
        let modules = load_modules(&engine, modules, &config.modules).await?;
        let module_names = modules.iter().map(|module| module.name().clone()).collect::<Vec<_>>();

        let events_stream = ensure_stream(&js, events_stream_config(config, &module_names)?).await?;
        let snapshot_bucket = ensure_bucket(&js, snapshot_bucket_config(config)).await?;
        let store_builder = JetStreamStore::builder(js, events_stream, snapshot_bucket);

        let stores = module_names
            .iter()
            .map(|name| {
                let store = store_builder
                    .clone()
                    .with_subject_resolver(ModuleEventSubjects::new(name)?);
                Ok((name.clone(), store))
            })
            .collect::<Result<_, EventSubjectError>>()?;

        let mut registry = DeciderRegistry::builder();
        for module in modules {
            registry = registry.register(module)?;
        }

        Ok(Self {
            router: CommandRouter::new(config.endpoint.clone(), Arc::new(registry.build_handle())),
            authorizer: Box::new(AdmitAnyPrincipal),
            stores,
            snapshots: DrainableSnapshotTaskScheduler::new(),
            snapshot_cadence: config.snapshot_cadence,
            admission: ConcurrencyAdmission::new(config.admission_limit),
            replay_limit: config.replay_limit,
            queries: Vec::new(),
        })
    }

    /// Replaces the default authorizer with a deployment's own policy.
    ///
    /// Replaces rather than disables: no host runs an execution that skips
    /// its authorizer, so a policy is all a deployment can choose.
    #[must_use]
    pub fn with_authorizer<A>(mut self, authorizer: A) -> Self
    where
        A: CommandAuthorizer<CommandEnvelope> + Send + Sync + 'static,
    {
        self.authorizer = Box::new(authorizer);
        self
    }

    /// Adds a query endpoint this host answers alongside `Decide`.
    ///
    /// The handler owns its service and method, so each registered query has
    /// one subscription. Other deciders expose queries by registering their
    /// own handlers; the host supplies the subject principal and the transport
    /// reply shape.
    #[must_use]
    pub fn with_query_handler<H>(mut self, handler: H) -> Self
    where
        H: QueryHandler + 'static,
    {
        self.queries.push(QueryDispatcher::new(Arc::new(handler)));
        self
    }

    /// Adds a query handler that is already shared.
    #[must_use]
    pub fn with_shared_query_handler(mut self, handler: Arc<dyn QueryHandler>) -> Self {
        self.queries.push(QueryDispatcher::new(handler));
        self
    }

    /// The query endpoints this host serves.
    pub fn query_dispatchers(&self) -> &[QueryDispatcher] {
        &self.queries
    }

    /// The router this host dispatches through.
    pub const fn router(&self) -> &CommandRouter {
        &self.router
    }

    /// Runs one already-routed command to its outcome.
    pub async fn execute(&self, routed: RoutedCommand) -> CommandReply {
        let Some(store) = self.stores.get(routed.module.name()) else {
            // Unreachable while the routable set is fixed at startup, and the
            // reason this is a fault rather than a panic: the day a control
            // plane can activate a module at runtime, this is the request that
            // finds out its storage was never provisioned.
            let error = UnprovisionedModuleError {
                module_name: routed.module.name().clone(),
            };
            error!(module = %error.module_name, "routed a command to a module with no store");
            return CommandReply::internal(&error);
        };

        let headers = match crate::event_actor::actor_headers(&routed.principal) {
            Ok(headers) => headers,
            Err(error) => return CommandReply::internal(&error),
        };
        let runtime = DeciderRuntime::new(store, Wasm::new(routed.module.as_ref()))
            .with_snapshot(WithSnapshotStore::new(store, &self.snapshots, self.snapshot_cadence))
            .with_replay_limit(self.replay_limit)
            .with_admission(&self.admission)
            .with_authorizer(&*self.authorizer);

        match runtime
            .execute(routed.request.command())
            .with_headers(headers)
            .with_expected_revision(routed.request.expected_revision())
            .with_command_id(routed.request.command_id())
            .with_principal(routed.principal)
            .await
        {
            Ok(result) => CommandReply::decided(result),
            Err(error) => CommandReply::from_command_error(routed.module.name(), &error),
        }
    }

    /// Waits for every snapshot write this host scheduled to finish.
    pub async fn drain(&self) {
        self.snapshots.drain().await;
    }
}

/// Subscribes on the host's endpoint and answers until a shutdown signal.
pub async fn serve(host: Arc<DeciderHost>, client: Client, config: &ServerConfig) -> Result<(), ServeError> {
    let shutdown = CancellationToken::new();
    let shutdown_for_signal = shutdown.clone();
    drop(tokio::spawn(async move {
        trogon_std::signal::shutdown_signal().await;
        shutdown_for_signal.cancel();
    }));

    serve_until(host, client, config, shutdown).await
}

/// Subscribes on the host's endpoint and answers until `shutdown` is cancelled.
///
/// Each delivery is handled on its own task so the admission limit, not the
/// receive loop, is what bounds concurrency: a serialized loop would cap the
/// host at one in-flight command and make the limiter unobservable.
pub async fn serve_until(
    host: Arc<DeciderHost>,
    client: Client,
    config: &ServerConfig,
    shutdown: CancellationToken,
) -> Result<(), ServeError> {
    let endpoint = host.router.endpoint();
    let subscription = endpoint.subscription().to_owned();
    if let Some(query) = host
        .queries
        .iter()
        .map(QueryDispatcher::endpoint)
        .find(|query| query.prefix() != endpoint.prefix() || query.tenant() != endpoint.tenant())
    {
        return Err(ServeError::QueryScope {
            query: query.subscription().to_owned(),
            command: subscription,
        });
    }
    let commands = client
        .queue_subscribe(subscription.clone(), config.queue_group.clone())
        .await
        .map_err(|source| ServeError::Subscribe {
            pattern: subscription.clone(),
            source,
        })?;

    let mut streams: Vec<BoxStream<'static, Ingress>> = Vec::with_capacity(1 + host.queries.len());
    streams.push(commands.map(Ingress::Command).boxed());
    for query in &host.queries {
        let pattern = query.endpoint().subscription().to_owned();
        let subscriber = client
            .queue_subscribe(pattern.clone(), config.queue_group.clone())
            .await
            .map_err(|source| ServeError::Subscribe {
                pattern: pattern.clone(),
                source,
            })?;
        let query = query.clone();
        streams.push(
            subscriber
                .map(move |message| Ingress::Query(query.clone(), message))
                .boxed(),
        );
    }
    let mut ingress = futures::stream::select_all(streams);

    info!(
        subject = %subscription,
        queue_group = %config.queue_group,
        routes = host.router.registry().routes().len(),
        queries = host.queries.len(),
        "decider host subscribed",
    );

    loop {
        tokio::select! {
            () = shutdown.cancelled() => {
                info!("decider host shutdown signal received");
                break;
            }
            incoming = ingress.next() => {
                let Some(incoming) = incoming else {
                    warn!("decider host ingress subscription closed");
                    break;
                };
                match incoming {
                    Ingress::Command(message) => {
                        let host = Arc::clone(&host);
                        let client = client.clone();
                        drop(tokio::spawn(async move { handle(&host, &client, message).await }));
                    }
                    Ingress::Query(query, message) => {
                        let client = client.clone();
                        drop(tokio::spawn(async move { handle_query(query, &client, message).await }));
                    }
                }
            }
        }
    }

    drop(ingress);
    host.drain().await;
    info!("decider host shutdown complete");
    Ok(())
}

/// One delivery on one of the host's subscriptions.
enum Ingress {
    Command(Message),
    Query(QueryDispatcher, Message),
}

async fn handle_query(query: QueryDispatcher, client: &Client, message: Message) {
    let Message {
        subject,
        payload,
        reply,
        headers,
        ..
    } = message;

    let Some(reply_subject) = reply else {
        warn!(%subject, "dropped a query sent with no reply subject");
        return;
    };

    let reply = query.dispatch(subject.as_str(), &payload, headers.as_ref()).await;
    let headers = reply.headers();

    if let Err(error) = client
        .publish_with_headers(reply_subject, headers, reply.into_body().into())
        .await
    {
        error!(%subject, %error, "failed to publish a query reply");
    }
}

async fn handle(host: &DeciderHost, client: &Client, message: Message) {
    let Message {
        subject,
        payload,
        reply,
        headers,
        ..
    } = message;

    let Some(reply_subject) = reply else {
        // ADR#0057 binds commands to core request/reply only. Executing one
        // nobody is waiting on would append events whose outcome no caller
        // ever learns, which is the fire-and-forget submission path the ADR
        // rules out rather than a degraded version of this one.
        warn!(%subject, "dropped a command sent with no reply subject");
        return;
    };

    let reply = match host.router.route(subject.as_str(), &payload, headers.as_ref()) {
        Ok(routed) => host.execute(routed).await,
        Err(reply) => reply,
    };

    let mut reply_headers = HeaderMap::new();
    reply_headers.insert(CONTENT_TYPE_HEADER, PROTOBUF_CONTENT_TYPE);
    // ADR#0016: the error headers and the body are built from the one `Status`
    // this reply already holds, so a caller reading the header and a caller
    // decoding the body cannot reach different conclusions.
    if let Some(status) = reply.service_error_status() {
        reply_headers.insert(NATS_SERVICE_ERROR_CODE_HEADER, status.code.to_string());
        reply_headers.insert(NATS_SERVICE_ERROR_HEADER, status.message.clone());
    }

    if let Err(error) = client
        .publish_with_headers(reply_subject, reply_headers, reply.encode().into())
        .await
    {
        error!(%subject, outcome = reply.decision().as_str(), %error, "failed to publish a command reply");
    }
}

/// Fetches every configured reference and checks that what came back is what
/// was asked for, per ADR#0058.
///
/// The identity check is against the component's own descriptor rather than
/// against the key it was stored under, because the key is a claim the
/// publisher made and the descriptor is what the guest will actually behave
/// as. A store that has the two disagree is a store that would otherwise serve
/// one module's commands under another module's name.
async fn load_modules<S: ModuleSource>(
    engine: &WasmDeciderEngine,
    source: &S,
    references: &[ModuleReference],
) -> Result<Vec<WasmDeciderModule>, StartupError> {
    let mut modules = Vec::with_capacity(references.len());
    for reference in references {
        let bytes = source
            .fetch(reference)
            .await
            .map_err(|error| StartupError::FetchModule {
                reference: reference.clone(),
                store: source.describe(),
                source: Box::new(error),
            })?;
        let module = WasmDeciderModule::load(engine.clone(), &bytes).map_err(|error| StartupError::LoadModule {
            reference: reference.clone(),
            source: error,
        })?;
        let declared = ModuleReference::new(module.name().clone(), module.version().clone());
        if &declared != reference {
            return Err(StartupError::ModuleIdentityMismatch {
                reference: reference.clone(),
                declared,
            });
        }
        modules.push(module);
    }
    Ok(modules)
}

fn ensure_one_tenant_account(config: &ServerConfig) -> Result<(), StartupError> {
    match config.endpoint.tenant() {
        TenantPosition::Absent => Ok(()),
        TenantPosition::Wildcard => Err(StartupError::StateNotScopedByTenant {
            events_stream: config.events_stream.clone(),
            snapshot_bucket: config.snapshot_bucket.clone(),
        }),
    }
}

fn events_stream_config(
    config: &ServerConfig,
    module_names: &[ModuleName],
) -> Result<jetstream::stream::Config, StartupError> {
    let stream = jetstream::stream::Config {
        name: config.events_stream.clone(),
        subjects: module_names
            .iter()
            .map(|name| Ok(ModuleEventSubjects::new(name)?.subscription_pattern()))
            .collect::<Result<_, EventSubjectError>>()?,
        // The append path publishes every command's events as one atomic
        // batch, so a stream without it cannot store a multi-event decision.
        allow_atomic_publish: true,
        // Reads resolve the stream's current position from the stream leader
        // and replay it in order. A query must never be answered from a direct
        // get or from a mirror that may lag the stream.
        allow_direct: false,
        mirror_direct: false,
        ..Default::default()
    };

    Ok(apply_duplicate_window(stream, config.duplicate_window)?)
}

fn snapshot_bucket_config(config: &ServerConfig) -> jetstream::kv::Config {
    jetstream::kv::Config {
        bucket: config.snapshot_bucket.clone(),
        // A snapshot is a cache of a stream's fold, so only its latest
        // revision is ever read and older ones are pure storage cost.
        history: 1,
        ..Default::default()
    }
}

/// Why the host could not be assembled from its configuration.
#[derive(Debug, thiserror::Error)]
pub enum StartupError {
    /// The host was configured to serve several tenants, and nothing it would
    /// store or authorize is scoped by tenant.
    #[error(
        "a host cannot serve several tenants: events stream '{events_stream}', snapshot bucket '{snapshot_bucket}' \
         and the command principal are not scoped by tenant, so every tenant would read and append to the same \
         streams; serve one tenant account per host with {ENV_DECIDER_TENANT_POSITION}={TENANT_POSITION_ABSENT}"
    )]
    StateNotScopedByTenant {
        events_stream: String,
        snapshot_bucket: String,
    },
    /// The shared wasmtime engine could not be built.
    #[error("failed to build the wasm engine: {0}")]
    Engine(#[from] WasmEngineError),
    /// The module store could not produce a configured reference's bytes.
    #[error("failed to fetch module '{reference}' from {store}: {source}")]
    FetchModule {
        reference: ModuleReference,
        store: String,
        #[source]
        source: Box<dyn StdError + Send + Sync>,
    },
    /// A fetched component is not a loadable decider component.
    #[error("failed to load module '{reference}': {source}")]
    LoadModule {
        reference: ModuleReference,
        #[source]
        source: LoadWasmDeciderError,
    },
    /// A fetched component is not the module that was requested.
    #[error("module '{reference}' resolved to a component declaring '{declared}'")]
    ModuleIdentityMismatch {
        reference: ModuleReference,
        declared: ModuleReference,
    },
    /// A configured module's name does not form an event subject subtree.
    #[error("{0}")]
    EventSubjects(#[from] EventSubjectError),
    /// Two configured modules claim the same command type.
    #[error("{0}")]
    Register(#[from] RegisterModuleError),
    /// The requested duplicate window is wider than the stream's max age.
    #[error("{0}")]
    DuplicateWindow(#[from] DuplicateWindowExceedsMaxAgeError),
    /// The events stream could not be created or does not cover every module.
    #[error("{0}")]
    EventsStream(#[from] EnsureStreamError),
    /// The snapshot bucket could not be created or diverges from what is required.
    #[error("{0}")]
    SnapshotBucket(#[from] EnsureBucketError),
}

/// Why the host stopped serving.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The query and command subjects do not share one routing scope.
    #[error("query '{query}' must use the same prefix and tenant position as command endpoint '{command}'")]
    QueryScope { query: String, command: String },
    /// The host could not take its subscription.
    #[error("failed to subscribe on '{pattern}': {source}")]
    Subscribe {
        pattern: String,
        #[source]
        source: SubscribeError,
    },
}

/// A command routed to a module the host never provisioned storage for.
#[derive(Debug, thiserror::Error)]
#[error("module '{module_name}' is routable but has no provisioned store")]
struct UnprovisionedModuleError {
    module_name: ModuleName,
}

#[cfg(test)]
mod tests;
