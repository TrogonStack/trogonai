#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! `language-server` guest: the Language Server Protocol client behind the
//! typed `trogonstack:trogonai-lsp` interface.
//!
//! The agent never speaks LSP. It opens a session here and asks in its own
//! terms; this component runs `trogonai-harness-lsp` against three host
//! imports: `process` to start the configured servers and talk over their
//! pipes, `workspace-read` to read the files it tells them about, and the WASI
//! clocks to measure every wait. What a server writes is parsed here, inside
//! the component's limits, never in the host.

#![deny(unsafe_code)]

mod adapters;
mod constants;
#[path = "../../../../wasm-shared/wasi_clock.rs"]
mod wasi_clock;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use trogonai_harness_host::{
    CancelToken, Diagnostic, DiagnosticsReport, DiagnosticsRequest, DiagnosticsView, FileChange, LanguageServices,
    Location, Navigation, NavigationRequest, Position, Query, Severity, Symbol, Unavailable,
};
use trogonai_harness_lsp::{LspConfig, LspHost, LspService, ServerSpec};
use trogonai_harness_types::id::SessionId;

#[allow(unsafe_code, reason = "wit-bindgen generates the export and import glue")]
mod bindings;

use bindings::exports::trogonstack::trogonai_lsp::language_services::{Guest, GuestSession, Session as SessionHandle};
use bindings::trogonstack::trogonai_lsp::types as wit;

struct Component;

/// One open session: the configured servers and everything they were told.
pub struct Session {
    service: LspService,
}

impl Guest for Component {
    type Session = Session;

    async fn open(config: wit::SessionConfig) -> Result<SessionHandle, wit::LspError> {
        let (lsp_config, roots) = lsp_config(config)?;
        let host = LspHost {
            attach: Arc::new(adapters::WitProcesses),
            files: Arc::new(adapters::WitWorkspaceFiles::new(roots)),
            clock: Arc::new(wasi_clock::WasiClock::new()),
            timer: Arc::new(wasi_clock::WasiTimer),
        };
        Ok(SessionHandle::new(Session {
            service: LspService::new(lsp_config, host),
        }))
    }
}

impl GuestSession for Session {
    async fn changed(&self, change: wit::FileChange) {
        self.service.changed(file_change(change)).await;
    }

    async fn diagnostics(&self, request: wit::DiagnosticsRequest) -> wit::Report {
        let paths: Vec<PathBuf> = request.paths.into_iter().map(PathBuf::from).collect();
        let Ok(session) = SessionId::new(request.session_id) else {
            return wit::Report {
                files: Vec::new(),
                unavailable: paths
                    .into_iter()
                    .map(|path| unavailable(path, Unavailable::NoServer))
                    .collect(),
            };
        };
        // Cancelling the call drops this future, which is what stops the wait;
        // the token only has to exist for the client's own checks.
        let cancel = CancelToken::new();
        let report = self
            .service
            .diagnostics(DiagnosticsRequest {
                session: &session,
                paths: &paths,
                view: match request.view {
                    wit::View::Changes => DiagnosticsView::Changes,
                    wit::View::Current => DiagnosticsView::Current,
                },
                deadline: Duration::from_millis(u64::from(request.deadline_millis)),
                cancel: &cancel,
            })
            .await;
        report_out(report)
    }

    async fn navigate(&self, request: wit::NavigationRequest) -> wit::Navigation {
        let Ok(session) = SessionId::new(request.session_id) else {
            return wit::Navigation::Unavailable(wit::Unavailable::NoServer);
        };
        let query = query_in(request.query);
        let cancel = CancelToken::new();
        let navigation = self
            .service
            .navigate(NavigationRequest {
                session: &session,
                query: &query,
                deadline: Duration::from_millis(u64::from(request.deadline_millis)),
                cancel: &cancel,
            })
            .await;
        navigation_out(navigation)
    }

    async fn shutdown(&self) {
        self.service.shutdown().await;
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

fn query_in(query: wit::Query) -> Query {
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

fn location_out(location: Location) -> wit::Location {
    wit::Location {
        path: path_out(location.path),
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

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn navigation_out(navigation: Navigation) -> wit::Navigation {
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

const fn unavailable_out(reason: Unavailable) -> wit::Unavailable {
    match reason {
        Unavailable::NoServer => wit::Unavailable::NoServer,
        Unavailable::Starting => wit::Unavailable::Starting,
        Unavailable::TimedOut => wit::Unavailable::TimedOut,
        Unavailable::ServerFailed => wit::Unavailable::ServerFailed,
        Unavailable::Unreadable => wit::Unavailable::Unreadable,
    }
}

/// The client's configuration, and each root's workspace id, from the WIT record.
fn lsp_config(config: wit::SessionConfig) -> Result<(LspConfig, Vec<(PathBuf, String)>), wit::LspError> {
    let roots = config
        .roots
        .into_iter()
        .map(|root| {
            if root.path.starts_with('/') {
                Ok((PathBuf::from(root.path), root.workspace_id))
            } else {
                Err(wit::LspError::InvalidConfig(format!(
                    "workspace root {:?} is not absolute",
                    root.path
                )))
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let servers = config
        .servers
        .into_iter()
        .map(|server| {
            Ok(ServerSpec {
                initialization_options: json_payload(
                    &server.name,
                    "initialization options",
                    server.initialization_options_json.as_deref(),
                )?,
                settings: json_payload(&server.name, "settings", server.settings_json.as_deref())?,
                name: server.name,
                program: server.program,
                args: server.args,
                env: server.env,
                extensions: server.extensions,
                root_markers: server.root_markers,
                min_severity: severity_in(server.min_severity),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if config.max_frame_bytes == 0 {
        return Err(wit::LspError::InvalidConfig(
            "max-frame-bytes must not be zero".to_owned(),
        ));
    }
    let lsp = LspConfig {
        servers,
        roots: roots.iter().map(|(path, _)| path.clone()).collect(),
        quiet: Duration::from_millis(u64::from(config.quiet_millis)),
        baseline_budget: Duration::from_millis(u64::from(config.baseline_budget_millis)),
        change_budget: Duration::from_millis(u64::from(config.change_budget_millis)),
        max_frame_bytes: usize::try_from(config.max_frame_bytes).unwrap_or(usize::MAX),
    };
    Ok((lsp, roots))
}

fn json_payload(server: &str, what: &str, text: Option<&str>) -> Result<Option<Value>, wit::LspError> {
    text.map(|text| {
        serde_json::from_str(text)
            .map_err(|_| wit::LspError::InvalidConfig(format!("the {what} for {server:?} are not JSON")))
    })
    .transpose()
}

fn file_change(change: wit::FileChange) -> FileChange {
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

const fn severity_in(severity: wit::Severity) -> Severity {
    match severity {
        wit::Severity::Error => Severity::Error,
        wit::Severity::Warning => Severity::Warning,
        wit::Severity::Information => Severity::Information,
        wit::Severity::Hint => Severity::Hint,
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

fn path_out(path: PathBuf) -> String {
    path.into_os_string()
        .into_string()
        .unwrap_or_else(|path| path.to_string_lossy().into_owned())
}

fn unavailable(path: PathBuf, reason: Unavailable) -> wit::UnavailableFile {
    wit::UnavailableFile {
        path: path_out(path),
        reason: unavailable_out(reason),
    }
}

fn report_out(report: DiagnosticsReport) -> wit::Report {
    wit::Report {
        files: report
            .files
            .into_iter()
            .map(|file| wit::FileDiagnostics {
                path: path_out(file.path),
                server: file.server,
                listed: file.listed.into_iter().map(diagnostic_out).collect(),
                persisting: u32::try_from(file.persisting).unwrap_or(u32::MAX),
                resolved: u32::try_from(file.resolved).unwrap_or(u32::MAX),
                without_baseline: file.without_baseline,
            })
            .collect(),
        unavailable: report
            .unavailable
            .into_iter()
            .map(|(path, reason)| unavailable(path, reason))
            .collect(),
    }
}

#[cfg(test)]
mod tests;
