//! What a language server can say about the files the runtime just changed.
//!
//! After a step edits code, the cheapest way for the model to learn it broke
//! something is to be told by the tool that already knows: the language server
//! for that file. Starting and talking to that server is I/O the core must not
//! name, so it is a host capability. The native host runs the client as a
//! WebAssembly component that may only start the servers the host was configured
//! with; an embedder that already runs language servers, such as an editor, can
//! fill the same slot from what it knows.
//!
//! Everything here is in the model's terms, not the protocol's: paths rather
//! than URIs, one-based lines and columns counted in characters rather than
//! zero-based UTF-16 offsets, and a report that says plainly which files nobody
//! could answer for. An empty report is never evidence that a file is clean.

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_types::id::SessionId;

use crate::cancel::CancelToken;

/// How serious a diagnostic is, as the server ranked it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    /// The code is wrong.
    Error,
    /// The code is suspect.
    Warning,
    /// The server has something to say.
    Information,
    /// The server has a suggestion.
    Hint,
}

impl Severity {
    /// The word a person or a model reads for it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Information => "info",
            Self::Hint => "hint",
        }
    }
}

/// A place in a file, one-based, with the column counted in characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Position {
    /// The line, where the first line is 1.
    pub line: u32,
    /// The character on that line, where the first character is 1.
    pub column: u32,
}

/// One thing a language server says is wrong with a file.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Diagnostic {
    /// How serious it is.
    pub severity: Severity,
    /// Where it starts.
    pub start: Position,
    /// Where it ends.
    pub end: Position,
    /// The server's code for it, such as `E0308`, when it gave one.
    pub code: Option<String>,
    /// Which part of the server said it, such as `rustc`, when it said.
    pub source: Option<String>,
    /// What it says.
    pub message: String,
}

/// A file the runtime changed, as the language server needs to hear about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileChange {
    /// The file did not exist and now does.
    Created {
        /// The resolved path.
        path: PathBuf,
    },
    /// The file existed and its contents changed.
    Modified {
        /// The resolved path.
        path: PathBuf,
        /// What it held before, which is what lets a report say what this
        /// change introduced rather than everything the file already had wrong.
        previous: String,
    },
    /// The file existed and now does not.
    Deleted {
        /// The resolved path.
        path: PathBuf,
    },
}

impl FileChange {
    /// The path the change is about.
    #[must_use]
    pub fn path(&self) -> &std::path::Path {
        match self {
            Self::Created { path } | Self::Modified { path, .. } | Self::Deleted { path } => path,
        }
    }
}

/// Which diagnostics a report lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiagnosticsView {
    /// Only what is new since the last report this session was given for the
    /// file, with what persisted or was resolved counted. What a step is told.
    Changes,
    /// Everything the server currently says about the file. What a caller that
    /// asked is told.
    Current,
}

/// One request for diagnostics.
#[derive(Clone, Copy, Debug)]
pub struct DiagnosticsRequest<'call> {
    /// Whose report this is. Reports are remembered per session, so one
    /// session being told about an error does not hide it from another.
    pub session: &'call SessionId,
    /// The files to report on.
    pub paths: &'call [PathBuf],
    /// Which diagnostics to list.
    pub view: DiagnosticsView,
    /// How long the whole request may take.
    pub deadline: Duration,
    /// What stops it early.
    pub cancel: &'call CancelToken,
}

/// What one server said about one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDiagnostics {
    /// The file.
    pub path: PathBuf,
    /// The configured name of the server that answered.
    pub server: String,
    /// The diagnostics the view asked for.
    pub listed: Vec<Diagnostic>,
    /// How many diagnostics from the last report are still there but not
    /// listed. Always zero for [`DiagnosticsView::Current`].
    pub persisting: usize,
    /// How many diagnostics from the last report are gone.
    pub resolved: usize,
    /// Whether nothing was known about the file before this change, so what is
    /// listed may have been wrong with it already.
    pub without_baseline: bool,
}

/// Why nobody could answer for a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Unavailable {
    /// No configured server handles this kind of file.
    NoServer,
    /// The server is still starting.
    Starting,
    /// The server did not answer in time, or what it answered was out of date.
    TimedOut,
    /// The server failed and will not be restarted this session.
    ServerFailed,
    /// The file could not be read, so there was nothing to ask about.
    Unreadable,
}

impl Unavailable {
    /// The words a person or a model reads for it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NoServer => "no language server configured",
            Self::Starting => "language server still starting",
            Self::TimedOut => "language server did not answer in time",
            Self::ServerFailed => "language server failed",
            Self::Unreadable => "file could not be read",
        }
    }
}

/// Everything one request learned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiagnosticsReport {
    /// What each server said, per file it answered for.
    pub files: Vec<FileDiagnostics>,
    /// The files nobody answered for, and why.
    pub unavailable: Vec<(PathBuf, Unavailable)>,
}

/// What a navigation request asks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Query {
    /// Where the symbol at `position` is defined.
    Definition {
        /// The file the symbol is in.
        path: PathBuf,
        /// Where in it.
        position: Position,
    },
    /// Everywhere the symbol at `position` is used.
    References {
        /// The file the symbol is in.
        path: PathBuf,
        /// Where in it.
        position: Position,
        /// Whether the definition itself is listed too.
        include_declaration: bool,
    },
    /// What the server says the symbol at `position` is.
    Hover {
        /// The file the symbol is in.
        path: PathBuf,
        /// Where in it.
        position: Position,
    },
    /// The symbols a file declares.
    DocumentSymbols {
        /// The file.
        path: PathBuf,
    },
    /// The symbols, anywhere in the workspace, whose names match `query`.
    WorkspaceSymbols {
        /// What the names should match, as the server matches it.
        query: String,
    },
}

impl Query {
    /// The file the query is about, when it is about one.
    #[must_use]
    pub fn path(&self) -> Option<&std::path::Path> {
        match self {
            Self::Definition { path, .. }
            | Self::References { path, .. }
            | Self::Hover { path, .. }
            | Self::DocumentSymbols { path } => Some(path),
            Self::WorkspaceSymbols { .. } => None,
        }
    }

    /// The operation's name, as a person or a model reads it.
    #[must_use]
    pub const fn operation(&self) -> &'static str {
        match self {
            Self::Definition { .. } => "definition",
            Self::References { .. } => "references",
            Self::Hover { .. } => "hover",
            Self::DocumentSymbols { .. } => "document_symbols",
            Self::WorkspaceSymbols { .. } => "workspace_symbols",
        }
    }
}

/// One navigation request.
#[derive(Clone, Copy, Debug)]
pub struct NavigationRequest<'call> {
    /// Whose request this is.
    pub session: &'call SessionId,
    /// What it asks.
    pub query: &'call Query,
    /// How long it may take.
    pub deadline: Duration,
    /// What stops it early.
    pub cancel: &'call CancelToken,
}

/// A span of a file.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Location {
    /// The file.
    pub path: PathBuf,
    /// Where the span starts.
    pub start: Position,
    /// Where it ends.
    pub end: Position,
}

/// A named thing a server knows about.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Symbol {
    /// Its name.
    pub name: String,
    /// What kind of thing it is, such as `function` or `struct`.
    pub kind: String,
    /// Where it is declared.
    pub location: Location,
    /// What it is declared inside, such as its module or type, when known.
    pub container: Option<String>,
}

/// What a navigation request learned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Navigation {
    /// Places in files: a definition, or references.
    Locations {
        /// The places inside the workspace.
        locations: Vec<Location>,
        /// How many places the server named outside every workspace root,
        /// which are not shown.
        outside_workspace: usize,
    },
    /// What the server says the symbol is, as Markdown or plain text.
    Hover(String),
    /// Symbols.
    Symbols {
        /// The symbols declared inside the workspace.
        symbols: Vec<Symbol>,
        /// How many the server named outside every workspace root.
        outside_workspace: usize,
    },
    /// The server for the file does not offer this operation.
    Unsupported {
        /// The configured name of that server.
        server: String,
    },
    /// Nobody could answer.
    Unavailable(Unavailable),
}

/// Language servers, as the agent uses them.
///
/// No method fails the caller: a server that cannot be reached is reported as
/// [`Unavailable`] for the files it would have answered for, because a missing
/// diagnostic must never stop a turn.
///
/// The futures are not `Send`, like the agent's other runtime dependencies: the
/// turn that awaits them is not moved between threads, and a client that holds
/// a pipe's write state across an await should not have to pretend otherwise.
#[async_trait(?Send)]
pub trait LanguageServices: Send + Sync {
    /// Tells the servers a file changed. Starts a server for it if one is
    /// configured and not running. Does not wait for analysis.
    async fn changed(&self, change: FileChange);

    /// What the servers say about `request.paths`, waiting at most until the
    /// request's deadline.
    async fn diagnostics(&self, request: DiagnosticsRequest<'_>) -> DiagnosticsReport;

    /// What the servers know about a symbol or a file, waiting at most until
    /// the request's deadline. A request about a file is answered against the
    /// file's current text.
    async fn navigate(&self, request: NavigationRequest<'_>) -> Navigation;

    /// Stops every server. Later calls report [`Unavailable::ServerFailed`].
    async fn shutdown(&self);
}

#[cfg(feature = "memory")]
pub use scripted::ScriptedLanguageServices;

#[cfg(feature = "memory")]
mod scripted {
    use std::sync::Mutex;

    use super::{
        DiagnosticsReport, DiagnosticsRequest, DiagnosticsView, FileChange, LanguageServices, Navigation,
        NavigationRequest, Query, Unavailable,
    };
    use async_trait::async_trait;

    /// Language services that answer from a script, for tests of the code
    /// that consumes the capability.
    ///
    /// Each diagnostics request takes the next scripted report, or an empty one
    /// when the script has run out; every change and request is recorded.
    #[derive(Debug, Default)]
    pub struct ScriptedLanguageServices {
        state: Mutex<State>,
    }

    #[derive(Debug, Default)]
    struct State {
        reports: Vec<DiagnosticsReport>,
        changes: Vec<FileChange>,
        requests: Vec<(Vec<std::path::PathBuf>, DiagnosticsView)>,
        navigations: Vec<Navigation>,
        queries: Vec<Query>,
        shut_down: bool,
    }

    impl ScriptedLanguageServices {
        /// Services with nothing scripted.
        #[must_use]
        pub fn new() -> Self {
            Self::default()
        }

        /// The same services, answering the next request with `report`.
        #[must_use]
        pub fn answering(self, report: DiagnosticsReport) -> Self {
            self.state
                .lock()
                .expect("scripted language services poisoned")
                .reports
                .push(report);
            self
        }

        /// The same services, answering the next navigation request with
        /// `navigation`. Without one scripted, a request is answered
        /// [`Unavailable::NoServer`].
        #[must_use]
        pub fn navigating(self, navigation: Navigation) -> Self {
            self.state
                .lock()
                .expect("scripted language services poisoned")
                .navigations
                .push(navigation);
            self
        }

        /// Every navigation query, in order.
        #[must_use]
        pub fn queries(&self) -> Vec<Query> {
            self.state
                .lock()
                .expect("scripted language services poisoned")
                .queries
                .clone()
        }

        /// Every change the services were told about, in order.
        #[must_use]
        pub fn changes(&self) -> Vec<FileChange> {
            self.state
                .lock()
                .expect("scripted language services poisoned")
                .changes
                .clone()
        }

        /// Every request's paths and view, in order.
        #[must_use]
        pub fn requests(&self) -> Vec<(Vec<std::path::PathBuf>, DiagnosticsView)> {
            self.state
                .lock()
                .expect("scripted language services poisoned")
                .requests
                .clone()
        }

        /// Whether the services were shut down.
        #[must_use]
        pub fn shut_down(&self) -> bool {
            self.state
                .lock()
                .expect("scripted language services poisoned")
                .shut_down
        }
    }

    #[async_trait(?Send)]
    impl LanguageServices for ScriptedLanguageServices {
        async fn changed(&self, change: FileChange) {
            self.state
                .lock()
                .expect("scripted language services poisoned")
                .changes
                .push(change);
        }

        async fn diagnostics(&self, request: DiagnosticsRequest<'_>) -> DiagnosticsReport {
            let mut state = self.state.lock().expect("scripted language services poisoned");
            state.requests.push((request.paths.to_vec(), request.view));
            if state.reports.is_empty() {
                DiagnosticsReport::default()
            } else {
                state.reports.remove(0)
            }
        }

        async fn navigate(&self, request: NavigationRequest<'_>) -> Navigation {
            let mut state = self.state.lock().expect("scripted language services poisoned");
            state.queries.push(request.query.clone());
            if state.navigations.is_empty() {
                Navigation::Unavailable(Unavailable::NoServer)
            } else {
                state.navigations.remove(0)
            }
        }

        async fn shutdown(&self) {
            self.state
                .lock()
                .expect("scripted language services poisoned")
                .shut_down = true;
        }
    }
}
