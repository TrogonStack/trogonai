//! The service end to end, against a language server that answers what it is sent.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::{Value, json};
use trogonai_harness_host::fs::FileSystem;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem};
use trogonai_harness_host::process::{Command, ExitStatus, ProcessError};
use trogonai_harness_host::{
    Attached, AttachedProcess, CancelToken, ChildOutput, DiagnosticsReport, DiagnosticsRequest, DiagnosticsView,
    FileChange, LanguageServices, Location, Navigation, NavigationRequest, Position, ProcessAttach, Query, Severity,
    Unavailable,
};
use trogonai_harness_types::id::SessionId;

use crate::config::{LspConfig, ServerSpec};
use crate::service::{LspHost, LspService};

/// How the fake server reports diagnostics.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// It answers `textDocument/diagnostic`.
    Pull,
    /// It publishes after every change, for the version it was sent.
    Push,
    /// It publishes after every change, for the version before the one it was sent.
    PushStale,
    /// It never answers `initialize`.
    Silent,
}

#[derive(Default)]
struct Inner {
    input: Vec<u8>,
    output: VecDeque<Vec<u8>>,
    closed: bool,
    received: Vec<Value>,
    docs: BTreeMap<String, String>,
    starts: usize,
    /// Navigation methods the server offers, and the result it gives each.
    answers: BTreeMap<String, Value>,
}

/// A language server that diagnoses every line containing `BAD` or `OLD`.
#[derive(Clone)]
struct FakeServer {
    mode: Mode,
    refuse_to_start: bool,
    inner: Arc<Mutex<Inner>>,
}

impl FakeServer {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            refuse_to_start: false,
            inner: Arc::default(),
        }
    }

    fn methods(&self) -> Vec<String> {
        self.inner
            .lock()
            .unwrap()
            .received
            .iter()
            .filter_map(|frame| frame["method"].as_str().map(str::to_owned))
            .collect()
    }

    fn starts(&self) -> usize {
        self.inner.lock().unwrap().starts
    }

    /// The same server, offering `method` and answering it with `result`.
    fn answering(self, method: &str, result: Value) -> Self {
        self.inner.lock().unwrap().answers.insert(method.to_owned(), result);
        self
    }

    /// Every frame received with `method`, in order.
    fn received(&self, method: &str) -> Vec<Value> {
        self.inner
            .lock()
            .unwrap()
            .received
            .iter()
            .filter(|frame| frame["method"] == method)
            .cloned()
            .collect()
    }
}

/// The provider each navigation method is offered under.
fn provider(method: &str) -> &'static str {
    match method {
        "textDocument/definition" => "definitionProvider",
        "textDocument/references" => "referencesProvider",
        "textDocument/hover" => "hoverProvider",
        "textDocument/documentSymbol" => "documentSymbolProvider",
        "workspace/symbol" => "workspaceSymbolProvider",
        other => panic!("not a navigation method: {other}"),
    }
}

fn diagnose(text: &str) -> Vec<Value> {
    text.lines()
        .enumerate()
        .filter_map(|(line, content)| {
            let message = if content.contains("BAD") {
                "bad thing"
            } else if content.contains("OLD") {
                "old problem"
            } else {
                return None;
            };
            Some(json!({
                "range": {"start": {"line": line, "character": 0},
                          "end": {"line": line, "character": 3}},
                "severity": 1, "source": "fake", "message": message,
            }))
        })
        .collect()
}

fn framed(body: &Value) -> Vec<u8> {
    let body = body.to_string();
    format!("Content-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
}

impl Inner {
    fn answer(&mut self, mode: Mode, frame: &Value) -> Vec<Value> {
        let method = frame["method"].as_str().unwrap_or_default();
        let id = frame.get("id").cloned();
        let uri = frame
            .pointer("/params/textDocument/uri")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        match method {
            "initialize" if mode != Mode::Silent => {
                let mut capabilities = if mode == Mode::Pull {
                    json!({"diagnosticProvider": {"interFileDependencies": false}})
                } else {
                    json!({})
                };
                for method in self.answers.keys() {
                    capabilities[provider(method)] = json!(true);
                }
                vec![json!({"jsonrpc": "2.0", "id": id, "result": {"capabilities": capabilities}})]
            }
            "shutdown" => vec![json!({"jsonrpc": "2.0", "id": id, "result": null})],
            offered if self.answers.contains_key(offered) => {
                vec![json!({"jsonrpc": "2.0", "id": id, "result": self.answers[offered]})]
            }
            "textDocument/diagnostic" => {
                let text = self.docs.get(&uri).cloned().unwrap_or_default();
                vec![json!({"jsonrpc": "2.0", "id": id,
                            "result": {"kind": "full", "items": diagnose(&text)}})]
            }
            "textDocument/didOpen" | "textDocument/didChange" => {
                let text = frame
                    .pointer("/params/textDocument/text")
                    .or_else(|| frame.pointer("/params/contentChanges/0/text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let version = frame
                    .pointer("/params/textDocument/version")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                self.docs.insert(uri.clone(), text.clone());
                let published = match mode {
                    Mode::Push => version,
                    Mode::PushStale => version - 1,
                    Mode::Pull | Mode::Silent => return Vec::new(),
                };
                vec![json!({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
                            "params": {"uri": uri, "version": published,
                                       "diagnostics": diagnose(&text)}})]
            }
            _ => Vec::new(),
        }
    }
}

struct FakeHandle {
    mode: Mode,
    inner: Arc<Mutex<Inner>>,
}

#[async_trait]
impl AttachedProcess for FakeHandle {
    async fn write(&mut self, bytes: &[u8]) -> Result<(), ProcessError> {
        let mut inner = self.inner.lock().unwrap();
        inner.input.extend_from_slice(bytes);
        while let Some(end) = inner.input.windows(4).position(|w| w == b"\r\n\r\n") {
            let header = String::from_utf8_lossy(&inner.input[..end]).into_owned();
            let length: usize = header
                .trim()
                .trim_start_matches("Content-Length:")
                .trim()
                .parse()
                .unwrap();
            if inner.input.len() < end + 4 + length {
                break;
            }
            let body: Vec<u8> = inner.input.drain(..end + 4 + length).skip(end + 4).collect();
            let frame: Value = serde_json::from_slice(&body).unwrap();
            inner.received.push(frame.clone());
            for reply in inner.answer(self.mode, &frame) {
                inner.output.push_back(framed(&reply));
            }
        }
        Ok(())
    }

    async fn close_input(&mut self) {
        self.inner.lock().unwrap().closed = true;
    }

    async fn terminate(&mut self) {
        self.inner.lock().unwrap().closed = true;
    }

    async fn reap(&mut self) -> Option<ExitStatus> {
        None
    }
}

#[async_trait]
impl ProcessAttach for FakeServer {
    async fn attach(&self, command: Command) -> Result<Attached, ProcessError> {
        if self.refuse_to_start {
            return Err(ProcessError::SpawnFailed(command.program));
        }
        {
            let mut inner = self.inner.lock().unwrap();
            inner.starts += 1;
            inner.closed = false;
            inner.output.clear();
            inner.docs.clear();
        }
        let reader = Arc::clone(&self.inner);
        let output: ChildOutput = Box::pin(futures_util::stream::poll_fn(move |_| {
            let mut inner = reader.lock().unwrap();
            match inner.output.pop_front() {
                Some(chunk) => Poll::Ready(Some(Ok(chunk.into()))),
                None if inner.closed => Poll::Ready(None),
                None => Poll::Pending,
            }
        }));
        Ok(Attached {
            process: Box::new(FakeHandle {
                mode: self.mode,
                inner: Arc::clone(&self.inner),
            }),
            output,
        })
    }
}

struct Harness {
    server: FakeServer,
    files: MemoryFileSystem,
    clock: FixedClock,
    service: LspService,
    session: SessionId,
}

const ROOT: &str = "/work";

fn harness(server: FakeServer, files: MemoryFileSystem) -> Harness {
    let files = files.with_directory("/work/src");
    let clock = FixedClock::new();
    let spec = ServerSpec {
        name: "fake".to_owned(),
        program: "fake-server".to_owned(),
        args: Vec::new(),
        env: Vec::new(),
        extensions: vec!["rs".to_owned()],
        root_markers: vec!["Cargo.toml".to_owned()],
        initialization_options: None,
        settings: None,
        min_severity: Severity::Error,
    };
    let host = LspHost {
        attach: Arc::new(server.clone()),
        files: Arc::new(files.clone()),
        clock: Arc::new(clock.clone()),
        timer: Arc::new(FixedTimer::on(clock.clone())),
    };
    Harness {
        server,
        files,
        clock,
        service: LspService::new(LspConfig::new(vec![spec], vec![PathBuf::from(ROOT)]), host),
        session: SessionId::new("r-session").unwrap(),
    }
}

impl Harness {
    fn report(&self, path: &str, view: DiagnosticsView) -> DiagnosticsReport {
        let paths = [PathBuf::from(path)];
        block_on(self.service.diagnostics(DiagnosticsRequest {
            session: &self.session,
            paths: &paths,
            view,
            deadline: Duration::from_secs(3),
            cancel: &CancelToken::new(),
        }))
    }

    fn write(&self, path: &str, text: &str) {
        block_on(self.files.write(Path::new(path), text.as_bytes())).unwrap();
    }

    fn modified(&self, path: &str, previous: &str, now: &str) {
        self.write(path, now);
        block_on(self.service.changed(FileChange::Modified {
            path: PathBuf::from(path),
            previous: previous.to_owned(),
        }));
    }
}

impl Harness {
    fn navigate(&self, query: Query) -> Navigation {
        block_on(self.service.navigate(NavigationRequest {
            session: &self.session,
            query: &query,
            deadline: Duration::from_secs(3),
            cancel: &CancelToken::new(),
        }))
    }
}

fn at(line: u32, column: u32) -> Position {
    Position { line, column }
}

fn wire_range(line: u32, from: u32, to: u32) -> Value {
    json!({"start": {"line": line, "character": from}, "end": {"line": line, "character": to}})
}

fn messages(report: &DiagnosticsReport) -> Vec<String> {
    report
        .files
        .iter()
        .flat_map(|file| file.listed.iter().map(|d| d.message.clone()))
        .collect()
}

#[test]
fn pull_diagnostics_are_used_when_offered_and_only_what_the_edit_introduced_is_listed() {
    let h = harness(FakeServer::new(Mode::Pull), MemoryFileSystem::new());
    h.modified("/work/src/a.rs", "OLD\nok\n", "OLD\nBAD\n");

    let report = h.report("/work/src/a.rs", DiagnosticsView::Changes);

    assert_eq!(messages(&report), vec!["bad thing"]);
    let file = &report.files[0];
    assert_eq!(file.persisting, 1);
    assert_eq!(file.resolved, 0);
    assert!(!file.without_baseline);
    assert_eq!(file.listed[0].start.line, 2);
    assert!(h.server.methods().contains(&"textDocument/diagnostic".to_owned()));
}

#[test]
fn a_fix_reports_the_error_as_resolved_on_the_next_report() {
    let h = harness(FakeServer::new(Mode::Pull), MemoryFileSystem::new());
    h.modified("/work/src/a.rs", "ok\n", "BAD\n");
    assert_eq!(
        messages(&h.report("/work/src/a.rs", DiagnosticsView::Changes)),
        vec!["bad thing"]
    );

    h.modified("/work/src/a.rs", "BAD\n", "ok\n");
    let report = h.report("/work/src/a.rs", DiagnosticsView::Changes);

    assert!(report.files[0].listed.is_empty());
    assert_eq!(report.files[0].resolved, 1);
}

#[test]
fn a_pushed_report_for_the_version_sent_is_fresh() {
    let h = harness(FakeServer::new(Mode::Push), MemoryFileSystem::new());
    h.modified("/work/src/a.rs", "ok\n", "BAD\n");

    let report = h.report("/work/src/a.rs", DiagnosticsView::Changes);

    assert_eq!(messages(&report), vec!["bad thing"]);
    assert!(report.unavailable.is_empty());
}

#[test]
fn a_late_publish_for_an_old_version_is_not_fresh() {
    let h = harness(FakeServer::new(Mode::PushStale), MemoryFileSystem::new());
    h.modified("/work/src/a.rs", "ok\n", "BAD\n");

    let report = h.report("/work/src/a.rs", DiagnosticsView::Changes);

    assert!(report.files.is_empty(), "nothing out of date is shown as an answer");
    assert_eq!(
        report.unavailable,
        vec![(PathBuf::from("/work/src/a.rs"), Unavailable::TimedOut)]
    );
}

#[test]
fn a_server_that_never_answers_initialize_is_reported_as_starting_without_holding_the_call() {
    let h = harness(FakeServer::new(Mode::Silent), MemoryFileSystem::new());
    h.write("/work/src/a.rs", "BAD\n");

    let report = h.report("/work/src/a.rs", DiagnosticsView::Current);

    assert_eq!(
        report.unavailable,
        vec![(PathBuf::from("/work/src/a.rs"), Unavailable::Starting)]
    );
    assert_eq!(h.server.starts(), 1, "a slow start is waited for, not restarted");
    let again = h.report("/work/src/a.rs", DiagnosticsView::Current);
    assert_eq!(again.unavailable[0].1, Unavailable::Starting);
    assert_eq!(h.server.starts(), 1);
}

#[test]
fn a_server_that_cannot_start_is_retried_with_backoff_and_then_given_up_on() {
    let mut server = FakeServer::new(Mode::Pull);
    server.refuse_to_start = true;
    let h = harness(server, MemoryFileSystem::new().with_file("/work/src/a.rs", "ok\n"));

    let mut outcomes = Vec::new();
    for _ in 0..6 {
        outcomes.push(h.report("/work/src/a.rs", DiagnosticsView::Current).unavailable[0].1);
        h.clock.advance(Duration::from_secs(31));
    }

    assert_eq!(outcomes[0], Unavailable::Starting);
    assert_eq!(outcomes.last(), Some(&Unavailable::ServerFailed));
}

#[test]
fn files_no_server_handles_or_outside_the_workspace_say_so() {
    let files = MemoryFileSystem::new()
        .with_file("/work/notes.txt", "BAD")
        .with_file("/elsewhere/a.rs", "BAD");
    let h = harness(FakeServer::new(Mode::Pull), files);

    assert_eq!(
        h.report("/work/notes.txt", DiagnosticsView::Current).unavailable[0].1,
        Unavailable::NoServer
    );
    assert_eq!(
        h.report("/elsewhere/a.rs", DiagnosticsView::Current).unavailable[0].1,
        Unavailable::NoServer
    );
    assert_eq!(h.server.starts(), 0);
}

#[test]
fn a_file_that_cannot_be_read_is_reported_rather_than_left_out() {
    let h = harness(FakeServer::new(Mode::Pull), MemoryFileSystem::new());

    let report = h.report("/work/src/missing.rs", DiagnosticsView::Current);

    assert_eq!(
        report.unavailable,
        vec![(PathBuf::from("/work/src/missing.rs"), Unavailable::Unreadable)]
    );
}

#[test]
fn a_created_file_lists_everything_against_an_empty_baseline() {
    let h = harness(FakeServer::new(Mode::Pull), MemoryFileSystem::new());
    h.write("/work/src/new.rs", "BAD\n");
    block_on(h.service.changed(FileChange::Created {
        path: PathBuf::from("/work/src/new.rs"),
    }));

    let report = h.report("/work/src/new.rs", DiagnosticsView::Changes);

    assert_eq!(messages(&report), vec!["bad thing"]);
    assert!(!report.files[0].without_baseline);
    assert!(
        h.server
            .methods()
            .contains(&"workspace/didChangeWatchedFiles".to_owned())
    );
}

#[test]
fn a_change_made_behind_the_clients_back_is_seen_by_the_next_request() {
    let h = harness(FakeServer::new(Mode::Pull), MemoryFileSystem::new());
    h.write("/work/src/a.rs", "ok\n");
    assert!(messages(&h.report("/work/src/a.rs", DiagnosticsView::Current)).is_empty());

    h.write("/work/src/a.rs", "BAD\n");
    let report = h.report("/work/src/a.rs", DiagnosticsView::Current);

    assert_eq!(messages(&report), vec!["bad thing"]);
    assert!(h.server.methods().contains(&"textDocument/didChange".to_owned()));
}

#[test]
fn reports_are_remembered_per_session() {
    let h = harness(FakeServer::new(Mode::Pull), MemoryFileSystem::new());
    h.modified("/work/src/a.rs", "ok\n", "BAD\n");
    assert_eq!(
        messages(&h.report("/work/src/a.rs", DiagnosticsView::Changes)),
        vec!["bad thing"]
    );

    let other = SessionId::new("s-session").unwrap();
    let paths = [PathBuf::from("/work/src/a.rs")];
    let report = block_on(h.service.diagnostics(DiagnosticsRequest {
        session: &other,
        paths: &paths,
        view: DiagnosticsView::Changes,
        deadline: Duration::from_secs(3),
        cancel: &CancelToken::new(),
    }));

    assert_eq!(messages(&report), vec!["bad thing"], "another session is still told");
}

#[test]
fn shutdown_stops_the_server_and_later_requests_say_it_failed() {
    let h = harness(FakeServer::new(Mode::Pull), MemoryFileSystem::new());
    h.write("/work/src/a.rs", "ok\n");
    let _ = h.report("/work/src/a.rs", DiagnosticsView::Current);

    block_on(h.service.shutdown());

    let methods = h.server.methods();
    assert!(methods.ends_with(&["shutdown".to_owned(), "exit".to_owned()]));
    assert_eq!(
        h.report("/work/src/a.rs", DiagnosticsView::Current).unavailable[0].1,
        Unavailable::ServerFailed
    );
}

#[test]
fn definition_lands_on_the_target_file_and_character() {
    let server = FakeServer::new(Mode::Pull).answering(
        "textDocument/definition",
        json!([{
            "targetUri": "file:///work/src/b.rs",
            "targetRange": wire_range(0, 0, 14),
            "targetSelectionRange": wire_range(0, 3, 9),
        }]),
    );
    let h = harness(server, MemoryFileSystem::new());
    h.write("/work/src/a.rs", "fn main() { helper(); }\n");
    h.write("/work/src/b.rs", "fn helper() {}\n");

    let found = h.navigate(Query::Definition {
        path: PathBuf::from("/work/src/a.rs"),
        position: at(1, 13),
    });

    assert_eq!(
        found,
        Navigation::Locations {
            locations: vec![Location {
                path: PathBuf::from("/work/src/b.rs"),
                start: at(1, 4),
                end: at(1, 10),
            }],
            outside_workspace: 0,
        }
    );
    let asked = h.server.received("textDocument/definition");
    assert_eq!(asked[0]["params"]["position"], json!({"line": 0, "character": 12}));
}

#[test]
fn positions_are_counted_in_utf16_on_the_wire_and_in_characters_for_the_model() {
    // "é" is one UTF-16 unit and "𝄞" two: `parse` is the tenth character but
    // starts at UTF-16 offset 10 only because the clef takes two.
    let line = "let é𝄞 = parse();";
    let server = FakeServer::new(Mode::Pull).answering(
        "textDocument/references",
        json!([{"uri": "file:///work/src/a.rs", "range": wire_range(0, 10, 15)}]),
    );
    let h = harness(server, MemoryFileSystem::new());
    h.write("/work/src/a.rs", line);

    let found = h.navigate(Query::References {
        path: PathBuf::from("/work/src/a.rs"),
        position: at(1, 10),
        include_declaration: true,
    });

    let asked = h.server.received("textDocument/references");
    assert_eq!(asked[0]["params"]["position"]["character"], json!(10));
    assert_eq!(asked[0]["params"]["context"], json!({"includeDeclaration": true}));
    let Navigation::Locations { locations, .. } = found else {
        panic!("expected locations, got {found:?}");
    };
    assert_eq!(locations[0].start, at(1, 10));
    assert_eq!(locations[0].end, at(1, 15));
}

#[test]
fn references_outside_the_workspace_are_dropped_and_counted() {
    let server = FakeServer::new(Mode::Pull).answering(
        "textDocument/references",
        json!([
            {"uri": "file:///work/src/b.rs", "range": wire_range(0, 0, 1)},
            {"uri": "file:///usr/lib/rust/core.rs", "range": wire_range(0, 0, 1)},
            {"uri": "file:///work/../etc/passwd", "range": wire_range(0, 0, 1)},
            {"uri": "untitled:Untitled-1", "range": wire_range(0, 0, 1)},
        ]),
    );
    let h = harness(server, MemoryFileSystem::new());
    h.write("/work/src/a.rs", "x\n");

    let found = h.navigate(Query::References {
        path: PathBuf::from("/work/src/a.rs"),
        position: at(1, 1),
        include_declaration: false,
    });

    let Navigation::Locations {
        locations,
        outside_workspace,
    } = found
    else {
        panic!("expected locations, got {found:?}");
    };
    let paths: Vec<_> = locations.iter().map(|l| l.path.clone()).collect();
    assert_eq!(paths, vec![PathBuf::from("/work/src/b.rs")]);
    assert_eq!(outside_workspace, 3);
}

#[test]
fn a_server_without_hover_says_so() {
    let server = FakeServer::new(Mode::Pull).answering("textDocument/definition", json!(null));
    let h = harness(server, MemoryFileSystem::new());
    h.write("/work/src/a.rs", "x\n");

    let found = h.navigate(Query::Hover {
        path: PathBuf::from("/work/src/a.rs"),
        position: at(1, 1),
    });

    assert_eq!(
        found,
        Navigation::Unsupported {
            server: "fake".to_owned()
        }
    );
    assert!(h.server.received("textDocument/hover").is_empty());
}

#[test]
fn document_symbols_are_flattened_with_their_containers() {
    let server = FakeServer::new(Mode::Pull).answering(
        "textDocument/documentSymbol",
        json!([{
            "name": "Parser", "kind": 23, "range": wire_range(0, 0, 20),
            "selectionRange": wire_range(0, 7, 13),
            "children": [{"name": "parse", "kind": 6, "range": wire_range(1, 0, 20),
                          "selectionRange": wire_range(1, 7, 12)}],
        }]),
    );
    let h = harness(server, MemoryFileSystem::new());
    h.write("/work/src/a.rs", "struct Parser {}\nimpl  parse\n");

    let found = h.navigate(Query::DocumentSymbols {
        path: PathBuf::from("/work/src/a.rs"),
    });

    let Navigation::Symbols { symbols, .. } = found else {
        panic!("expected symbols, got {found:?}");
    };
    let named: Vec<_> = symbols
        .iter()
        .map(|s| {
            (
                s.name.as_str(),
                s.kind.as_str(),
                s.container.as_deref(),
                s.location.start,
            )
        })
        .collect();
    assert_eq!(
        named,
        vec![
            ("Parser", "struct", None, at(1, 8)),
            ("parse", "method", Some("Parser"), at(2, 8)),
        ]
    );
}

#[test]
fn a_request_runs_against_the_files_current_text() {
    let server = FakeServer::new(Mode::Pull).answering("textDocument/hover", json!(null));
    let h = harness(server, MemoryFileSystem::new());
    h.modified("/work/src/a.rs", "old\n", "one\n");
    // Changed behind the client's back, as a shell command would.
    h.write("/work/src/a.rs", "two\n");

    let found = h.navigate(Query::Hover {
        path: PathBuf::from("/work/src/a.rs"),
        position: at(1, 1),
    });

    assert_eq!(found, Navigation::Hover(String::new()));
    let methods = h.server.methods();
    let hover = methods.iter().position(|m| m == "textDocument/hover").unwrap();
    let last_change = methods.iter().rposition(|m| m == "textDocument/didChange").unwrap();
    assert!(last_change < hover, "the new text is sent before the question");
    let changes = h.server.received("textDocument/didChange");
    assert_eq!(
        changes.last().unwrap()["params"]["contentChanges"][0]["text"],
        json!("two\n")
    );
}

#[test]
fn a_symbol_search_starts_no_server_and_asks_the_running_ones() {
    let server = FakeServer::new(Mode::Pull)
        .answering("textDocument/hover", json!({"contents": "x"}))
        .answering(
            "workspace/symbol",
            json!([{"name": "parse", "kind": 12,
                    "location": {"uri": "file:///work/src/a.rs", "range": wire_range(0, 3, 8)}}]),
        );
    let h = harness(server, MemoryFileSystem::new());
    h.write("/work/src/a.rs", "fn parse() {}\n");
    let search = || {
        h.navigate(Query::WorkspaceSymbols {
            query: "parse".to_owned(),
        })
    };

    assert_eq!(search(), Navigation::Unavailable(Unavailable::Starting));
    assert_eq!(h.server.starts(), 0);

    let hover = h.navigate(Query::Hover {
        path: PathBuf::from("/work/src/a.rs"),
        position: at(1, 4),
    });
    assert_eq!(hover, Navigation::Hover("x".to_owned()));

    let Navigation::Symbols { symbols, .. } = search() else {
        panic!("expected symbols");
    };
    assert_eq!(symbols[0].name, "parse");
    assert_eq!(symbols[0].kind, "function");
    assert_eq!(symbols[0].location.start, at(1, 4));
    assert_eq!(h.server.starts(), 1);
}
