//! The client as the agent sees it: [`LanguageServices`] over configured servers.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::lock::Mutex;
use serde_json::Value;
use trogonai_harness_host::fs::FileSystem;
use trogonai_harness_host::{
    CancelToken, Clock, Diagnostic, DiagnosticsReport, DiagnosticsRequest, DiagnosticsView, FileChange,
    FileDiagnostics, LanguageServices, Location, Navigation, NavigationRequest, Position, ProcessAttach, Query,
    Severity, Symbol, Timer, Unavailable,
};
use trogonai_harness_jsonrpc::{Deadline, Seams};

use crate::config::{LspConfig, ServerSpec};
use crate::connection::LspError;
use crate::position::{PositionEncoding, WirePosition, line_at, to_position, to_wire_character};
use crate::protocol::{
    FileEvent, WireLocation, WireSymbol, document_symbol, language_id, parse_document_symbols, parse_hover,
    parse_locations, parse_workspace_symbols, references, text_document_position, workspace_symbol,
};
use crate::server::{Collected, Env, Server};
use crate::uri::{path_to_uri, uri_to_path};

/// What the client needs from the host.
#[derive(Clone)]
pub struct LspHost {
    /// Starts the servers.
    pub attach: Arc<dyn ProcessAttach>,
    /// Reads the files the servers are told about.
    pub files: Arc<dyn FileSystem>,
    /// Measures every deadline.
    pub clock: Arc<dyn Clock>,
    /// Waits between looks at a deadline.
    pub timer: Arc<dyn Timer>,
}

impl std::fmt::Debug for LspHost {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("LspHost").finish_non_exhaustive()
    }
}

/// Language services backed by the configured servers.
pub struct LspService {
    config: LspConfig,
    specs: Vec<Arc<ServerSpec>>,
    host: LspHost,
    state: Mutex<State>,
}

impl std::fmt::Debug for LspService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LspService")
            .field("servers", &self.specs.len())
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct State {
    servers: Vec<Server>,
    /// What each file had wrong with it before the runtime first changed it.
    baselines: BTreeMap<PathBuf, Vec<Diagnostic>>,
    /// What each session was last told about each file.
    reported: BTreeMap<(String, PathBuf), Vec<Diagnostic>>,
    closed: bool,
}

/// The identity a diagnostic keeps across edits. Its position is left out on
/// purpose: an edit above an old error moves it without making it new.
type Identity = (Severity, Option<String>, Option<String>, String);

fn identity(diagnostic: &Diagnostic) -> Identity {
    (
        diagnostic.severity,
        diagnostic.code.clone(),
        diagnostic.source.clone(),
        diagnostic.message.clone(),
    )
}

impl LspService {
    /// Services for `config`, reaching the outside world through `host`.
    #[must_use]
    pub fn new(config: LspConfig, host: LspHost) -> Self {
        let specs = config.servers.iter().cloned().map(Arc::new).collect();
        Self {
            config,
            specs,
            host,
            state: Mutex::new(State::default()),
        }
    }

    fn env(&self) -> Env<'_> {
        Env {
            attach: self.host.attach.as_ref(),
            seams: Seams {
                clock: self.host.clock.as_ref(),
                timer: self.host.timer.as_ref(),
            },
            max_frame_bytes: self.config.max_frame_bytes,
            quiet: self.config.quiet,
        }
    }

    /// The server spec and root for `path`, or `None` when no server handles it
    /// or it is outside every workspace root.
    async fn route(&self, path: &Path) -> Option<(Arc<ServerSpec>, PathBuf)> {
        let extension = path.extension()?.to_str()?;
        let spec = self.specs.iter().find(|spec| spec.handles(extension))?;
        let workspace = self
            .config
            .roots
            .iter()
            .filter(|root| path.starts_with(root))
            .max_by_key(|root| root.components().count())?;
        let mut root = workspace.clone();
        if !spec.root_markers.is_empty() {
            for ancestor in path.ancestors().skip(1) {
                if !ancestor.starts_with(workspace) {
                    break;
                }
                let mut found = false;
                for marker in &spec.root_markers {
                    if self.host.files.exists(&ancestor.join(marker)).await {
                        found = true;
                        break;
                    }
                }
                if found {
                    root = ancestor.to_path_buf();
                    break;
                }
            }
        }
        Some((Arc::clone(spec), root))
    }

    async fn read(&self, path: &Path) -> Option<String> {
        let bytes = self.host.files.read(path).await.ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Whether `path` is a plain absolute path inside a workspace root. A path
    /// that climbs with `..` is refused even when it would land inside one,
    /// because a server is not trusted to have normalised it.
    fn inside_roots(&self, path: &Path) -> bool {
        path.components()
            .all(|component| matches!(component, Component::RootDir | Component::Normal(_)))
            && self.config.roots.iter().any(|root| path.starts_with(root))
    }

    /// Asks the server for `path` about it, against the file's current text.
    async fn navigate_file(
        &self,
        env: Env<'_>,
        servers: &mut Vec<Server>,
        query: &Query,
        deadline: Deadline,
        cancel: &CancelToken,
    ) -> Navigation {
        let Some(path) = query.path() else {
            return Navigation::Unavailable(Unavailable::NoServer);
        };
        let (Some((spec, root)), Some(uri)) = (self.route(path).await, path_to_uri(path)) else {
            return Navigation::Unavailable(Unavailable::NoServer);
        };
        let Some(text) = self.read(path).await else {
            return Navigation::Unavailable(Unavailable::Unreadable);
        };
        let Some(server) = server_for(servers, &spec, &root) else {
            return Navigation::Unavailable(Unavailable::NoServer);
        };
        if let Err(unavailable) = server.ready(env, deadline, cancel).await {
            return Navigation::Unavailable(unavailable);
        }
        // A question about a file is a question about what is on disk now,
        // whatever changed it since the server was last told.
        if server.doc(&uri).is_none_or(|doc| doc.text != text) {
            server.sync(env, &uri, &language_of(path), text.clone()).await;
        }
        let Some(capabilities) = server.capabilities() else {
            return Navigation::Unavailable(Unavailable::Starting);
        };
        let at = |position: &Position| wire_position(&text, *position, capabilities.encoding);
        let offers = capabilities.offers;
        let (offered, method, params) = match query {
            Query::Definition { position, .. } => (
                offers.definition,
                "textDocument/definition",
                text_document_position(&uri, at(position)),
            ),
            Query::References {
                position,
                include_declaration,
                ..
            } => (
                offers.references,
                "textDocument/references",
                references(&uri, at(position), *include_declaration),
            ),
            Query::Hover { position, .. } => (
                offers.hover,
                "textDocument/hover",
                text_document_position(&uri, at(position)),
            ),
            Query::DocumentSymbols { .. } => (
                offers.document_symbols,
                "textDocument/documentSymbol",
                document_symbol(&uri),
            ),
            Query::WorkspaceSymbols { .. } => {
                return Navigation::Unavailable(Unavailable::NoServer);
            }
        };
        if !offered {
            return Navigation::Unsupported {
                server: spec.name.clone(),
            };
        }
        let result = match answer(server.ask(env, method, &params, deadline, cancel).await) {
            Ok(result) => result,
            Err(unavailable) => return Navigation::Unavailable(unavailable),
        };
        let mut texts = Texts::default();
        match query {
            Query::Hover { .. } => Navigation::Hover(parse_hover(&result).unwrap_or_default()),
            Query::DocumentSymbols { .. } => {
                let (symbols, outside_workspace) = self
                    .place_symbols(server, &mut texts, parse_document_symbols(&result, &uri))
                    .await;
                Navigation::Symbols {
                    symbols,
                    outside_workspace,
                }
            }
            _ => {
                let mut locations = Vec::new();
                let mut outside_workspace = 0;
                for wire in parse_locations(&result) {
                    match self.place_location(server, &mut texts, &wire).await {
                        Some(location) => locations.push(location),
                        None => outside_workspace += 1,
                    }
                }
                Navigation::Locations {
                    locations,
                    outside_workspace,
                }
            }
        }
    }

    /// Asks every running server for symbols matching `query`. A symbol search
    /// names no file, so it starts no server: it asks the ones already
    /// answering for the files this session touched.
    async fn workspace_symbols(
        &self,
        env: Env<'_>,
        servers: &mut [Server],
        query: &str,
        deadline: Deadline,
        cancel: &CancelToken,
    ) -> Navigation {
        let mut symbols = Vec::new();
        let mut outside_workspace = 0;
        let mut asked = false;
        let mut declined = None;
        let mut failed = None;
        let mut texts = Texts::default();
        for server in servers.iter_mut() {
            let Some(capabilities) = server.capabilities() else {
                continue;
            };
            if server.ready(env, deadline, cancel).await.is_err() {
                continue;
            }
            if !capabilities.offers.workspace_symbols {
                declined.get_or_insert_with(|| server.spec.name.clone());
                continue;
            }
            let asked_now = server
                .ask(env, "workspace/symbol", &workspace_symbol(query), deadline, cancel)
                .await;
            let result = match answer(asked_now) {
                Ok(result) => result,
                Err(unavailable) => {
                    failed.get_or_insert(unavailable);
                    continue;
                }
            };
            asked = true;
            let (placed, outside) = self
                .place_symbols(server, &mut texts, parse_workspace_symbols(&result))
                .await;
            symbols.extend(placed);
            outside_workspace += outside;
        }
        if asked {
            return Navigation::Symbols {
                symbols,
                outside_workspace,
            };
        }
        if let Some(unavailable) = failed {
            return Navigation::Unavailable(unavailable);
        }
        if let Some(server) = declined {
            return Navigation::Unsupported { server };
        }
        Navigation::Unavailable(if self.specs.is_empty() {
            Unavailable::NoServer
        } else {
            Unavailable::Starting
        })
    }

    /// The location a server named, in the model's terms, or `None` when it is
    /// outside every workspace root.
    async fn place_location(&self, server: &Server, texts: &mut Texts, wire: &WireLocation) -> Option<Location> {
        let path = uri_to_path(&wire.uri)?;
        if !self.inside_roots(&path) {
            return None;
        }
        let encoding = server
            .capabilities()
            .map_or_else(PositionEncoding::default, |capabilities| capabilities.encoding);
        // Positions are counted in the text the server has: its copy when it
        // has one, the file on disk otherwise.
        let text = match server.doc(&wire.uri) {
            Some(doc) => Some(doc.text.clone()),
            None => texts.get(self, &path).await,
        };
        let place = |position: WirePosition| match &text {
            Some(text) => to_position(text, position, encoding),
            None => Position {
                line: position.line.saturating_add(1),
                column: 1,
            },
        };
        Some(Location {
            start: place(wire.start),
            end: place(wire.end),
            path,
        })
    }

    async fn place_symbols(&self, server: &Server, texts: &mut Texts, wire: Vec<WireSymbol>) -> (Vec<Symbol>, usize) {
        let mut symbols = Vec::new();
        let mut outside = 0;
        for symbol in wire {
            match self.place_location(server, texts, &symbol.location).await {
                Some(location) => symbols.push(Symbol {
                    name: symbol.name,
                    kind: symbol.kind.to_owned(),
                    location,
                    container: symbol.container,
                }),
                None => outside += 1,
            }
        }
        (symbols, outside)
    }
}

/// Files read while placing one answer's positions, so a file named many
/// times is read once.
#[derive(Default)]
struct Texts(BTreeMap<PathBuf, Option<String>>);

impl Texts {
    async fn get(&mut self, service: &LspService, path: &Path) -> Option<String> {
        if let Some(text) = self.0.get(path) {
            return text.clone();
        }
        let text = service.read(path).await;
        self.0.insert(path.to_path_buf(), text.clone());
        text
    }
}

/// The protocol position of the one-based, character-counted `position` in `text`.
fn wire_position(text: &str, position: Position, encoding: PositionEncoding) -> WirePosition {
    let line = position.line.saturating_sub(1);
    WirePosition {
        line,
        character: line_at(text, line).map_or(0, |line| to_wire_character(line, position.column, encoding)),
    }
}

/// A navigation answer, or why there is none. A server that answers with an
/// error has nothing to say about that position, which is an empty answer;
/// one that does not answer at all is unavailable.
fn answer(asked: Result<Value, LspError>) -> Result<Value, Unavailable> {
    match asked {
        Ok(result) => Ok(result),
        Err(LspError::Rpc { .. }) => Ok(Value::Null),
        Err(_) => Err(Unavailable::TimedOut),
    }
}

fn server_for<'state>(
    servers: &'state mut Vec<Server>,
    spec: &Arc<ServerSpec>,
    root: &Path,
) -> Option<&'state mut Server> {
    let index = match servers
        .iter()
        .position(|server| Arc::ptr_eq(&server.spec, spec) && server.root == root)
    {
        Some(index) => index,
        None => {
            let root_uri = path_to_uri(root)?;
            servers.push(Server::new(Arc::clone(spec), root.to_path_buf(), root_uri));
            servers.len() - 1
        }
    };
    servers.get_mut(index)
}

fn language_of(path: &Path) -> String {
    language_id(
        path.extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default(),
    )
}

#[async_trait(?Send)]
impl LanguageServices for LspService {
    async fn changed(&self, change: FileChange) {
        let env = self.env();
        let path = change.path().to_path_buf();
        let Some((spec, root)) = self.route(&path).await else {
            return;
        };
        let Some(uri) = path_to_uri(&path) else {
            return;
        };
        let current = match &change {
            FileChange::Deleted { .. } => None,
            FileChange::Created { .. } | FileChange::Modified { .. } => {
                let Some(text) = self.read(&path).await else {
                    return;
                };
                Some(text)
            }
        };
        let mut state = self.state.lock().await;
        if state.closed {
            return;
        }
        let state = &mut *state;
        let Some(server) = server_for(&mut state.servers, &spec, &root) else {
            return;
        };
        let cancel = CancelToken::new();
        let ready = Deadline::after(env.seams.clock, self.config.change_budget);
        let _ = server.ready(env, ready, &cancel).await;
        let language = language_of(&path);

        match change {
            FileChange::Created { .. } => {
                server.sync(env, &uri, &language, current.unwrap_or_default()).await;
                server.watched(env, &uri, FileEvent::Created).await;
                // A file that did not exist had nothing wrong with it.
                state.baselines.insert(path, Vec::new());
            }
            FileChange::Deleted { .. } => {
                server.close(env, &uri).await;
                server.watched(env, &uri, FileEvent::Deleted).await;
                state.baselines.remove(&path);
                state.reported.retain(|(_, reported), _| *reported != path);
            }
            FileChange::Modified { previous, .. } => {
                let first_touch = server.doc(&uri).is_none() && !state.baselines.contains_key(&path);
                if first_touch {
                    server.sync(env, &uri, &language, previous).await;
                    let budget = Deadline::after(env.seams.clock, self.config.baseline_budget);
                    if server.ready(env, budget, &cancel).await.is_ok()
                        && let Collected::Fresh(wire) = server.collect(env, &uri, budget, &cancel).await
                    {
                        let placed = server.place(&uri, &wire);
                        state.baselines.insert(path, placed);
                    }
                }
                server.sync(env, &uri, &language, current.unwrap_or_default()).await;
            }
        }
    }

    async fn diagnostics(&self, request: DiagnosticsRequest<'_>) -> DiagnosticsReport {
        let env = self.env();
        let deadline = Deadline::after(env.seams.clock, request.deadline);
        let mut report = DiagnosticsReport::default();
        let mut state = self.state.lock().await;
        let state = &mut *state;
        for path in request.paths {
            if state.closed {
                report.unavailable.push((path.clone(), Unavailable::ServerFailed));
                continue;
            }
            let Some((spec, root)) = self.route(path).await else {
                report.unavailable.push((path.clone(), Unavailable::NoServer));
                continue;
            };
            let Some(uri) = path_to_uri(path) else {
                report.unavailable.push((path.clone(), Unavailable::NoServer));
                continue;
            };
            let Some(text) = self.read(path).await else {
                report.unavailable.push((path.clone(), Unavailable::Unreadable));
                continue;
            };
            let Some(server) = server_for(&mut state.servers, &spec, &root) else {
                report.unavailable.push((path.clone(), Unavailable::NoServer));
                continue;
            };
            if let Err(unavailable) = server.ready(env, deadline, request.cancel).await {
                report.unavailable.push((path.clone(), unavailable));
                continue;
            }
            // The file may have changed since the server was last told, through
            // the shell or anything else that is not a mutation tool.
            if server.doc(&uri).is_none_or(|doc| doc.text != text) {
                server.sync(env, &uri, &language_of(path), text).await;
            }
            let wire = match server.collect(env, &uri, deadline, request.cancel).await {
                Collected::Fresh(wire) => wire,
                Collected::Pending => {
                    report.unavailable.push((path.clone(), Unavailable::TimedOut));
                    continue;
                }
            };
            let current = server.place(&uri, &wire);
            let server_name = spec.name.clone();
            let file = match request.view {
                DiagnosticsView::Current => FileDiagnostics {
                    path: path.clone(),
                    server: server_name,
                    listed: current,
                    persisting: 0,
                    resolved: 0,
                    without_baseline: false,
                },
                DiagnosticsView::Changes => {
                    let key = (request.session.as_str().to_owned(), path.clone());
                    let previous = state.reported.get(&key).or_else(|| state.baselines.get(path));
                    let file = changes(path, server_name, &current, previous);
                    state.reported.insert(key, current);
                    file
                }
            };
            report.files.push(file);
        }
        report
    }

    async fn navigate(&self, request: NavigationRequest<'_>) -> Navigation {
        let env = self.env();
        let deadline = Deadline::after(env.seams.clock, request.deadline);
        let mut state = self.state.lock().await;
        if state.closed {
            return Navigation::Unavailable(Unavailable::ServerFailed);
        }
        match request.query {
            Query::WorkspaceSymbols { query } => {
                self.workspace_symbols(env, &mut state.servers, query, deadline, request.cancel)
                    .await
            }
            query => {
                self.navigate_file(env, &mut state.servers, query, deadline, request.cancel)
                    .await
            }
        }
    }

    async fn shutdown(&self) {
        let env = self.env();
        let mut state = self.state.lock().await;
        state.closed = true;
        for server in &mut state.servers {
            server.shutdown(env).await;
        }
    }
}

/// What is new in `current` against `previous`, and what persisted or went away.
fn changes(path: &Path, server: String, current: &[Diagnostic], previous: Option<&Vec<Diagnostic>>) -> FileDiagnostics {
    let Some(previous) = previous else {
        return FileDiagnostics {
            path: path.to_path_buf(),
            server,
            listed: current.to_vec(),
            persisting: 0,
            resolved: 0,
            without_baseline: true,
        };
    };
    let mut remaining: BTreeMap<Identity, usize> = BTreeMap::new();
    for diagnostic in previous {
        *remaining.entry(identity(diagnostic)).or_default() += 1;
    }
    let mut listed = Vec::new();
    let mut persisting = 0;
    for diagnostic in current {
        match remaining.get_mut(&identity(diagnostic)) {
            Some(count) if *count > 0 => {
                *count -= 1;
                persisting += 1;
            }
            _ => listed.push(diagnostic.clone()),
        }
    }
    FileDiagnostics {
        path: path.to_path_buf(),
        server,
        listed,
        persisting,
        resolved: remaining.values().sum(),
        without_baseline: false,
    }
}

#[cfg(test)]
mod tests;
