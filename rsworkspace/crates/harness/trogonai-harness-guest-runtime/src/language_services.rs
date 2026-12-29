//! The host's language servers, as the agent's [`LanguageServices`].
//!
//! The component never starts a language server or names a command: it asks
//! the host to open a session for the workspace's roots, and the host decides
//! which servers run there. Everything crosses in the model's terms, paths and
//! one-based character columns, using the `trogonai-lsp` vocabulary.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_acp::server::{LanguageOpener, OpenedLanguage};
use trogonai_harness_host::{
    Diagnostic, DiagnosticsReport, DiagnosticsRequest, DiagnosticsView, FileChange, FileDiagnostics, LanguageServices,
    Location, Navigation, NavigationRequest, Position, Query, Severity, Symbol, Unavailable,
};

use crate::bindings::trogonstack::trogonai::language_sessions as host;
use crate::bindings::trogonstack::trogonai_lsp::types as wit;

/// Whether the host runs language servers at all.
pub(crate) fn available() -> bool {
    host::available()
}

/// What an ACP session calls to open its workspace's language servers.
pub(crate) fn opener() -> LanguageOpener {
    std::rc::Rc::new(|roots: &[PathBuf]| {
        let roots: Vec<String> = roots.iter().map(|root| path_out(root)).collect();
        let (session, deadline_millis) = host::open(&roots)?;
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the component and its imported resources are driven on one guest executor"
        )]
        let services: Arc<dyn LanguageServices> = Arc::new(WitLanguageServices { session });
        Some(OpenedLanguage {
            services,
            deadline: Duration::from_millis(u64::from(deadline_millis)),
        })
    })
}

/// One session the host opened.
struct WitLanguageServices {
    session: host::Session,
}

#[async_trait(?Send)]
impl LanguageServices for WitLanguageServices {
    async fn changed(&self, change: FileChange) {
        self.session.changed(file_change_out(change)).await;
    }

    async fn diagnostics(&self, request: DiagnosticsRequest<'_>) -> DiagnosticsReport {
        let asked = wit::DiagnosticsRequest {
            session_id: request.session.as_str().to_owned(),
            paths: request.paths.iter().map(|path| path_out(path)).collect(),
            view: match request.view {
                DiagnosticsView::Changes => wit::View::Changes,
                DiagnosticsView::Current => wit::View::Current,
            },
            deadline_millis: millis(request.deadline),
        };
        report_in(self.session.diagnostics(asked).await)
    }

    async fn navigate(&self, request: NavigationRequest<'_>) -> Navigation {
        let asked = wit::NavigationRequest {
            session_id: request.session.as_str().to_owned(),
            query: query_out(request.query),
            deadline_millis: millis(request.deadline),
        };
        navigation_in(self.session.navigate(asked).await)
    }

    async fn shutdown(&self) {
        self.session.shutdown().await;
    }
}

fn millis(duration: Duration) -> u32 {
    u32::try_from(duration.as_millis()).unwrap_or(u32::MAX)
}

fn path_out(path: &Path) -> String {
    path.to_string_lossy().into_owned()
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

fn file_change_out(change: FileChange) -> wit::FileChange {
    match change {
        FileChange::Created { path } => wit::FileChange::Created(path_out(&path)),
        FileChange::Modified { path, previous } => wit::FileChange::Modified(wit::ModifiedFile {
            path: path_out(&path),
            previous,
        }),
        FileChange::Deleted { path } => wit::FileChange::Deleted(path_out(&path)),
    }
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

const fn unavailable_in(reason: wit::Unavailable) -> Unavailable {
    match reason {
        wit::Unavailable::NoServer => Unavailable::NoServer,
        wit::Unavailable::Starting => Unavailable::Starting,
        wit::Unavailable::TimedOut => Unavailable::TimedOut,
        wit::Unavailable::ServerFailed => Unavailable::ServerFailed,
        wit::Unavailable::Unreadable => Unavailable::Unreadable,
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

fn count(n: u32) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

fn report_in(report: wit::Report) -> DiagnosticsReport {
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
                        start: position_in(diagnostic.start),
                        end: position_in(diagnostic.end),
                        code: diagnostic.code,
                        source: diagnostic.source,
                        message: diagnostic.message,
                    })
                    .collect(),
                persisting: count(file.persisting),
                resolved: count(file.resolved),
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

fn location_in(location: wit::Location) -> Location {
    Location {
        path: PathBuf::from(location.path),
        start: position_in(location.start),
        end: position_in(location.end),
    }
}

fn navigation_in(navigation: wit::Navigation) -> Navigation {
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

#[cfg(test)]
mod tests;
