//! Top-level `Client` entry point.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;

use crate::cancellation::{
    CancelOptions, CancelRequestResult, CancellationClient, CancellationStatus, ReconcileOptions,
    DEFAULT_CLEANUP_TIMEOUT,
};
use crate::connect_network::{ConnectNetwork, DEFAULT_CONNECT_BODY_LIMIT};
use crate::context::DependencyMap;
use crate::engine::{EngineInfo, EngineRequirements};
use crate::error::Result;
use crate::events::{EventStatsSlot, WorkerEventObserver, WorkerEventStats};
use crate::network::{LocalNetwork, Network, Transport};
use crate::objects::{ActorClient, ActorWorker, ObjectDefinition, ObjectHandle};
use crate::promises::{Handle, PromiseClient};
#[cfg(feature = "payload-protection")]
use crate::protection::{PayloadCodec, PayloadProtection};
use crate::replay::ReplayReport;
use crate::retry::{RetryAccounting, RetryAttemptScope, RetryPolicy};
use crate::schedules::ScheduleClient;
use crate::signals::SignalClient;
use crate::wire::{validate_function_version, FUNCTION_VERSION_TAG};
use crate::worker::{
    ReadinessTracker, RegistrationOptions, Registry, Worker, WorkerConfig, WorkerReadiness,
    WorkerResourceCounts,
};

/// Configuration for constructing a `Client` instance.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// NATS server URL (e.g. `nats://127.0.0.1:4222`).
    pub url: String,
    /// Connect-RPC HTTP base URL (e.g. `"http://127.0.0.1:8080"`).
    pub http_url: String,
    /// Worker group name (default: `"default"`).
    pub group: String,
    /// Process ID identifying this instance (default: random hex).
    pub pid: String,
    /// Task lease TTL in milliseconds (default: 30 000).
    pub ttl: i64,
    /// Elapsed-time budget for one Connect-RPC request (default: 30 seconds).
    pub request_timeout: Duration,
    /// Encoded HTTP request-body ceiling checked before sending
    /// (default: 4,194,304 bytes).
    pub http_body_limit: usize,
    /// Upper bound for one worker cleanup hook (default: 10 seconds).
    pub cleanup_timeout: Duration,
    /// Capabilities the worker must observe before it subscribes.
    pub required_capabilities: BTreeSet<String>,
    /// Capabilities the worker can use when present. Missing optional
    /// capabilities do not block admission.
    pub optional_capabilities: BTreeSet<String>,
    /// Payload-protection keyrings keyed by origin.
    #[cfg(feature = "payload-protection")]
    pub payload_protection: Option<PayloadProtection>,
}

/// Options for starting one workflow run.
#[derive(Debug, Clone, Default)]
pub struct StartOptions {
    version: Option<String>,
}

impl StartOptions {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the deployment version of the function to invoke.
    pub fn version(mut self, version: impl Into<String>) -> Self {
        self.version = Some(version.into());
        self
    }

    fn validated_version(&self) -> Result<Option<&str>> {
        if let Some(version) = self.version.as_deref() {
            validate_function_version(version).map_err(crate::error::ClientError::Terminal)?;
        }
        Ok(self.version.as_deref())
    }
}

/// Alias naming the workflow-specific purpose of [`StartOptions`].
pub type WorkflowStartOptions = StartOptions;

impl ClientConfig {
    pub fn new(url: impl Into<String>, http_url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            http_url: http_url.into(),
            group: "default".to_owned(),
            pid: new_pid(),
            ttl: 30_000,
            request_timeout: Duration::from_secs(30),
            http_body_limit: DEFAULT_CONNECT_BODY_LIMIT,
            cleanup_timeout: DEFAULT_CLEANUP_TIMEOUT,
            required_capabilities: BTreeSet::new(),
            optional_capabilities: BTreeSet::new(),
            #[cfg(feature = "payload-protection")]
            payload_protection: None,
        }
    }

    /// Configure protected payload encoding for this origin.
    #[cfg(feature = "payload-protection")]
    pub fn payload_protection(mut self, protection: PayloadProtection) -> Self {
        self.payload_protection = Some(protection);
        self
    }

    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = group.into();
        self
    }

    pub fn pid(mut self, pid: impl Into<String>) -> Self {
        self.pid = pid.into();
        self
    }

    pub fn ttl(mut self, ttl: i64) -> Self {
        self.ttl = ttl;
        self
    }

    pub fn request_timeout(mut self, request_timeout: Duration) -> Self {
        self.request_timeout = request_timeout;
        self
    }

    pub fn http_body_limit(mut self, http_body_limit: usize) -> Self {
        self.http_body_limit = http_body_limit;
        self
    }

    pub fn cleanup_timeout(mut self, cleanup_timeout: Duration) -> Self {
        self.cleanup_timeout = cleanup_timeout;
        self
    }

    pub fn required_capabilities<I, S>(mut self, capabilities: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.required_capabilities = capabilities.into_iter().map(Into::into).collect();
        self
    }

    pub fn optional_capabilities<I, S>(mut self, capabilities: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.optional_capabilities = capabilities.into_iter().map(Into::into).collect();
        self
    }

    pub fn engine_requirements(mut self, requirements: EngineRequirements) -> Self {
        self.required_capabilities = requirements.required_capabilities().clone();
        self.optional_capabilities = requirements.optional_capabilities().clone();
        self
    }
}

fn new_pid() -> String {
    use rand::RngCore;
    let mut b = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|byte| format!("{:02x}", byte)).collect()
}

// ─── Client ───────────────────────────────────────────────────────────────────

/// The main SDK entry point.
pub struct Client {
    config: ClientConfig,
    transport: Arc<Transport>,
    registry: Registry,
    deps: Arc<DependencyMap>,
    max_concurrency: Option<usize>,
    engine_requirements: EngineRequirements,
    readiness: Arc<ReadinessTracker>,
    delivery_network: Option<Arc<dyn Network>>,
    operational_events: Option<Arc<dyn WorkerEventObserver>>,
    event_stats: Arc<EventStatsSlot>,
    retry_accounting: Arc<RetryAccounting>,
    #[cfg(feature = "payload-protection")]
    payload_protection: Option<PayloadProtection>,
}

#[cfg(feature = "payload-protection")]
fn validate_transport_origin(config: &ClientConfig, network: &Arc<dyn Network>) -> Result<()> {
    if config.payload_protection.is_none() {
        return Ok(());
    }
    let Some(transport_origin) = network.routing_origin() else {
        return Ok(());
    };
    if transport_origin == config.group {
        return Ok(());
    }
    Err(crate::error::ClientError::UnsupportedEnvelope {
        reason: "invalid_value".to_owned(),
        alias: None,
        origin: config.group.clone(),
        field: None,
        promise_id: None,
    })
}

impl Client {
    /// Return a ready-to-use `Client` instance.
    ///
    /// All SDK requests go over Connect-RPC HTTP (`config.http_url`). Work
    /// delivery (execute/unblock subscriptions) stays on NATS (`config.url`),
    /// which is connected lazily on first use.  This function no longer
    /// establishes the NATS connection eagerly and therefore never fails due to
    /// an unreachable NATS server.
    pub async fn connect(config: ClientConfig) -> Result<Self> {
        if config.http_body_limit == 0 {
            return Err(crate::error::ClientError::Terminal(
                "http_body_limit must be positive".to_owned(),
            ));
        }
        #[cfg(feature = "payload-protection")]
        let codec = PayloadCodec::for_origin(&config.group, config.payload_protection.as_ref())?;
        let network: Arc<dyn crate::network::Network> = Arc::new(
            ConnectNetwork::with_timeout(
                &config.url,
                config.group.clone(),
                config.http_url.clone(),
                config.request_timeout,
            )
            .with_body_limit(config.http_body_limit),
        );
        #[cfg(feature = "payload-protection")]
        validate_transport_origin(&config, &network)?;
        #[cfg(feature = "payload-protection")]
        let transport = Arc::new(Transport::with_codec(
            network.clone(),
            config.group.clone(),
            codec,
        ));
        #[cfg(not(feature = "payload-protection"))]
        let transport = Arc::new(Transport::new(network.clone(), config.group.clone()));
        let engine_requirements = EngineRequirements::new()
            .required(config.required_capabilities.clone())
            .optional(config.optional_capabilities.clone());
        #[cfg(feature = "payload-protection")]
        let payload_protection = config.payload_protection.clone();
        Ok(Self {
            config,
            transport,
            registry: Registry::new(),
            deps: Arc::new(DependencyMap::new()),
            max_concurrency: None,
            engine_requirements,
            readiness: Arc::new(ReadinessTracker::default()),
            delivery_network: None,
            operational_events: None,
            event_stats: Arc::new(EventStatsSlot::default()),
            retry_accounting: Arc::new(RetryAccounting::default()),
            #[cfg(feature = "payload-protection")]
            payload_protection,
        })
    }

    /// Build a client over an application-owned network.
    ///
    /// The network carries requests and delivery subscriptions. The client
    /// does not close it. This is the path for an application that supplies
    /// its own NATS client through [`crate::network::NatsNetwork::from_client`].
    pub fn with_network(config: ClientConfig, network: Arc<dyn Network>) -> Self {
        Self::try_with_network(config, network).expect("payload protection configuration")
    }

    /// Fallible form of [`Client::with_network`].
    pub fn try_with_network(config: ClientConfig, network: Arc<dyn Network>) -> Result<Self> {
        #[cfg(feature = "payload-protection")]
        validate_transport_origin(&config, &network)?;
        #[cfg(feature = "payload-protection")]
        let codec = PayloadCodec::for_origin(&config.group, config.payload_protection.as_ref())?;
        #[cfg(feature = "payload-protection")]
        let transport = Arc::new(Transport::with_codec(
            network.clone(),
            config.group.clone(),
            codec,
        ));
        #[cfg(not(feature = "payload-protection"))]
        let transport = Arc::new(Transport::new(network.clone(), config.group.clone()));
        let engine_requirements = EngineRequirements::new()
            .required(config.required_capabilities.clone())
            .optional(config.optional_capabilities.clone());
        #[cfg(feature = "payload-protection")]
        let payload_protection = config.payload_protection.clone();
        Ok(Self {
            config,
            transport,
            registry: Registry::new(),
            deps: Arc::new(DependencyMap::new()),
            max_concurrency: None,
            engine_requirements,
            readiness: Arc::new(ReadinessTracker::default()),
            delivery_network: Some(network),
            operational_events: None,
            event_stats: Arc::new(EventStatsSlot::default()),
            retry_accounting: Arc::new(RetryAccounting::default()),
            #[cfg(feature = "payload-protection")]
            payload_protection,
        })
    }

    /// Build an in-process `Client` instance backed by `LocalNetwork`.
    ///
    /// No NATS connection is required. Suitable for unit tests.
    pub fn local() -> Self {
        let config = ClientConfig::new("local://", "http://local")
            .group("local")
            .pid(new_pid());
        Self::local_with_config(config)
    }

    /// Build an in-process client with an explicit configuration.
    pub fn local_with_config(config: ClientConfig) -> Self {
        let network = Arc::new(LocalNetwork::new());
        #[cfg(feature = "payload-protection")]
        let codec = PayloadCodec::for_origin(&config.group, config.payload_protection.as_ref())
            .expect("payload protection configuration");
        #[cfg(feature = "payload-protection")]
        let transport = Arc::new(Transport::with_codec(
            network.clone(),
            config.group.clone(),
            codec,
        ));
        #[cfg(not(feature = "payload-protection"))]
        let transport = Arc::new(Transport::new(network.clone(), config.group.clone()));
        #[cfg(feature = "payload-protection")]
        let payload_protection = config.payload_protection.clone();
        Self {
            config,
            transport,
            registry: Registry::new(),
            deps: Arc::new(DependencyMap::new()),
            max_concurrency: None,
            engine_requirements: EngineRequirements::new(),
            readiness: Arc::new(ReadinessTracker::default()),
            delivery_network: Some(network),
            operational_events: None,
            event_stats: Arc::new(EventStatsSlot::default()),
            retry_accounting: Arc::new(RetryAccounting::default()),
            #[cfg(feature = "payload-protection")]
            payload_protection,
        }
    }

    /// Build an in-process client protected for origin `local`.
    #[cfg(feature = "payload-protection")]
    pub fn local_with_protection(protection: PayloadProtection) -> Self {
        let config = ClientConfig::new("local://", "http://local")
            .group("local")
            .pid(new_pid())
            .payload_protection(protection);
        Self::local_with_config(config)
    }

    /// Register the observer for this client's worker operational events.
    ///
    /// The observer runs on a dedicated thread behind a bounded queue. It does
    /// not receive identifiers or payloads. Without this option the worker
    /// performs no event work.
    pub fn with_operational_events<O>(mut self, observer: O) -> Self
    where
        O: WorkerEventObserver + 'static,
    {
        self.operational_events = Some(Arc::new(observer));
        self
    }

    /// Process-local observer delivery counters for the current or most
    /// recent worker run.
    pub fn operational_event_stats(&self) -> WorkerEventStats {
        self.event_stats.snapshot()
    }

    /// Bound active worker handlers in this process. Deliveries beyond the
    /// bound wait for a local permit before acquiring a task lease, so they
    /// remain eligible for other workers until then.
    pub fn max_concurrency(mut self, max: usize) -> anyhow::Result<Self> {
        anyhow::ensure!(max > 0, "worker max_concurrency must be positive");
        self.max_concurrency = Some(max);
        Ok(self)
    }

    /// Configure capabilities that must be present before worker startup.
    pub fn required_capabilities<I, S>(mut self, capabilities: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.engine_requirements = self.engine_requirements.required(capabilities);
        self
    }

    /// Configure capabilities the worker can use when present.
    pub fn optional_capabilities<I, S>(mut self, capabilities: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.engine_requirements = self.engine_requirements.optional(capabilities);
        self
    }

    pub fn with_engine_requirements(mut self, requirements: EngineRequirements) -> Self {
        self.engine_requirements = requirements;
        self
    }

    pub fn engine_requirements(&self) -> &EngineRequirements {
        &self.engine_requirements
    }

    /// Return the discovery contract of the engine instance that answers.
    pub async fn engine_info(&self) -> Result<EngineInfo> {
        let info = crate::engine::discover_engine(&self.transport).await?;
        self.retry_accounting.observe_engine_info(&info);
        Ok(info)
    }

    /// Alias for [`Client::engine_info`].
    pub async fn discover_engine(&self) -> Result<EngineInfo> {
        self.engine_info().await
    }

    /// Return the workflow sub-client (the primary API for starting and querying workflows).
    pub fn workflows(&self) -> WorkflowClient<'_> {
        WorkflowClient { client: self }
    }

    /// Return the promise sub-client (low-level escape hatch).
    pub fn promises(&self) -> PromiseClient {
        PromiseClient::new(self.transport.clone())
    }

    /// Return the schedule sub-client.
    pub fn schedules(&self) -> ScheduleClient {
        ScheduleClient::new(self.transport.clone())
    }

    /// Bind a durable object to this client's origin and an application key.
    pub fn object<S: Serialize + serde::de::DeserializeOwned>(
        &self,
        definition: &ObjectDefinition<S>,
        key: impl Into<String>,
    ) -> Result<ObjectHandle<S>> {
        ObjectHandle::bind(self.transport.clone(), definition, key.into())
    }

    /// Submit and inspect durable invocations for a single actor key.
    pub fn actor(&self, name: impl Into<String>, key: impl Into<String>) -> Result<ActorClient> {
        ActorClient::new(self.transport.clone(), name.into(), key.into())
    }

    /// Create a pull worker for registered methods on any key of this object.
    pub fn actor_worker<S: Serialize + serde::de::DeserializeOwned + Send + 'static>(
        &self,
        definition: &ObjectDefinition<S>,
    ) -> Result<ActorWorker<S>> {
        ActorWorker::new(self.transport.clone(), definition)
    }

    /// Return the durable signal inbox sub-client.
    ///
    /// Signals are available on engines that advertise
    /// `signal.inbox.v1`. The in-process local backend does not implement
    /// them.
    pub fn signals(&self) -> SignalClient {
        SignalClient::new(self.transport.clone())
    }

    /// Return the durable run cancellation sub-client.
    pub fn cancellations(&self) -> CancellationClient {
        CancellationClient::new(self.transport.clone())
    }

    /// Cancel a run by id.
    pub async fn cancel_run(
        &self,
        run_id: &str,
        options: CancelOptions,
    ) -> Result<CancelRequestResult> {
        self.cancellations().cancel(run_id, options).await
    }

    /// Read a run's cancellation record and current root promise.
    pub async fn cancellation(&self, run_id: &str) -> Result<CancellationStatus> {
        self.cancellations().get(run_id).await
    }

    /// Reconcile a run's external effect after cancellation.
    pub async fn reconcile_cancellation(
        &self,
        run_id: &str,
        options: ReconcileOptions,
    ) -> Result<CancellationStatus> {
        self.cancellations().reconcile(run_id, options).await
    }

    /// Application failures charged to `task_id` in this client's worker.
    ///
    /// With run-wide accounting this reads the retained count after the
    /// worker acquires the task. With the worker-local fallback it reads only
    /// this process's count and a replacement starts at `0`.
    pub fn retry_attempt(&self, task_id: &str) -> u32 {
        self.registry.retry_attempt(task_id)
    }

    /// Where the application retry budget is accounted after capability
    /// resolution. Before the first task this reports `worker-local` rather
    /// than claiming durability.
    pub fn retry_accounting_mode(&self) -> RetryAttemptScope {
        self.retry_accounting.mode()
    }

    #[doc(hidden)]
    pub fn __resource_counts_for_test(&self) -> WorkerResourceCounts {
        let mut counts = self.readiness.__resource_counts_for_test();
        counts.registry_failure_entries = self.registry.__failure_entries_for_test();
        counts
    }

    /// Synchronous readiness of the worker started by this client.
    ///
    /// This does not block, does not await, and does not start a request.
    pub fn readiness(&self) -> WorkerReadiness {
        self.readiness.snapshot()
    }

    /// Register a typed dependency that can be retrieved inside durable
    /// functions via `ctx.get_dependency::<T>()`.
    pub fn insert_dependency<T: Send + Sync + 'static>(&mut self, value: T) {
        Arc::get_mut(&mut self.deps)
            .expect("insert_dependency called after cloning; call before start()")
            .insert(value);
    }

    /// Register a named durable function with the default retry policy.
    pub fn register<F, Fut>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(crate::context::Context, Vec<crate::wire::Value>) -> Fut + Send + Sync + 'static,
        Fut:
            std::future::Future<Output = crate::error::Result<crate::wire::Value>> + Send + 'static,
    {
        self.registry.register(name, f);
    }

    /// Register a named durable function with an explicit retry policy.
    pub fn register_with_policy<F, Fut>(
        &mut self,
        name: impl Into<String>,
        f: F,
        policy: RetryPolicy,
    ) where
        F: Fn(crate::context::Context, Vec<crate::wire::Value>) -> Fut + Send + Sync + 'static,
        Fut:
            std::future::Future<Output = crate::error::Result<crate::wire::Value>> + Send + 'static,
    {
        self.registry.register_with_policy(name, f, policy);
    }

    /// Register a named durable function with explicit [`RegistrationOptions`],
    /// for example to declare it not idempotent.
    pub fn register_with_options<F, Fut>(
        &mut self,
        name: impl Into<String>,
        f: F,
        options: RegistrationOptions,
    ) where
        F: Fn(crate::context::Context, Vec<crate::wire::Value>) -> Fut + Send + Sync + 'static,
        Fut:
            std::future::Future<Output = crate::error::Result<crate::wire::Value>> + Send + 'static,
    {
        self.registry.register_with_options(name, f, options);
    }

    /// Replay the execution rooted at `root_id` with the registered code,
    /// without writing anything. See [`crate::replay`].
    pub async fn replay(&self, root_id: &str) -> Result<ReplayReport> {
        crate::replay::replay(self.transport.clone(), &self.registry, root_id).await
    }

    /// Replay every pending root run of `function` against the registered
    /// code. See [`crate::replay::replay_pending`].
    pub async fn replay_pending(
        &self,
        function: &str,
        options: crate::replay::PendingOptions,
    ) -> Result<crate::replay::PendingReport> {
        crate::replay::replay_pending(self.transport.clone(), &self.registry, function, options)
            .await
    }

    /// Start the worker loop (blocks until subscription closes).
    pub async fn start(&self) -> Result<()> {
        self.start_until(std::future::pending::<()>()).await
    }

    /// Start the worker until `shutdown` resolves, joining active handlers
    /// before returning.
    pub async fn start_until<F>(&self, shutdown: F) -> Result<()>
    where
        F: Future<Output = ()> + Send,
    {
        let config = WorkerConfig {
            nats_url: self.config.url.clone(),
            group: self.config.group.clone(),
            pid: self.config.pid.clone(),
            ttl: self.config.ttl,
            cleanup_timeout: self.config.cleanup_timeout,
            #[cfg(feature = "payload-protection")]
            payload_protection: self.payload_protection.clone(),
            ..WorkerConfig::default()
        };
        let mut worker = Worker::new(
            config,
            self.registry.clone(),
            self.transport.clone(),
            self.deps.clone(),
        )
        .with_engine_requirements(self.engine_requirements.clone())
        .with_retry_accounting(self.retry_accounting.clone())
        .with_readiness_tracker(self.readiness.clone())
        .with_event_stats(self.event_stats.clone());
        if let Some(observer) = &self.operational_events {
            worker = worker.with_operational_events(observer.clone());
        }
        if let Some(network) = &self.delivery_network {
            worker = worker.with_delivery_network(network.clone());
        }
        if let Some(max) = self.max_concurrency {
            worker = worker.with_max_concurrency(max)?;
        }
        worker.start_until(shutdown).await
    }

    /// Deprecated alias for `client.workflows().start(id, fn_name, args)`.
    #[deprecated(note = "use client.workflows().start(id, fn_name, args) instead")]
    pub async fn run<T: Serialize>(&self, id: &str, fn_name: &str, args: &T) -> Result<Handle> {
        self.workflows().start(id, fn_name, args).await
    }
}

// ─── WorkflowClient ───────────────────────────────────────────────────────────

/// Namespace sub-client for workflow operations.
///
/// Returned by `Client::workflows()`. Use this as the primary API for starting
/// and querying workflow instances.
pub struct WorkflowClient<'a> {
    client: &'a Client,
}

impl<'a> WorkflowClient<'a> {
    /// Cancel this workflow run and return the retained record.
    pub async fn cancel(&self, id: &str, options: CancelOptions) -> Result<CancelRequestResult> {
        self.client.cancellations().cancel(id, options).await
    }

    /// Read this workflow run's cancellation record.
    pub async fn cancellation(&self, id: &str) -> Result<CancellationStatus> {
        self.client.cancellations().get(id).await
    }

    /// Reconcile this workflow run's external effect.
    pub async fn reconcile_cancellation(
        &self,
        id: &str,
        options: ReconcileOptions,
    ) -> Result<CancellationStatus> {
        self.client.cancellations().reconcile(id, options).await
    }

    /// Start a new workflow instance (or return an existing one if `id` already exists).
    ///
    /// Equivalent to creating a promise tagged with `workflow:target` and `workflow:fn`,
    /// then returning a `Handle` for awaiting the result.
    pub async fn start<T: Serialize>(&self, id: &str, fn_name: &str, args: &T) -> Result<Handle> {
        self.start_with_options(id, fn_name, args, StartOptions::new())
            .await
    }

    /// Start a workflow whose function has a deployment version.
    pub async fn start_with_version<T: Serialize>(
        &self,
        id: &str,
        fn_name: &str,
        args: &T,
        version: impl Into<String>,
    ) -> Result<Handle> {
        self.start_with_options(id, fn_name, args, StartOptions::new().version(version))
            .await
    }

    /// Start a workflow with explicit [`StartOptions`].
    pub async fn start_with_options<T: Serialize>(
        &self,
        id: &str,
        fn_name: &str,
        args: &T,
        options: StartOptions,
    ) -> Result<Handle> {
        use crate::codec;
        use crate::promises::CreateOptions;

        let version = options.validated_version()?;
        let worker_subject = format!(
            "nats://{}",
            crate::network::worker_subject(&self.client.config.group)
        );
        let mut opts = CreateOptions::new(id, i64::MAX)
            .tag("workflow:target", &worker_subject)
            .tag("workflow:fn", fn_name);
        if let Some(version) = version {
            opts = opts.tag(FUNCTION_VERSION_TAG, version);
        }

        let promises = PromiseClient::new(self.client.transport.clone());
        #[cfg(feature = "payload-protection")]
        let (_, handle) = if self.client.transport.codec().is_protected() {
            let logical = serde_json::to_value(args)?;
            promises.create_logical(opts, &logical).await?
        } else {
            promises.create(opts.param(codec::encode(args)?)).await?
        };
        #[cfg(not(feature = "payload-protection"))]
        let (_, handle) = promises.create(opts.param(codec::encode(args)?)).await?;
        Ok(handle)
    }

    /// Get the current state of a workflow instance by its ID.
    pub async fn get(&self, id: &str) -> Result<crate::wire::DurablePromise> {
        PromiseClient::new(self.client.transport.clone())
            .get(id)
            .await
    }
}
