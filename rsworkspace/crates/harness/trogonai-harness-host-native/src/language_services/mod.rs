//! Language services from the `language-server` WebAssembly component.
//!
//! The agent never speaks the Language Server Protocol itself: the client runs
//! as a component behind the typed `trogonstack:trogonai-lsp` interface, and this
//! module is the native host for it. Every side effect the client has goes
//! through an import served here, under a policy only the host decides: servers
//! start only when they are exactly a command this host was configured with,
//! and files are read only inside the workspace roots.
//!
//! One instance lives for the whole session on a thread of its own. The turn
//! loop is not on an async runtime the engine can drive, and the client keeps
//! state between calls (open documents, what each session was last told), so
//! requests are sent to that thread and answered over a channel. A trap poisons
//! the instance: every later request reports the server as failed rather than
//! running against state the trap may have torn.

#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

pub(crate) mod process_host;
pub(crate) mod workspace_host;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::bounded::Requests;
use async_trait::async_trait;
use futures_channel::{mpsc, oneshot};
use futures_util::StreamExt;
use trogonai_harness_host::{
    Diagnostic, DiagnosticsReport, DiagnosticsRequest, DiagnosticsView, FileChange, FileDiagnostics, LanguageServices,
    Location, Navigation, NavigationRequest, Position, Query, Severity, Symbol, Unavailable,
};
use trogonai_harness_lsp::LspConfig;
use wasmtime::component::{Component, Linker, ResourceAny, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder, UpdateDeadline};
use wasmtime_wasi::clocks::{WasiClocksCtx, WasiClocksCtxView, WasiClocksView};

use process_host::{AllowedCommand, LspProcesses};
use workspace_host::LspReads;

#[allow(missing_docs)]
pub(crate) mod bindings;

use bindings::trogonstack::trogonai_lsp::types as wit;
use bindings::{LanguageServer, LanguageServerPre};

mod constants;
use constants::{DIAGNOSTICS_SLACK, MEMORY_BYTES, SHORT_OPERATION, SHUTDOWN_WAIT, TICK};

/// Why the component could not be prepared.
#[derive(Debug, thiserror::Error)]
pub enum LspLoadError {
    /// The component file could not be read.
    #[error("could not read the language-server component at {path}: {source}")]
    Read {
        /// Where it was looked for.
        path: String,
        /// What reading it said.
        source: std::io::Error,
    },
    /// The engine could not be configured.
    #[error("could not prepare the language-server engine: {0}")]
    Engine(String),
}

/// A loaded language-server component, ready to open sessions.
#[derive(Clone)]
pub struct LspComponent {
    prepared: Arc<Prepared>,
}

struct Prepared {
    engine: Engine,
    instance: OnceLock<Result<LanguageServerPre<LspState>, String>>,
}

impl std::fmt::Debug for LspComponent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LspComponent")
            .field("compiled", &self.prepared.instance.get().is_some())
            .finish_non_exhaustive()
    }
}

impl LspComponent {
    /// The component at `path`.
    ///
    /// Reading the file happens now; compiling it starts on a background
    /// thread, and the first session waits for it.
    ///
    /// # Errors
    ///
    /// Returns [`LspLoadError`] when the file cannot be read or the engine
    /// cannot be configured.
    pub fn from_file(path: &Path) -> Result<Self, LspLoadError> {
        let bytes = std::fs::read(path).map_err(|source| LspLoadError::Read {
            path: path.display().to_string(),
            source,
        })?;
        let mut config = Config::new();
        config.wasm_component_model_async(true);
        config.epoch_interruption(true);
        let engine = Engine::new(&config).map_err(|error| LspLoadError::Engine(error.to_string()))?;
        let prepared = Arc::new(Prepared {
            engine,
            instance: OnceLock::new(),
        });
        let compiling = Arc::clone(&prepared);
        std::thread::Builder::new()
            .name("trogonai-lsp-compile".to_owned())
            .spawn(move || {
                let _ = compiling.instance.set(compile(&compiling.engine, &bytes));
            })
            .map_err(|error| LspLoadError::Engine(error.to_string()))?;
        Ok(Self { prepared })
    }

    /// Opens one session for `config`.
    ///
    /// The servers in `config` are the only commands the session may start, and
    /// its roots the only places it may read. Nothing starts until the first
    /// file is changed or asked about.
    #[must_use]
    pub fn open(&self, config: LspConfig) -> Arc<dyn LanguageServices> {
        self.open_session(config)
    }

    /// [`Self::open`], as the concrete services, whose owned-argument methods
    /// give futures a multi-threaded host can hold.
    #[must_use]
    pub fn open_session(&self, config: LspConfig) -> Arc<WasmLanguageServices> {
        let allowed = config.servers.clone();
        self.spawn(config, allowed)
    }

    /// Opens one session whose guest is told `config`, while the host starts
    /// only the commands in `allowed`.
    ///
    /// The two differ only when the host's own record of what may run is kept
    /// apart from what the guest is configured with; whatever the guest asks
    /// for is matched against `allowed`, never trusted.
    #[must_use]
    pub fn open_with_allowed(
        &self,
        config: LspConfig,
        allowed: Vec<trogonai_harness_lsp::ServerSpec>,
    ) -> Arc<dyn LanguageServices> {
        self.spawn(config, allowed)
    }

    fn spawn(&self, config: LspConfig, allowed: Vec<trogonai_harness_lsp::ServerSpec>) -> Arc<WasmLanguageServices> {
        let (requests, receiver) = Requests::new();
        let prepared = Arc::clone(&self.prepared);
        let thread = std::thread::Builder::new()
            .name("trogonai-lsp".to_owned())
            .spawn(move || run_session(&prepared, config, &allowed, receiver))
            .ok();
        Arc::new(WasmLanguageServices {
            requests,
            thread: Mutex::new(thread),
        })
    }
}

fn compile(engine: &Engine, bytes: &[u8]) -> Result<LanguageServerPre<LspState>, String> {
    let component = Component::new(engine, bytes).map_err(|error| error.to_string())?;
    let mut linker = Linker::<LspState>::new(engine);
    wasmtime_wasi::p3::clocks::add_to_linker(&mut linker).map_err(|error| error.to_string())?;
    process_host::add_to_linker(&mut linker, |state| &mut state.processes).map_err(|error| error.to_string())?;
    workspace_host::add_to_linker(&mut linker, |state| &mut state.reads).map_err(|error| error.to_string())?;
    bindings::trogonstack::trogonai_tool::execution_values::add_to_linker::<
        LspState,
        wasmtime::component::HasSelf<LspState>,
    >(&mut linker, |state| state)
    .map_err(|error| error.to_string())?;
    bindings::trogonstack::trogonai_tool::types::add_to_linker::<LspState, wasmtime::component::HasSelf<LspState>>(
        &mut linker,
        |state| state,
    )
    .map_err(|error| error.to_string())?;
    bindings::trogonstack::trogonai_lsp::types::add_to_linker::<LspState, wasmtime::component::HasSelf<LspState>>(
        &mut linker,
        |state| state,
    )
    .map_err(|error| error.to_string())?;
    let pre = linker.instantiate_pre(&component).map_err(|error| error.to_string())?;
    LanguageServerPre::new(pre).map_err(|error| error.to_string())
}

/// Everything one instance's store holds.
struct LspState {
    clocks: WasiClocksCtx,
    table: ResourceTable,
    limits: StoreLimits,
    deadline: Instant,
    processes: LspProcesses,
    reads: LspReads,
}

impl WasiClocksView for LspState {
    fn clocks(&mut self) -> WasiClocksCtxView<'_> {
        WasiClocksCtxView {
            ctx: &mut self.clocks,
            table: &mut self.table,
        }
    }
}

impl bindings::trogonstack::trogonai_tool::execution_values::Host for LspState {}
impl bindings::trogonstack::trogonai_tool::types::Host for LspState {}
impl bindings::trogonstack::trogonai_lsp::types::Host for LspState {}

enum Request {
    Changed(wit::FileChange, oneshot::Sender<()>),
    Diagnostics(wit::DiagnosticsRequest, Duration, oneshot::Sender<Option<wit::Report>>),
    Navigate(
        wit::NavigationRequest,
        Duration,
        oneshot::Sender<Option<wit::Navigation>>,
    ),
    Shutdown(oneshot::Sender<()>),
}

/// Language services answered by a component instance on its own thread.
pub struct WasmLanguageServices {
    requests: Requests<Request>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl std::fmt::Debug for WasmLanguageServices {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("WasmLanguageServices").finish_non_exhaustive()
    }
}

fn failed(paths: &[PathBuf]) -> DiagnosticsReport {
    DiagnosticsReport {
        files: Vec::new(),
        unavailable: paths
            .iter()
            .map(|path| (path.clone(), Unavailable::ServerFailed))
            .collect(),
    }
}

impl WasmLanguageServices {
    /// [`LanguageServices::changed`], as a future that owns what it needs and
    /// can be sent between threads.
    pub fn changed_owned(&self, change: FileChange) -> impl Future<Output = ()> + Send + use<> {
        let (done, finished) = oneshot::channel();
        let sent = self.requests.offer(Request::Changed(change_out(change), done));
        async move {
            if sent {
                let _ = finished.await;
            }
        }
    }

    /// [`LanguageServices::diagnostics`] for session `session`, as a future
    /// that owns what it needs and can be sent between threads.
    pub fn diagnostics_owned(
        &self,
        session: &str,
        paths: Vec<PathBuf>,
        view: DiagnosticsView,
        deadline: Duration,
    ) -> impl Future<Output = DiagnosticsReport> + Send + use<> {
        let (done, answered) = oneshot::channel();
        let wit_request = wit::DiagnosticsRequest {
            session_id: session.to_owned(),
            paths: paths.iter().map(|path| path.to_string_lossy().into_owned()).collect(),
            view: match view {
                DiagnosticsView::Changes => wit::View::Changes,
                DiagnosticsView::Current => wit::View::Current,
            },
            deadline_millis: u32::try_from(deadline.as_millis()).unwrap_or(u32::MAX),
        };
        let sent = self.requests.offer(Request::Diagnostics(wit_request, deadline, done));
        async move {
            if !sent {
                return failed(&paths);
            }
            // The instance bounds every request by its own deadline, so waiting
            // here cannot outlast it; a cancelled turn simply discards the answer.
            match answered.await {
                Ok(Some(report)) => report_in(report),
                Ok(None) | Err(_) => failed(&paths),
            }
        }
    }

    /// [`LanguageServices::navigate`] for session `session`, as a future that
    /// owns what it needs and can be sent between threads.
    pub fn navigate_owned(
        &self,
        session: &str,
        query: &Query,
        deadline: Duration,
    ) -> impl Future<Output = Navigation> + Send + use<> {
        let (done, answered) = oneshot::channel();
        let wit_request = wit::NavigationRequest {
            session_id: session.to_owned(),
            query: query_out(query),
            deadline_millis: u32::try_from(deadline.as_millis()).unwrap_or(u32::MAX),
        };
        let sent = self.requests.offer(Request::Navigate(wit_request, deadline, done));
        async move {
            if !sent {
                return Navigation::Unavailable(Unavailable::ServerFailed);
            }
            match answered.await {
                Ok(Some(navigation)) => navigation_in(navigation),
                Ok(None) | Err(_) => Navigation::Unavailable(Unavailable::ServerFailed),
            }
        }
    }

    /// Stops the servers without waiting for the session's thread to exit, as
    /// a future that can be sent between threads. The thread ends on its own
    /// once its servers are down.
    pub fn shutdown_owned(&self) -> impl Future<Output = ()> + Send + use<> {
        let (done, finished) = oneshot::channel();
        let sent = self.requests.offer(Request::Shutdown(done));
        self.requests.close();
        async move {
            if sent {
                let _ = finished.await;
            }
        }
    }
}

#[async_trait(?Send)]
impl LanguageServices for WasmLanguageServices {
    async fn changed(&self, change: FileChange) {
        self.changed_owned(change).await;
    }

    async fn diagnostics(&self, request: DiagnosticsRequest<'_>) -> DiagnosticsReport {
        self.diagnostics_owned(
            request.session.as_str(),
            request.paths.to_vec(),
            request.view,
            request.deadline,
        )
        .await
    }

    async fn navigate(&self, request: NavigationRequest<'_>) -> Navigation {
        self.navigate_owned(request.session.as_str(), request.query, request.deadline)
            .await
    }

    async fn shutdown(&self) {
        let (done, finished) = oneshot::channel();
        if self.requests.offer(Request::Shutdown(done)) {
            let _ = finished.await;
        }
        self.requests.close();
        let thread = self.thread.lock().ok().and_then(|mut thread| thread.take());
        if let Some(thread) = thread {
            let started = Instant::now();
            while !thread.is_finished() && started.elapsed() < SHUTDOWN_WAIT {
                std::thread::sleep(TICK);
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

impl Drop for WasmLanguageServices {
    fn drop(&mut self) {
        self.requests.close();
    }
}

/// The session thread: one instance, one `session` resource, requests in order.
fn run_session(
    prepared: &Prepared,
    config: LspConfig,
    allowed: &[trogonai_harness_lsp::ServerSpec],
    mut requests: mpsc::Receiver<Request>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_time().build() {
        Ok(runtime) => runtime,
        Err(_) => return refuse_all(requests),
    };
    let ticking = Arc::new(AtomicBool::new(true));
    let ticker = {
        let engine = prepared.engine.clone();
        let ticking = Arc::clone(&ticking);
        std::thread::Builder::new()
            .name("trogonai-lsp-epoch".to_owned())
            .spawn(move || {
                while ticking.load(Ordering::Relaxed) {
                    std::thread::sleep(TICK);
                    engine.increment_epoch();
                }
            })
            .ok()
    };
    runtime.block_on(async {
        let Some(mut instance) = Instance::start(prepared, &config, allowed).await else {
            return;
        };
        while let Some(request) = requests.next().await {
            match request {
                Request::Changed(change, done) => {
                    instance.changed(change).await;
                    let _ = done.send(());
                }
                Request::Diagnostics(request, deadline, done) => {
                    let _ = done.send(instance.diagnostics(request, deadline).await);
                }
                Request::Navigate(request, deadline, done) => {
                    let _ = done.send(instance.navigate(request, deadline).await);
                }
                Request::Shutdown(done) => {
                    instance.shutdown().await;
                    let _ = done.send(());
                    break;
                }
            }
        }
    });
    ticking.store(false, Ordering::Relaxed);
    if let Some(ticker) = ticker {
        let _ = ticker.join();
    }
    refuse_all(requests);
}

/// Answers everything still queued as failed, so no caller waits forever.
fn refuse_all(mut requests: mpsc::Receiver<Request>) {
    requests.close();
    while let Ok(request) = requests.try_recv() {
        match request {
            Request::Changed(_, done) | Request::Shutdown(done) => {
                let _ = done.send(());
            }
            Request::Diagnostics(_, _, done) => {
                let _ = done.send(None);
            }
            Request::Navigate(_, _, done) => {
                let _ = done.send(None);
            }
        }
    }
}

struct Instance {
    store: Store<LspState>,
    guest: LanguageServer,
    session: Option<ResourceAny>,
}

impl Instance {
    async fn start(
        prepared: &Prepared,
        config: &LspConfig,
        allowed: &[trogonai_harness_lsp::ServerSpec],
    ) -> Option<Self> {
        let pre = prepared.instance.wait().as_ref().ok()?.clone();
        let roots: Vec<(String, PathBuf)> = config
            .roots
            .iter()
            .enumerate()
            .map(|(index, root)| (format!("w{index}"), root.clone()))
            .collect();
        let allowed = allowed
            .iter()
            .map(|server| AllowedCommand {
                program: server.program.clone(),
                args: server.args.clone(),
                env: server.env.iter().cloned().collect::<BTreeMap<_, _>>(),
            })
            .collect();
        let mut store = Store::new(
            &prepared.engine,
            LspState {
                clocks: WasiClocksCtx::default(),
                table: ResourceTable::new(),
                limits: StoreLimitsBuilder::new()
                    .memory_size(MEMORY_BYTES)
                    .instances(8)
                    .tables(8)
                    .memories(4)
                    .build(),
                deadline: Instant::now() + SHORT_OPERATION,
                processes: LspProcesses::new(allowed, config.roots.clone()),
                reads: LspReads::new(roots.clone()),
            },
        );
        store.limiter(|state| &mut state.limits);
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(|store| {
            if Instant::now() >= store.data().deadline {
                return Err(wasmtime::Error::msg("language-server operation exceeded its deadline"));
            }
            Ok(UpdateDeadline::Yield(1))
        });
        let guest = pre.instantiate_async(&mut store).await.ok()?;
        let wit_config = config_out(config, &roots);
        store.data_mut().deadline = Instant::now() + SHORT_OPERATION;
        let opened = store
            .run_concurrent(async |accessor| {
                guest
                    .trogonstack_trogonai_lsp_language_services()
                    .call_open(accessor, wit_config)
                    .await
            })
            .await;
        let session = match opened {
            Ok(Ok(Ok(session))) => Some(session),
            _ => None,
        };
        Some(Self { store, guest, session })
    }

    async fn changed(&mut self, change: wit::FileChange) {
        let Some(session) = self.session else {
            return;
        };
        self.store.data_mut().deadline = Instant::now() + SHORT_OPERATION;
        let guest = &self.guest;
        let outcome = self
            .store
            .run_concurrent(async |accessor| {
                guest
                    .trogonstack_trogonai_lsp_language_services()
                    .session()
                    .call_changed(accessor, session, change)
                    .await
            })
            .await;
        if !matches!(outcome, Ok(Ok(()))) {
            self.session = None;
        }
    }

    async fn diagnostics(&mut self, request: wit::DiagnosticsRequest, deadline: Duration) -> Option<wit::Report> {
        let session = self.session?;
        self.store.data_mut().deadline = Instant::now() + deadline + DIAGNOSTICS_SLACK;
        let guest = &self.guest;
        let outcome = self
            .store
            .run_concurrent(async |accessor| {
                guest
                    .trogonstack_trogonai_lsp_language_services()
                    .session()
                    .call_diagnostics(accessor, session, request)
                    .await
            })
            .await;
        match outcome {
            Ok(Ok(report)) => Some(report),
            _ => {
                self.session = None;
                None
            }
        }
    }

    async fn navigate(&mut self, request: wit::NavigationRequest, deadline: Duration) -> Option<wit::Navigation> {
        let session = self.session?;
        self.store.data_mut().deadline = Instant::now() + deadline + DIAGNOSTICS_SLACK;
        let guest = &self.guest;
        let outcome = self
            .store
            .run_concurrent(async |accessor| {
                guest
                    .trogonstack_trogonai_lsp_language_services()
                    .session()
                    .call_navigate(accessor, session, request)
                    .await
            })
            .await;
        match outcome {
            Ok(Ok(navigation)) => Some(navigation),
            _ => {
                self.session = None;
                None
            }
        }
    }

    async fn shutdown(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        self.store.data_mut().deadline = Instant::now() + SHORT_OPERATION;
        let guest = &self.guest;
        let _ = self
            .store
            .run_concurrent(async |accessor| {
                guest
                    .trogonstack_trogonai_lsp_language_services()
                    .session()
                    .call_shutdown(accessor, session)
                    .await
            })
            .await;
    }
}

fn config_out(config: &LspConfig, roots: &[(String, PathBuf)]) -> wit::SessionConfig {
    let millis = |duration: Duration| u32::try_from(duration.as_millis()).unwrap_or(u32::MAX);
    wit::SessionConfig {
        servers: config
            .servers
            .iter()
            .map(|server| wit::ServerSpec {
                name: server.name.clone(),
                program: server.program.clone(),
                args: server.args.clone(),
                env: server.env.clone(),
                extensions: server.extensions.clone(),
                root_markers: server.root_markers.clone(),
                initialization_options_json: server.initialization_options.as_ref().map(ToString::to_string),
                settings_json: server.settings.as_ref().map(ToString::to_string),
                min_severity: severity_out(server.min_severity),
            })
            .collect(),
        roots: roots
            .iter()
            .map(|(id, path)| wit::WorkspaceRoot {
                workspace_id: id.clone(),
                path: path.to_string_lossy().into_owned(),
            })
            .collect(),
        quiet_millis: millis(config.quiet),
        baseline_budget_millis: millis(config.baseline_budget),
        change_budget_millis: millis(config.change_budget),
        max_frame_bytes: u32::try_from(config.max_frame_bytes).unwrap_or(u32::MAX),
    }
}

fn change_out(change: FileChange) -> wit::FileChange {
    match change {
        FileChange::Created { path } => wit::FileChange::Created(path.to_string_lossy().into_owned()),
        FileChange::Modified { path, previous } => wit::FileChange::Modified(wit::ModifiedFile {
            path: path.to_string_lossy().into_owned(),
            previous,
        }),
        FileChange::Deleted { path } => wit::FileChange::Deleted(path.to_string_lossy().into_owned()),
    }
}

const fn severity_out(severity: Severity) -> wit::Severity {
    match severity {
        Severity::Error => wit::Severity::Error,
        Severity::Warning => wit::Severity::Warning,
        Severity::Information => wit::Severity::Information,
        Severity::Hint => wit::Severity::Hint,
    }
}

const fn severity_in(severity: wit::Severity) -> Severity {
    match severity {
        wit::Severity::Error => Severity::Error,
        wit::Severity::Warning => Severity::Warning,
        wit::Severity::Information => Severity::Information,
        wit::Severity::Hint => Severity::Hint,
    }
}

const fn position_in(position: wit::Position) -> Position {
    Position {
        line: position.line,
        column: position.column,
    }
}

const fn position_out(position: Position) -> wit::Position {
    wit::Position {
        line: position.line,
        column: position.column,
    }
}

const fn unavailable_in(reason: wit::Unavailable) -> Unavailable {
    match reason {
        wit::Unavailable::NoServer => Unavailable::NoServer,
        wit::Unavailable::Starting => Unavailable::Starting,
        wit::Unavailable::TimedOut => Unavailable::TimedOut,
        wit::Unavailable::ServerFailed => Unavailable::ServerFailed,
        wit::Unavailable::Unreadable => Unavailable::Unreadable,
    }
}

fn path_out(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn query_out(query: &Query) -> wit::Query {
    match query {
        Query::Definition { path, position } => wit::Query::Definition(wit::FilePosition {
            path: path_out(path),
            position: position_out(*position),
        }),
        Query::References {
            path,
            position,
            include_declaration,
        } => wit::Query::References(wit::ReferencesQuery {
            path: path_out(path),
            position: position_out(*position),
            include_declaration: *include_declaration,
        }),
        Query::Hover { path, position } => wit::Query::Hover(wit::FilePosition {
            path: path_out(path),
            position: position_out(*position),
        }),
        Query::DocumentSymbols { path } => wit::Query::DocumentSymbols(path_out(path)),
        Query::WorkspaceSymbols { query } => wit::Query::WorkspaceSymbols(query.clone()),
    }
}

fn location_in(location: wit::Location) -> Location {
    Location {
        path: PathBuf::from(location.path),
        start: position_in(location.start),
        end: position_in(location.end),
    }
}

fn navigation_in(navigation: wit::Navigation) -> Navigation {
    let count = |n: u32| usize::try_from(n).unwrap_or(usize::MAX);
    match navigation {
        wit::Navigation::Locations(list) => Navigation::Locations {
            locations: list.locations.into_iter().map(location_in).collect(),
            outside_workspace: count(list.outside_workspace),
        },
        wit::Navigation::Hover(text) => Navigation::Hover(text),
        wit::Navigation::Symbols(list) => Navigation::Symbols {
            symbols: list
                .symbols
                .into_iter()
                .map(|symbol| Symbol {
                    name: symbol.name,
                    kind: symbol.kind,
                    location: location_in(symbol.location),
                    container: symbol.container,
                })
                .collect(),
            outside_workspace: count(list.outside_workspace),
        },
        wit::Navigation::Unsupported(server) => Navigation::Unsupported { server },
        wit::Navigation::Unavailable(reason) => Navigation::Unavailable(unavailable_in(reason)),
    }
}

fn report_in(report: wit::Report) -> DiagnosticsReport {
    let position = position_in;
    DiagnosticsReport {
        files: report
            .files
            .into_iter()
            .map(|file| FileDiagnostics {
                path: PathBuf::from(file.path),
                server: file.server,
                listed: file
                    .listed
                    .into_iter()
                    .map(|diagnostic| Diagnostic {
                        severity: severity_in(diagnostic.severity),
                        start: position(diagnostic.start),
                        end: position(diagnostic.end),
                        code: diagnostic.code,
                        source: diagnostic.source,
                        message: diagnostic.message,
                    })
                    .collect(),
                persisting: usize::try_from(file.persisting).unwrap_or(usize::MAX),
                resolved: usize::try_from(file.resolved).unwrap_or(usize::MAX),
                without_baseline: file.without_baseline,
            })
            .collect(),
        unavailable: report
            .unavailable
            .into_iter()
            .map(|file| (PathBuf::from(file.path), unavailable_in(file.reason)))
            .collect(),
    }
}
