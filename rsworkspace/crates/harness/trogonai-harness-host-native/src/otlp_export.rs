//! Telemetry export through the `otlp-exporter` WebAssembly component.
//!
//! The agent records; this ships. [`OtlpExport`] is a [`TelemetrySink`] the
//! application installs: it buffers records and hands them to one
//! long-lived component instance on a thread of its own, which posts them to
//! the configured collector every few seconds and once more at shutdown.
//! The component keeps cumulative metrics, so the instance lives as long as
//! the process it reports on.
//!
//! The component's only reach is [`CollectorGrant`]: `POST` to exactly the
//! origins of the endpoints it was configured with. It cannot read a file,
//! open a socket or reach any other host, whatever it was built to do. A
//! collector that is slow or down costs the agent nothing: the sink never
//! blocks, and records past the buffer are dropped and counted.

#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::embedded_component::{ComponentCode, component_engine_config};
use bytes::Bytes;
use http_body_util::BodyExt;
use http_body_util::combinators::UnsyncBoxBody;
use trogonai_harness_host::{TraceContext, Tracer, trace_event};
use trogonai_harness_telemetry::{
    ContextRuleAction, ContextRuleLoadReason, ContextRuleOmission, ContextRuleScope, ModelCallFailure, ModelPurpose,
    NetworkCallKind, SpanContext, SpanPosition, TelemetryRecord, TelemetryScope, TelemetrySink, ToolKind, ToolOutcome,
    TurnOutcome,
};
use wasmtime::component::{Component, Linker, ResourceTable};
use wasmtime::{Engine, Store, StoreLimits, StoreLimitsBuilder, UpdateDeadline};
use wasmtime_wasi::clocks::{WasiClocksCtx, WasiClocksCtxView, WasiClocksView};
use wasmtime_wasi::random::{WasiRandomCtx, WasiRandomView};
use wasmtime_wasi_http::{
    Error as HttpError, RequestOptions, WasiHttpCtx, WasiHttpCtxView, WasiHttpHooks, WasiHttpView, default_send_request,
};

/// Generated `otlp-exporter` world bindings.
#[allow(missing_docs)]
pub mod bindings;

/// The record and report types the exporter speaks.
pub use bindings::trogonstack::trogonai_telemetry::types;

mod constants;
use constants::{BATCH_RECORDS, EXPORTER_EXPORT, EXPORTER_IMPORTS, MEMORY_BYTES, SLACK, TICK, TRACE_SCOPE};
pub use constants::{BUFFERED_RECORDS, SEND_INTERVAL};

type HttpBody = UnsyncBoxBody<Bytes, HttpError>;
type HttpIo = Box<dyn Future<Output = Result<(), HttpError>> + Send>;
type HttpOutcome = Result<(http::Response<HttpBody>, HttpIo), HttpError>;

/// One origin the exporter may post to.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Origin {
    secure: bool,
    authority: String,
}

/// `POST` to exactly the configured endpoints' origins, and nothing else.
///
/// Narrower than an ordinary HTTPS grant in method and wider in scheme: an
/// exporter sends, it never reads a page, and a collector on the same machine
/// is commonly plain `http` on loopback. Plain `http` is admitted only for an
/// origin the configuration names, never for a host the guest chose.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectorGrant {
    origins: Vec<Origin>,
}

impl CollectorGrant {
    /// Grants the origins of `endpoints`.
    ///
    /// # Errors
    ///
    /// The first endpoint that is not an absolute `http` or `https` URL with a
    /// host.
    pub fn for_endpoints<'a>(endpoints: impl IntoIterator<Item = &'a str>) -> Result<Self, String> {
        let mut origins = Vec::new();
        for endpoint in endpoints {
            let uri: http::Uri = endpoint.parse().map_err(|_| endpoint.to_owned())?;
            let secure = match uri.scheme_str() {
                Some("https") => true,
                Some("http") => false,
                _ => return Err(endpoint.to_owned()),
            };
            let authority = uri.authority().ok_or_else(|| endpoint.to_owned())?;
            if authority.as_str().contains('@') {
                return Err(endpoint.to_owned());
            }
            let origin = Origin {
                secure,
                authority: authority.as_str().to_ascii_lowercase(),
            };
            if !origins.contains(&origin) {
                origins.push(origin);
            }
        }
        Ok(Self { origins })
    }

    fn admits(&self, request: &http::Request<HttpBody>) -> bool {
        if request.method() != http::Method::POST {
            return false;
        }
        let uri = request.uri();
        let secure = match uri.scheme_str() {
            Some("https") => true,
            Some("http") => false,
            _ => return false,
        };
        uri.authority().is_some_and(|authority| {
            self.origins
                .iter()
                .any(|origin| origin.secure == secure && origin.authority.eq_ignore_ascii_case(authority.as_str()))
        })
    }
}

impl WasiHttpHooks for CollectorGrant {
    fn is_supported_scheme(&mut self, scheme: &http::uri::Scheme) -> bool {
        let secure = *scheme == http::uri::Scheme::HTTPS;
        (secure || *scheme == http::uri::Scheme::HTTP) && self.origins.iter().any(|origin| origin.secure == secure)
    }

    fn send_request(
        &mut self,
        request: http::Request<HttpBody>,
        options: Option<RequestOptions>,
        _response_io: HttpIo,
    ) -> Box<dyn Future<Output = HttpOutcome> + Send> {
        if !self.admits(&request) {
            return Box::new(async { Err(HttpError::HttpRequestDenied) });
        }
        Box::new(async move {
            let (response, io) = default_send_request(request, options).await?;
            Ok((response.map(BodyExt::boxed_unsync), Box::new(io) as HttpIo))
        })
    }
}

/// Makes the workspace's TLS provider the process default, unless one is set.
///
/// The exporter's HTTPS goes through `wasmtime-wasi-http`, which builds its
/// client from the process default. Two providers are compiled in (`ureq`
/// brings `ring`, the workspace `aws-lc-rs`), so rustls will not pick one on
/// its own and the first HTTPS export panicked.
fn install_tls_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // Losing a race to another installer leaves a default all the same.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }
}

/// Where and how the exporter sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExporterConfig {
    /// The full traces URL; `None` sends no spans.
    pub traces_endpoint: Option<String>,
    /// The full metrics URL; `None` sends no metrics.
    pub metrics_endpoint: Option<String>,
    /// The full logs URL, for events; `None` sends no events.
    pub logs_endpoint: Option<String>,
    /// Extra request headers.
    pub headers: Vec<(String, String)>,
    /// The longest one send may take, retries included.
    pub timeout: Duration,
    /// Resource attributes, such as `service.name`.
    pub resource: Vec<(String, String)>,
    /// The agent's name in span names.
    pub agent_name: String,
}

impl ExporterConfig {
    fn endpoints(&self) -> impl Iterator<Item = &str> {
        self.traces_endpoint
            .iter()
            .chain(&self.metrics_endpoint)
            .chain(&self.logs_endpoint)
            .map(String::as_str)
    }

    fn to_wit(&self) -> types::ExporterConfig {
        types::ExporterConfig {
            traces_endpoint: self.traces_endpoint.clone(),
            metrics_endpoint: self.metrics_endpoint.clone(),
            logs_endpoint: self.logs_endpoint.clone(),
            headers: self.headers.clone(),
            timeout_millis: u32::try_from(self.timeout.as_millis()).unwrap_or(u32::MAX),
            resource_attributes: self
                .resource
                .iter()
                .map(|(key, value)| types::ResourceAttribute {
                    key: key.clone(),
                    value: value.clone(),
                })
                .collect(),
            agent_name: self.agent_name.clone(),
        }
    }
}

/// Why the exporter could not start or a call could not finish.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OtlpExportError {
    /// An endpoint is not an absolute `http` or `https` URL with a host.
    #[error("not an OTLP endpoint URL: {0}")]
    Endpoint(String),
    /// The component could not be compiled, is not an `otlp-exporter`, or
    /// could not be instantiated.
    #[error("the OTLP exporter component could not be loaded: {0}")]
    Component(String),
    /// The component refused its configuration.
    #[error("the OTLP exporter refused its configuration: {0}")]
    Refused(String),
    /// The component trapped or overran its deadline; it is not used again.
    #[error("the OTLP exporter stopped: {0}")]
    Stopped(String),
    /// The export thread could not be started.
    #[error("the OTLP export thread could not start: {0}")]
    Thread(String),
}

struct State {
    table: ResourceTable,
    http_ctx: WasiHttpCtx,
    http: CollectorGrant,
    clocks: WasiClocksCtx,
    random: WasiRandomCtx,
    limits: StoreLimits,
    deadline: Instant,
}

impl WasiHttpView for State {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http_ctx,
            table: &mut self.table,
            hooks: &mut self.http,
        }
    }
}

impl WasiClocksView for State {
    fn clocks(&mut self) -> WasiClocksCtxView<'_> {
        WasiClocksCtxView {
            ctx: &mut self.clocks,
            table: &mut self.table,
        }
    }
}

impl WasiRandomView for State {
    fn random(&mut self) -> &mut WasiRandomCtx {
        &mut self.random
    }
}

/// An engine for the exporter: component-model async, and epoch
/// interruption so a deadline stops a guest that never yields.
///
/// # Errors
///
/// [`OtlpExportError::Component`] when the engine cannot be configured.
pub fn exporter_engine() -> Result<Engine, OtlpExportError> {
    Engine::new(&component_engine_config()).map_err(|error| OtlpExportError::Component(error.to_string()))
}

/// A loaded, configured exporter instance. Mutable access serializes calls.
///
/// The engine's epoch must advance while it runs; [`OtlpExport`] ticks it,
/// and a caller driving this directly must do the same.
pub struct OtlpExporterComponent {
    store: Store<State>,
    guest: bindings::OtlpExporter,
    timeout: Duration,
}

impl OtlpExporterComponent {
    /// Instantiates the component in `code`, grants it the configured
    /// endpoints' origins, and configures it.
    ///
    /// # Errors
    ///
    /// When an endpoint is not a usable URL, the component is not an
    /// `otlp-exporter`, or it refuses the configuration.
    pub async fn load(engine: &Engine, code: &ComponentCode, config: &ExporterConfig) -> Result<Self, OtlpExportError> {
        let grant = CollectorGrant::for_endpoints(config.endpoints()).map_err(OtlpExportError::Endpoint)?;
        let component = code
            .load(engine)
            .map_err(|error| OtlpExportError::Component(error.to_string()))?;
        admissible(engine, &component)?;
        let timeout = config.timeout.saturating_add(SLACK);
        let mut store = Store::new(
            engine,
            State {
                table: ResourceTable::new(),
                http_ctx: WasiHttpCtx::new(),
                http: grant,
                clocks: WasiClocksCtx::default(),
                random: WasiRandomCtx::default(),
                limits: StoreLimitsBuilder::new()
                    .memory_size(MEMORY_BYTES)
                    .instances(8)
                    .tables(8)
                    .memories(4)
                    .build(),
                deadline: Instant::now() + timeout,
            },
        );
        store.limiter(|state| &mut state.limits);
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(|store| {
            if Instant::now() >= store.data().deadline {
                return Err(wasmtime::Error::msg("the OTLP exporter overran its deadline"));
            }
            Ok(UpdateDeadline::Yield(1))
        });
        let mut linker = Linker::new(engine);
        let linked = wasmtime_wasi::p3::clocks::add_to_linker(&mut linker)
            .and_then(|()| wasmtime_wasi::p3::random::add_to_linker(&mut linker))
            .and_then(|()| wasmtime_wasi_http::p3::add_to_linker(&mut linker));
        linked.map_err(|error| OtlpExportError::Component(error.to_string()))?;
        let guest = bindings::OtlpExporter::instantiate_async(&mut store, &component, &linker)
            .await
            .map_err(|error| OtlpExportError::Component(error.to_string()))?;
        let mut loaded = Self { store, guest, timeout };
        let wit_config = config.to_wit();
        loaded.store.data_mut().deadline = Instant::now() + timeout;
        let guest = &loaded.guest;
        let configured = loaded
            .store
            .run_concurrent(async |accessor| {
                guest
                    .trogonstack_trogonai_telemetry_exporter()
                    .call_configure(accessor, wit_config)
                    .await
            })
            .await
            .and_then(|called| called)
            .map_err(|trap| OtlpExportError::Component(trap.to_string()))?;
        configured.map_err(|error| OtlpExportError::Refused(format!("{error:?}")))?;
        Ok(loaded)
    }

    /// Sends `records`, then the metrics counted so far.
    ///
    /// # Errors
    ///
    /// The outer error means the instance stopped and must not be used
    /// again; the inner one is the exporter's own answer, after which it may.
    pub async fn send(
        &mut self,
        records: &[TelemetryRecord],
    ) -> Result<Result<types::ExportReport, types::ExportError>, OtlpExportError> {
        let batch: Vec<types::TelemetryRecord> = records.iter().map(record_out).collect();
        self.store.data_mut().deadline = Instant::now() + self.timeout;
        let guest = &self.guest;
        self.store
            .run_concurrent(async |accessor| {
                guest
                    .trogonstack_trogonai_telemetry_exporter()
                    .call_send(accessor, batch)
                    .await
            })
            .await
            .and_then(|called| called)
            .map_err(|trap| OtlpExportError::Stopped(trap.to_string()))
    }

    /// Closes the turns still open and sends the last of everything.
    ///
    /// # Errors
    ///
    /// As [`Self::send`].
    pub async fn shutdown(mut self) -> Result<Result<types::ExportReport, types::ExportError>, OtlpExportError> {
        self.store.data_mut().deadline = Instant::now() + self.timeout;
        let guest = &self.guest;
        self.store
            .run_concurrent(async |accessor| {
                guest
                    .trogonstack_trogonai_telemetry_exporter()
                    .call_shutdown(accessor)
                    .await
            })
            .await
            .and_then(|called| called)
            .map_err(|trap| OtlpExportError::Stopped(trap.to_string()))
    }
}

/// Whether `component` is an `otlp-exporter`: its imports are among the
/// world's and its one export is the exporter.
fn admissible(engine: &Engine, component: &Component) -> Result<(), OtlpExportError> {
    let kind = component.component_type();
    if let Some((name, _)) = kind.imports(engine).find(|(name, _)| !EXPORTER_IMPORTS.contains(name)) {
        return Err(OtlpExportError::Component(format!("unsupported import `{name}`")));
    }
    let exports: Vec<&str> = kind.exports(engine).map(|(name, _)| name).collect();
    if exports != [EXPORTER_EXPORT] {
        return Err(OtlpExportError::Component(format!("unsupported exports {exports:?}")));
    }
    Ok(())
}

/// What the export thread has done, for a diagnostic report.
#[derive(Debug, Default)]
pub struct ExportCounts {
    /// Sends attempted, the final one at shutdown included.
    pub sends: AtomicU64,
    /// Spans the collector accepted.
    pub spans_sent: AtomicU64,
    /// Records dropped because the buffer was full or the exporter stopped.
    pub records_dropped: AtomicU64,
    /// Sends that ended in an error the exporter reported.
    pub failed_sends: AtomicU64,
    /// The last thing that went wrong, in words.
    last_problem: Mutex<Option<String>>,
}

impl ExportCounts {
    fn problem(&self, problem: String) {
        if let Ok(mut last) = self.last_problem.lock() {
            *last = Some(problem);
        }
    }

    /// The last thing that went wrong, if anything did.
    #[must_use]
    pub fn last_problem(&self) -> Option<String> {
        self.last_problem.lock().ok().and_then(|last| last.clone())
    }
}

/// How exporting went, as of shutdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportSummary {
    /// Whether the final send finished within the wait.
    pub finished: bool,
    /// Sends attempted.
    pub sends: u64,
    /// Sends that failed.
    pub failed_sends: u64,
    /// Records dropped.
    pub records_dropped: u64,
    /// The last thing that went wrong.
    pub last_problem: Option<String>,
}

impl ExportSummary {
    /// One line saying what went wrong, or `None` when nothing did.
    ///
    /// Exporting that worked says nothing: a person who turned telemetry on
    /// only needs to hear about it when their data did not arrive.
    #[must_use]
    pub fn trouble(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.failed_sends > 0 {
            parts.push(format!("{} of {} sends failed", self.failed_sends, self.sends));
        }
        if self.records_dropped > 0 {
            parts.push(format!("{} records dropped", self.records_dropped));
        }
        if !self.finished {
            parts.push("the last send did not finish before exit".to_owned());
        }
        if parts.is_empty() && self.last_problem.is_none() {
            return None;
        }
        let mut line = parts.join(", ");
        if let Some(problem) = &self.last_problem {
            if line.is_empty() {
                line.push_str(problem);
            } else {
                line.push_str(&format!(" (last: {problem})"));
            }
        }
        Some(line)
    }
}

/// An export error in words.
fn describe(error: &types::ExportError) -> String {
    match error {
        types::ExportError::NotConfigured => "the exporter was not configured".to_owned(),
        types::ExportError::Denied => "the collector's origin was not granted".to_owned(),
        types::ExportError::TimedOut => "the collector did not answer in time".to_owned(),
        types::ExportError::Rejected(status) => {
            format!("the collector refused it with HTTP {status}")
        }
        types::ExportError::Transport(detail) => format!("the connection failed: {detail}"),
    }
}

enum Message {
    Record(TelemetryRecord),
    Shutdown(std::sync::mpsc::SyncSender<()>),
}

/// The sink that exports: records in, OTLP out on a thread of its own.
pub struct OtlpExport {
    queue: tokio::sync::mpsc::Sender<Message>,
    counts: Arc<ExportCounts>,
    stopped: Arc<AtomicBool>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl OtlpExport {
    /// Starts exporting with the component in `bytes`, writing what each
    /// send came to into `tracer` under the `telemetry` scope.
    ///
    /// The component loads on the export thread; one that fails to load
    /// leaves a sink that drops everything, because nothing about the
    /// agent's own work should depend on its telemetry.
    ///
    /// # Errors
    ///
    /// [`OtlpExportError::Endpoint`] for an endpoint that is not a URL, and
    /// [`OtlpExportError::Thread`] when the thread cannot start.
    pub fn start(
        code: impl Into<ComponentCode>,
        config: ExporterConfig,
        tracer: Arc<Tracer>,
    ) -> Result<Arc<Self>, OtlpExportError> {
        let code = code.into();
        CollectorGrant::for_endpoints(config.endpoints()).map_err(OtlpExportError::Endpoint)?;
        install_tls_provider();
        let engine = exporter_engine()?;
        let (queue, records) = tokio::sync::mpsc::channel(BUFFERED_RECORDS);
        let counts = Arc::new(ExportCounts::default());
        let stopped = Arc::new(AtomicBool::new(false));
        let thread = {
            let counts = Arc::clone(&counts);
            let stopped = Arc::clone(&stopped);
            std::thread::Builder::new()
                .name("trogonai-otlp-export".to_owned())
                .spawn(move || {
                    let run_seams = Run {
                        engine: &engine,
                        counts: &counts,
                        stopped: &stopped,
                        tracer: &tracer,
                    };
                    run(&run_seams, &code, &config, records);
                })
                .map_err(|error| OtlpExportError::Thread(error.to_string()))?
        };
        Ok(Arc::new(Self {
            queue,
            counts,
            stopped,
            thread: Mutex::new(Some(thread)),
        }))
    }

    /// What the export thread has done so far.
    #[must_use]
    pub fn counts(&self) -> &ExportCounts {
        &self.counts
    }

    /// Sends what is buffered and closes the open turns, waiting at most
    /// `wait` for the collector, and says how exporting went. Later records
    /// are dropped.
    pub fn shutdown(&self, wait: Duration) -> ExportSummary {
        let (done, finished) = std::sync::mpsc::sync_channel(1);
        let finished = self.queue.try_send(Message::Shutdown(done)).is_ok() && finished.recv_timeout(wait).is_ok();
        self.stopped.store(true, Ordering::Release);
        // A thread still waiting on the collector after `wait` is left to the
        // process exit rather than holding it up.
        if let Ok(mut thread) = self.thread.lock()
            && thread.as_ref().is_some_and(std::thread::JoinHandle::is_finished)
            && let Some(thread) = thread.take()
        {
            let _ = thread.join();
        }
        ExportSummary {
            finished,
            sends: self.counts.sends.load(Ordering::Relaxed),
            failed_sends: self.counts.failed_sends.load(Ordering::Relaxed),
            records_dropped: self.counts.records_dropped.load(Ordering::Relaxed),
            last_problem: self.counts.last_problem(),
        }
    }
}

impl TelemetrySink for OtlpExport {
    fn record(&self, record: TelemetryRecord) {
        if self.stopped.load(Ordering::Acquire) || self.queue.try_send(Message::Record(record)).is_err() {
            self.counts.records_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// What the export thread reports through.
struct Run<'a> {
    engine: &'a Engine,
    counts: &'a ExportCounts,
    stopped: &'a AtomicBool,
    tracer: &'a Tracer,
}

impl Run<'_> {
    /// Notes a send's outcome. `false` when the instance stopped.
    fn outcome(&self, sent: Result<Result<types::ExportReport, types::ExportError>, OtlpExportError>) -> bool {
        match sent {
            // A send with nothing to carry, such as the metrics of a process
            // that has not counted anything yet, is not a send to report.
            Ok(Ok(report))
                if report.spans_sent == 0 && report.data_points_sent == 0 && report.log_records_sent == 0 =>
            {
                true
            }
            Ok(Ok(report)) => {
                self.counts.sends.fetch_add(1, Ordering::Relaxed);
                self.counts
                    .spans_sent
                    .fetch_add(u64::from(report.spans_sent), Ordering::Relaxed);
                let (spans, points, logs, retries) = (
                    report.spans_sent,
                    report.data_points_sent,
                    report.log_records_sent,
                    report.retries,
                );
                let rejected = report
                    .spans_rejected
                    .saturating_add(report.data_points_rejected)
                    .saturating_add(report.log_records_rejected);
                trace_event!(
                    self.tracer,
                    TRACE_SCOPE,
                    "export_sent",
                    TraceContext::new(),
                    "spans={spans} points={points} logs={logs} retries={retries} rejected={rejected}"
                );
                if rejected > 0 {
                    self.counts
                        .problem(format!("the collector rejected {rejected} items it was sent"));
                }
                true
            }
            Ok(Err(error)) => {
                self.failed_send();
                self.failed("export_failed", describe(&error));
                true
            }
            Err(error) => {
                self.failed_send();
                self.failed("exporter_stopped", error.to_string());
                false
            }
        }
    }

    fn failed_send(&self) {
        self.counts.sends.fetch_add(1, Ordering::Relaxed);
        self.counts.failed_sends.fetch_add(1, Ordering::Relaxed);
    }

    /// Traces `problem` as `event` and keeps it for the exit summary.
    fn failed(&self, event: &'static str, problem: String) {
        trace_event!(self.tracer, TRACE_SCOPE, event, TraceContext::new(), "error={problem}");
        self.counts.problem(problem);
    }
}

/// The export thread: one instance, records in order, sent in batches.
fn run(
    seams: &Run<'_>,
    code: &ComponentCode,
    config: &ExporterConfig,
    mut records: tokio::sync::mpsc::Receiver<Message>,
) {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        seams.stopped.store(true, Ordering::Release);
        seams.counts.problem("the export runtime could not start".to_owned());
        return;
    };
    let ticking = Arc::new(AtomicBool::new(true));
    let ticker = {
        let engine = seams.engine.clone();
        let ticking = Arc::clone(&ticking);
        std::thread::Builder::new()
            .name("trogonai-otlp-epoch".to_owned())
            .spawn(move || {
                while ticking.load(Ordering::Relaxed) {
                    std::thread::sleep(TICK);
                    engine.increment_epoch();
                }
            })
            .ok()
    };
    runtime.block_on(async {
        let mut exporter = match OtlpExporterComponent::load(seams.engine, code, config).await {
            Ok(loaded) => Some(loaded),
            Err(error) => {
                seams.failed("exporter_unavailable", error.to_string());
                seams.stopped.store(true, Ordering::Release);
                None
            }
        };
        let mut buffer = Vec::new();
        // The first send waits a whole interval: one at startup would carry
        // nothing.
        let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + SEND_INTERVAL, SEND_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let done = tokio::select! {
                message = records.recv() => match message {
                    Some(Message::Record(record)) => {
                        buffer.push(record);
                        if buffer.len() < BATCH_RECORDS {
                            continue;
                        }
                        None
                    }
                    Some(Message::Shutdown(done)) => Some(Some(done)),
                    None => Some(None),
                },
                _ = interval.tick() => None,
            };
            if let Some(done) = done {
                if let Some(mut running) = exporter.take() {
                    let sent = buffer.is_empty() || {
                        let sent = running.send(&buffer).await;
                        buffer.clear();
                        seams.outcome(sent)
                    };
                    if sent {
                        seams.outcome(running.shutdown().await);
                    }
                }
                if let Some(done) = done {
                    let _ = done.send(());
                }
                return;
            }
            if let Some(running) = exporter.as_mut() {
                let sent = running.send(&buffer).await;
                buffer.clear();
                if !seams.outcome(sent) {
                    exporter = None;
                    seams.stopped.store(true, Ordering::Release);
                }
            }
            if exporter.is_none() {
                let lost = u64::try_from(buffer.len()).unwrap_or(u64::MAX);
                seams.counts.records_dropped.fetch_add(lost, Ordering::Relaxed);
                buffer.clear();
            }
        }
    });
    ticking.store(false, Ordering::Relaxed);
    if let Some(ticker) = ticker {
        let _ = ticker.join();
    }
}

fn unix_nanos(at: std::time::SystemTime) -> u64 {
    at.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|since| u64::try_from(since.as_nanos()).ok())
        .unwrap_or(0)
}

fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn context_out(context: SpanContext) -> types::SpanContext {
    let trace = context.trace_id.to_bytes();
    let mut high = [0; 8];
    let mut low = [0; 8];
    high.copy_from_slice(&trace[..8]);
    low.copy_from_slice(&trace[8..]);
    types::SpanContext {
        trace_id_high: u64::from_be_bytes(high),
        trace_id_low: u64::from_be_bytes(low),
        span_id: u64::from_be_bytes(context.span_id.to_bytes()),
        trace_flags: context.flags.bits(),
    }
}

fn position_out(position: &SpanPosition) -> types::SpanPosition {
    types::SpanPosition {
        context: context_out(position.context),
        parent: position.parent.map(|parent| u64::from_be_bytes(parent.to_bytes())),
    }
}

fn scope_out(scope: &TelemetryScope) -> types::Scope {
    types::Scope {
        session: scope.session.as_ref().map(|session| session.as_str().to_owned()),
        turn: scope.turn.map(std::num::NonZeroU64::get),
        step: scope.step.map(std::num::NonZeroU64::get),
        subagent: scope.subagent.map(std::num::NonZeroU64::get),
    }
}

const fn outcome_out(outcome: TurnOutcome) -> types::TurnOutcome {
    match outcome {
        TurnOutcome::Completed => types::TurnOutcome::Completed,
        TurnOutcome::Interrupted => types::TurnOutcome::Interrupted,
        TurnOutcome::Failed => types::TurnOutcome::Failed,
        TurnOutcome::Paused => types::TurnOutcome::Paused,
    }
}

const fn purpose_out(purpose: ModelPurpose) -> types::ModelPurpose {
    match purpose {
        ModelPurpose::Agent => types::ModelPurpose::Agent,
        ModelPurpose::Compaction => types::ModelPurpose::Compaction,
        ModelPurpose::Vision => types::ModelPurpose::Vision,
        ModelPurpose::Title => types::ModelPurpose::Title,
        ModelPurpose::PermissionReview => types::ModelPurpose::PermissionReview,
        ModelPurpose::WebSearch => types::ModelPurpose::WebSearch,
        ModelPurpose::Auxiliary => types::ModelPurpose::Auxiliary,
    }
}

const fn failure_out(failure: ModelCallFailure) -> types::ModelCallFailure {
    match failure {
        ModelCallFailure::QuotaExhausted => types::ModelCallFailure::QuotaExhausted,
        ModelCallFailure::Unauthorized => types::ModelCallFailure::Unauthorized,
        ModelCallFailure::RateLimited => types::ModelCallFailure::RateLimited,
        ModelCallFailure::BadRequest => types::ModelCallFailure::BadRequest,
        ModelCallFailure::Upstream => types::ModelCallFailure::Upstream,
        ModelCallFailure::Transport => types::ModelCallFailure::Transport,
        ModelCallFailure::Malformed => types::ModelCallFailure::Malformed,
        ModelCallFailure::Cancelled => types::ModelCallFailure::Cancelled,
    }
}

const fn kind_out(kind: ToolKind) -> types::ToolKind {
    match kind {
        ToolKind::Builtin => types::ToolKind::Builtin,
        ToolKind::Mcp => types::ToolKind::Mcp,
    }
}

const fn tool_outcome_out(outcome: ToolOutcome) -> types::ToolOutcome {
    match outcome {
        ToolOutcome::Succeeded => types::ToolOutcome::Succeeded,
        ToolOutcome::Rejected => types::ToolOutcome::Rejected,
        ToolOutcome::CommandFailed => types::ToolOutcome::CommandFailed,
        ToolOutcome::ToolFailed => types::ToolOutcome::ToolFailed,
        ToolOutcome::RuntimeFailed => types::ToolOutcome::RuntimeFailed,
    }
}

const fn network_kind_out(kind: NetworkCallKind) -> types::NetworkCallKind {
    match kind {
        NetworkCallKind::WebSearch => types::NetworkCallKind::WebSearch,
        NetworkCallKind::WebFetch => types::NetworkCallKind::WebFetch,
    }
}

/// One record as the component reads it.
#[must_use]
pub fn record_out(record: &TelemetryRecord) -> types::TelemetryRecord {
    match record {
        TelemetryRecord::TurnStarted(started) => types::TelemetryRecord::TurnStarted(types::TurnStarted {
            span: position_out(&started.span),
            scope: scope_out(&started.scope),
            started_at: unix_nanos(started.started_at),
            trace_state: started.trace_state.as_ref().map(|state| state.as_str().to_owned()),
            previous_turn: started.previous_turn.map(context_out),
            agent_version: started.agent_version.clone(),
            model_profile: started.model_profile.clone(),
        }),
        TelemetryRecord::TurnFinished(finished) => types::TelemetryRecord::TurnFinished(types::TurnFinished {
            span: position_out(&finished.span),
            scope: scope_out(&finished.scope),
            started_at: unix_nanos(finished.started_at),
            duration_nanos: nanos(finished.duration),
            outcome: outcome_out(finished.outcome),
            agent_version: finished.agent_version.clone(),
            model_profile: finished.model_profile.clone(),
        }),
        TelemetryRecord::ModelCall(call) => types::TelemetryRecord::ModelCall(types::ModelCall {
            span: position_out(&call.span),
            scope: scope_out(&call.scope),
            started_at: unix_nanos(call.started_at),
            duration_nanos: nanos(call.duration),
            first_output_at: call.first_output_at.map(unix_nanos),
            purpose: purpose_out(call.purpose),
            attempt: call.attempt,
            provider: call.provider.clone(),
            requested_model: call.requested_model.clone(),
            response_model: call.response_model.clone(),
            response_id: call.response_id.clone(),
            usage: call.usage.map(|usage| types::TokenUsage {
                input: usage.input_tokens,
                output: usage.output_tokens,
                cache_read: usage.cache_read_tokens,
                cache_write: usage.cache_write_tokens,
                reasoning: usage.reasoning_tokens,
                charged_micros: usage.charged_micros,
            }),
            finish_reason: call.finish_reason.clone(),
            failure: call.failure.map(failure_out),
        }),
        TelemetryRecord::ToolCall(call) => types::TelemetryRecord::ToolCall(types::ToolCall {
            span: position_out(&call.span),
            scope: scope_out(&call.scope),
            started_at: unix_nanos(call.started_at),
            duration_nanos: nanos(call.duration),
            tool: call.tool.as_str().to_owned(),
            call_id: call.call_id.as_str().to_owned(),
            kind: kind_out(call.kind),
            outcome: tool_outcome_out(call.outcome),
            skill: call.skill.as_ref().map(|skill| types::SkillUse {
                name: skill.name.clone(),
                resource: skill.resource.clone(),
            }),
        }),
        TelemetryRecord::NetworkCall(call) => types::TelemetryRecord::NetworkCall(types::NetworkCall {
            span: position_out(&call.span),
            scope: scope_out(&call.scope),
            started_at: unix_nanos(call.started_at),
            duration_nanos: nanos(call.duration),
            kind: network_kind_out(call.kind),
            status: call.status,
            failure: call.failure.clone(),
        }),
        TelemetryRecord::ContextRule(rule) => types::TelemetryRecord::ContextRule(types::ContextRule {
            within: context_out(rule.within),
            scope: scope_out(&rule.scope),
            at: unix_nanos(rule.at),
            path: rule.path.clone(),
            rule_scope: rule.rule_scope.map(rule_scope_out),
            load_reason: match rule.load_reason {
                ContextRuleLoadReason::TurnStart => types::ContextRuleLoadReason::TurnStart,
                ContextRuleLoadReason::ToolTarget => types::ContextRuleLoadReason::ToolTarget,
            },
            action: rule_action_out(&rule.action),
        }),
    }
}

const fn rule_scope_out(scope: ContextRuleScope) -> types::ContextRuleScope {
    match scope {
        ContextRuleScope::Global => types::ContextRuleScope::Global,
        ContextRuleScope::Ancestor => types::ContextRuleScope::Ancestor,
        ContextRuleScope::Workspace => types::ContextRuleScope::Workspace,
        ContextRuleScope::Subtree => types::ContextRuleScope::Subtree,
    }
}

fn rule_action_out(action: &ContextRuleAction) -> types::ContextRuleAction {
    match action {
        ContextRuleAction::Loaded { bytes, revision } => types::ContextRuleAction::Loaded(types::ContextRuleLoaded {
            bytes: *bytes,
            revision: revision.clone(),
        }),
        ContextRuleAction::Truncated {
            bytes,
            observed_bytes,
            revision,
        } => types::ContextRuleAction::Truncated(types::ContextRuleTruncated {
            bytes: *bytes,
            observed_bytes: *observed_bytes,
            revision: revision.clone(),
        }),
        ContextRuleAction::Omitted(reason) => types::ContextRuleAction::Omitted(match reason {
            ContextRuleOmission::HomeUnavailable => types::ContextRuleOmission::HomeUnavailable,
            ContextRuleOmission::HomeOutsideWorkspace => types::ContextRuleOmission::HomeOutsideWorkspace,
            ContextRuleOmission::UnsafeTarget => types::ContextRuleOmission::UnsafeTarget,
            ContextRuleOmission::Unreadable => types::ContextRuleOmission::Unreadable,
            ContextRuleOmission::Oversized => types::ContextRuleOmission::Oversized,
            ContextRuleOmission::NonRegular => types::ContextRuleOmission::NonRegular,
            ContextRuleOmission::Symlink => types::ContextRuleOmission::Symlink,
            ContextRuleOmission::SelectionCap => types::ContextRuleOmission::SelectionCap,
            ContextRuleOmission::TotalLimit => types::ContextRuleOmission::TotalLimit,
        }),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod summary_tests;
