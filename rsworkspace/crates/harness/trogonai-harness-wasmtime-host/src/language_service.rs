//! Language servers for a guest agent's workspace, run by the host.
//!
//! The guest names only workspace roots. Which servers run there is the host's
//! decision: the runner opens the person's own servers and the workspace's
//! they approved, exactly as the native CLI does, inside the language-server
//! component, which may start only those commands. Sessions live behind a
//! shared handle rather than in the store, because their calls are awaited
//! outside it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use trogonai_harness_host::{
    Diagnostic, DiagnosticsReport, DiagnosticsView, FileChange, Location, Navigation, Position, Query, Severity,
    Symbol, Unavailable,
};
use trogonai_harness_host_native::language_services::WasmLanguageServices;

use crate::core::trogonstack::trogonai_lsp::types as wit;

/// Opens the language servers for a workspace with these absolute roots, and
/// says how long a step should wait for their diagnostics; `None` when nothing
/// is configured there.
pub type LanguageOpenFn = Arc<dyn Fn(&[PathBuf]) -> Option<(Arc<WasmLanguageServices>, Duration)> + Send + Sync>;

/// The sessions one guest has open, and what opens them.
#[derive(Clone, Default)]
pub(crate) struct LanguageRuns {
    inner: Arc<Mutex<Runs>>,
}

#[derive(Default)]
struct Runs {
    opener: Option<LanguageOpenFn>,
    workspace: Option<PathBuf>,
    next: u32,
    open: BTreeMap<u32, Arc<WasmLanguageServices>>,
}

impl LanguageRuns {
    /// Opens sessions with `opener`, only ever for roots inside `workspace`.
    pub(crate) fn install(&self, opener: LanguageOpenFn, workspace: PathBuf) {
        let mut runs = self.lock();
        runs.opener = Some(opener);
        runs.workspace = Some(workspace);
    }

    /// Whether this host can run language servers at all.
    pub(crate) fn available(&self) -> bool {
        self.lock().opener.is_some()
    }

    /// Opens a session for `roots`, returning its handle and the step
    /// deadline in milliseconds.
    ///
    /// Every root must be absolute and inside the workspace the host admitted;
    /// a guest that names anything else is told nothing is configured.
    pub(crate) fn open(&self, roots: &[String]) -> Option<(u32, u32)> {
        let (opener, workspace) = {
            let runs = self.lock();
            (runs.opener.clone()?, runs.workspace.clone()?)
        };
        let roots: Vec<PathBuf> = roots.iter().map(PathBuf::from).collect();
        if roots.is_empty() || !roots.iter().all(|root| admitted(root, &workspace)) {
            return None;
        }
        let (services, deadline) = opener(&roots)?;
        let mut runs = self.lock();
        runs.next = runs.next.wrapping_add(1);
        let rep = runs.next;
        runs.open.insert(rep, services);
        Some((rep, u32::try_from(deadline.as_millis()).unwrap_or(u32::MAX)))
    }

    /// The session behind handle `rep`, while it is open.
    pub(crate) fn get(&self, rep: u32) -> Option<Arc<WasmLanguageServices>> {
        self.lock().open.get(&rep).cloned()
    }

    /// Forgets handle `rep`. Its servers stop once nothing holds the session.
    pub(crate) fn close(&self, rep: u32) -> Option<Arc<WasmLanguageServices>> {
        self.lock().open.remove(&rep)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Runs> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Whether `root` is a plain absolute path inside `workspace`.
fn admitted(root: &Path, workspace: &Path) -> bool {
    root.is_absolute()
        && root
            .components()
            .all(|part| matches!(part, std::path::Component::RootDir | std::path::Component::Normal(_)))
        && root.starts_with(workspace)
}

pub(crate) fn file_change_in(change: wit::FileChange) -> FileChange {
    match change {
        wit::FileChange::Created(path) => FileChange::Created {
            path: PathBuf::from(path),
        },
        wit::FileChange::Modified(file) => FileChange::Modified {
            path: PathBuf::from(file.path),
            previous: file.previous,
        },
        wit::FileChange::Deleted(path) => FileChange::Deleted {
            path: PathBuf::from(path),
        },
    }
}

pub(crate) fn diagnostics_request_in(
    request: wit::DiagnosticsRequest,
) -> (String, Vec<PathBuf>, DiagnosticsView, Duration) {
    (
        request.session_id,
        request.paths.into_iter().map(PathBuf::from).collect(),
        match request.view {
            wit::View::Changes => DiagnosticsView::Changes,
            wit::View::Current => DiagnosticsView::Current,
        },
        Duration::from_millis(u64::from(request.deadline_millis)),
    )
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

pub(crate) fn query_in(query: wit::Query) -> Query {
    match query {
        wit::Query::Definition(at) => Query::Definition {
            path: PathBuf::from(at.path),
            position: position_in(at.position),
        },
        wit::Query::References(at) => Query::References {
            path: PathBuf::from(at.path),
            position: position_in(at.position),
            include_declaration: at.include_declaration,
        },
        wit::Query::Hover(at) => Query::Hover {
            path: PathBuf::from(at.path),
            position: position_in(at.position),
        },
        wit::Query::DocumentSymbols(path) => Query::DocumentSymbols {
            path: PathBuf::from(path),
        },
        wit::Query::WorkspaceSymbols(query) => Query::WorkspaceSymbols { query },
    }
}

const fn unavailable_out(reason: Unavailable) -> wit::Unavailable {
    match reason {
        Unavailable::NoServer => wit::Unavailable::NoServer,
        Unavailable::Starting => wit::Unavailable::Starting,
        Unavailable::TimedOut => wit::Unavailable::TimedOut,
        Unavailable::ServerFailed => wit::Unavailable::ServerFailed,
        Unavailable::Unreadable => wit::Unavailable::Unreadable,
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

fn path_out(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn diagnostic_out(diagnostic: Diagnostic) -> wit::Diagnostic {
    wit::Diagnostic {
        severity: severity_out(diagnostic.severity),
        start: position_out(diagnostic.start),
        end: position_out(diagnostic.end),
        code: diagnostic.code,
        source: diagnostic.source,
        message: diagnostic.message,
    }
}

pub(crate) fn report_out(report: DiagnosticsReport) -> wit::Report {
    wit::Report {
        files: report
            .files
            .into_iter()
            .map(|file| wit::FileDiagnostics {
                path: path_out(&file.path),
                server: file.server,
                listed: file.listed.into_iter().map(diagnostic_out).collect(),
                persisting: count(file.persisting),
                resolved: count(file.resolved),
                without_baseline: file.without_baseline,
            })
            .collect(),
        unavailable: report
            .unavailable
            .into_iter()
            .map(|(path, reason)| wit::UnavailableFile {
                path: path_out(&path),
                reason: unavailable_out(reason),
            })
            .collect(),
    }
}

fn location_out(location: Location) -> wit::Location {
    wit::Location {
        path: path_out(&location.path),
        start: position_out(location.start),
        end: position_out(location.end),
    }
}

fn symbol_out(symbol: Symbol) -> wit::Symbol {
    wit::Symbol {
        name: symbol.name,
        kind: symbol.kind,
        location: location_out(symbol.location),
        container: symbol.container,
    }
}

pub(crate) fn navigation_out(navigation: Navigation) -> wit::Navigation {
    match navigation {
        Navigation::Locations {
            locations,
            outside_workspace,
        } => wit::Navigation::Locations(wit::LocationList {
            locations: locations.into_iter().map(location_out).collect(),
            outside_workspace: count(outside_workspace),
        }),
        Navigation::Hover(text) => wit::Navigation::Hover(text),
        Navigation::Symbols {
            symbols,
            outside_workspace,
        } => wit::Navigation::Symbols(wit::SymbolList {
            symbols: symbols.into_iter().map(symbol_out).collect(),
            outside_workspace: count(outside_workspace),
        }),
        Navigation::Unsupported { server } => wit::Navigation::Unsupported(server),
        Navigation::Unavailable(reason) => wit::Navigation::Unavailable(unavailable_out(reason)),
    }
}

#[cfg(test)]
mod tests;
