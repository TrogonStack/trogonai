//! Language services through the real `language-server` component.
//!
//! These need `target/components/trogonai-lsp.wasm`, which `mise run harness:component-lsp`
//! builds, and `python3` for the fixture server. They are ignored by default for
//! that reason; run them with `--ignored` after building it.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use futures_executor::block_on;
use serde_json::Value;
use trogonai_harness_host::{
    CancelToken, DiagnosticsRequest, DiagnosticsView, FileChange, LanguageServices, Location, Navigation,
    NavigationRequest, Position, Query, Severity, Unavailable,
};
use trogonai_harness_host_native::language_services::LspComponent;
use trogonai_harness_lsp::{LspConfig, ServerSpec};
use trogonai_harness_types::id::SessionId;

const NEEDS: &str = "needs target/components/trogonai-lsp.wasm; run mise run harness:component-lsp";

fn component() -> &'static LspComponent {
    static COMPONENT: OnceLock<LspComponent> = OnceLock::new();
    COMPONENT.get_or_init(|| {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/components/trogonai-lsp.wasm");
        LspComponent::from_file(&path).expect(NEEDS)
    })
}

struct Workspace {
    root: PathBuf,
    starts: PathBuf,
}

impl Workspace {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!("trogonai-lsp-component-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[package]\n").unwrap();
        let root = std::fs::canonicalize(root).unwrap();
        let starts = root.join("starts.log");
        Self { root, starts }
    }

    fn spec(&self, program: &str) -> ServerSpec {
        ServerSpec {
            name: "fake".to_owned(),
            program: program.to_owned(),
            args: vec![
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/lsp_fake_server.py")
                    .to_string_lossy()
                    .into_owned(),
                self.starts.to_string_lossy().into_owned(),
            ],
            env: Vec::new(),
            extensions: vec!["rs".to_owned()],
            root_markers: vec!["Cargo.toml".to_owned()],
            initialization_options: None,
            settings: Some(Value::Null),
            min_severity: Severity::Error,
        }
    }

    fn open(&self, spec: ServerSpec) -> Arc<dyn LanguageServices> {
        component().open(LspConfig::new(vec![spec], vec![self.root.clone()]))
    }

    fn file(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn starts(&self) -> usize {
        std::fs::read_to_string(&self.starts)
            .map(|text| text.lines().count())
            .unwrap_or(0)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn report(
    services: &dyn LanguageServices,
    path: &Path,
    view: DiagnosticsView,
    deadline: Duration,
) -> trogonai_harness_host::DiagnosticsReport {
    let session = SessionId::new("r-session").unwrap();
    let paths = [path.to_path_buf()];
    block_on(services.diagnostics(DiagnosticsRequest {
        session: &session,
        paths: &paths,
        view,
        deadline,
        cancel: &CancelToken::new(),
    }))
}

#[test]
#[ignore = "needs target/components/trogonai-lsp.wasm and python3"]
fn an_edit_that_introduces_an_error_is_reported_through_the_component() {
    let workspace = Workspace::new("edit");
    let services = workspace.open(workspace.spec("python3"));
    let file = workspace.file("src/lib.rs");
    std::fs::write(&file, "fn a() {}\nBAD\n").unwrap();

    block_on(services.changed(FileChange::Modified {
        path: file.clone(),
        previous: "fn a() {}\n".to_owned(),
    }));
    let report = report(
        services.as_ref(),
        &file,
        DiagnosticsView::Changes,
        Duration::from_secs(10),
    );

    assert!(report.unavailable.is_empty(), "{report:?}");
    let listed = &report.files[0].listed;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].message, "bad thing");
    assert_eq!(listed[0].start.line, 2);
    block_on(services.shutdown());
}

#[test]
#[ignore = "needs target/components/trogonai-lsp.wasm and python3"]
fn the_instance_outlives_a_single_request() {
    let workspace = Workspace::new("lives");
    let services = workspace.open(workspace.spec("python3"));
    let file = workspace.file("src/lib.rs");
    std::fs::write(&file, "ok\n").unwrap();

    let first = report(
        services.as_ref(),
        &file,
        DiagnosticsView::Current,
        Duration::from_secs(10),
    );
    std::fs::write(&file, "BAD\n").unwrap();
    let second = report(
        services.as_ref(),
        &file,
        DiagnosticsView::Current,
        Duration::from_secs(10),
    );

    assert!(first.files[0].listed.is_empty(), "{first:?}");
    assert_eq!(second.files[0].listed.len(), 1, "{second:?}");
    assert_eq!(workspace.starts(), 1, "one server served both requests");
    block_on(services.shutdown());
}

#[test]
#[ignore = "needs target/components/trogonai-lsp.wasm and python3"]
fn a_command_the_host_was_not_configured_with_is_never_started() {
    let workspace = Workspace::new("refused");
    // The guest is configured with a program the host's copy does not hold:
    // the host matches what the guest asks for against its own list.
    let mut config = LspConfig::new(vec![workspace.spec("python3")], vec![workspace.root.clone()]);
    config.servers[0].args.push("--extra".to_owned());
    let host_copy = workspace.spec("python3");
    let services = component().open_with_allowed(config, vec![host_copy]);
    let file = workspace.file("src/lib.rs");
    std::fs::write(&file, "BAD\n").unwrap();

    let report = report(
        services.as_ref(),
        &file,
        DiagnosticsView::Current,
        Duration::from_secs(5),
    );

    assert!(report.files.is_empty(), "{report:?}");
    assert!(matches!(
        report.unavailable[0].1,
        Unavailable::Starting | Unavailable::ServerFailed
    ));
    assert_eq!(workspace.starts(), 0, "nothing was started");
    block_on(services.shutdown());
}

#[test]
#[ignore = "needs target/components/trogonai-lsp.wasm and python3"]
fn shutdown_stops_the_server_and_later_requests_report_it_failed() {
    let workspace = Workspace::new("shutdown");
    let services = workspace.open(workspace.spec("python3"));
    let file = workspace.file("src/lib.rs");
    std::fs::write(&file, "ok\n").unwrap();
    let _ = report(
        services.as_ref(),
        &file,
        DiagnosticsView::Current,
        Duration::from_secs(10),
    );

    block_on(services.shutdown());

    let after = report(
        services.as_ref(),
        &file,
        DiagnosticsView::Current,
        Duration::from_secs(1),
    );
    assert_eq!(after.unavailable[0].1, Unavailable::ServerFailed);
}

#[test]
#[ignore = "needs target/components/trogonai-lsp.wasm"]
fn a_server_that_never_answers_reports_unavailable_without_holding_the_request() {
    let workspace = Workspace::new("silent");
    let mut silent = workspace.spec("sleep");
    silent.args = vec!["30".to_owned()];
    let services = workspace.open(silent);
    let file = workspace.file("src/lib.rs");
    std::fs::write(&file, "BAD\n").unwrap();

    let started = std::time::Instant::now();
    let report = report(
        services.as_ref(),
        &file,
        DiagnosticsView::Current,
        Duration::from_millis(500),
    );

    assert!(report.files.is_empty(), "{report:?}");
    assert!(matches!(
        report.unavailable[0].1,
        Unavailable::Starting | Unavailable::TimedOut
    ));
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    block_on(services.shutdown());
}

fn navigate(services: &dyn LanguageServices, query: Query) -> Navigation {
    navigate_with_deadline(services, query, Duration::from_secs(10))
}

fn navigate_with_deadline(services: &dyn LanguageServices, query: Query, deadline: Duration) -> Navigation {
    let session = SessionId::new("r-session").unwrap();
    block_on(services.navigate(NavigationRequest {
        session: &session,
        query: &query,
        deadline,
        cancel: &CancelToken::new(),
    }))
}

fn navigate_until(
    services: &dyn LanguageServices,
    query: impl Fn() -> Query,
    ready: impl Fn(&Navigation) -> bool,
) -> Navigation {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut last = None;
    while Instant::now() < deadline {
        let response = navigate_with_deadline(
            services,
            query(),
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(5)),
        );
        if ready(&response) {
            return response;
        }
        last = Some(response);
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("language server did not become ready: {last:?}");
}

#[test]
#[ignore = "needs target/components/trogonai-lsp.wasm and python3"]
fn definition_references_and_hover_cross_the_component() {
    let workspace = Workspace::new("navigate");
    let services = workspace.open(workspace.spec("python3"));
    let caller = workspace.file("src/main.rs");
    let callee = workspace.file("src/parse.rs");
    std::fs::write(&caller, "fn main() {\n    parse();\n}\n").unwrap();
    std::fs::write(&callee, "pub fn parse() {}\n").unwrap();
    let at = |line, column| Position { line, column };

    let definition = navigate(
        services.as_ref(),
        Query::Definition {
            path: caller.clone(),
            position: at(2, 5),
        },
    );
    assert_eq!(
        definition,
        Navigation::Locations {
            locations: vec![Location {
                path: callee.clone(),
                start: at(1, 8),
                end: at(1, 13),
            }],
            outside_workspace: 0,
        }
    );

    let references = navigate(
        services.as_ref(),
        Query::References {
            path: callee.clone(),
            position: at(1, 8),
            include_declaration: true,
        },
    );
    let Navigation::Locations { locations, .. } = references else {
        panic!("expected references, got {references:?}");
    };
    let places: Vec<_> = locations
        .iter()
        .map(|location| (location.path.clone(), location.start))
        .collect();
    assert_eq!(places, vec![(caller.clone(), at(2, 5)), (callee, at(1, 8))]);

    let hover = navigate(
        services.as_ref(),
        Query::Hover {
            path: caller,
            position: at(2, 6),
        },
    );
    assert_eq!(hover, Navigation::Hover("```fake\nfn parse\n```".to_owned()));
    assert_eq!(workspace.starts(), 1);
    block_on(services.shutdown());
}

#[test]
#[ignore = "needs target/components/trogonai-lsp.wasm and an installed rust-analyzer"]
fn rust_analyzer_navigation_crosses_the_component_in_a_disposable_workspace() {
    let version = Command::new("rust-analyzer").arg("--version").output().unwrap();
    assert!(version.status.success(), "rust-analyzer --version failed");

    let workspace = Workspace::new("rust-analyzer");
    std::fs::write(
        workspace.file("Cargo.toml"),
        "[package]\nname = \"navigation_fixture\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    let caller = workspace.file("src/main.rs");
    let callee = workspace.file("src/lib.rs");
    std::fs::write(&caller, "fn main() {\n    navigation_fixture::parse();\n}\n").unwrap();
    std::fs::write(&callee, "pub fn parse() {}\n").unwrap();

    let services = workspace.open(ServerSpec {
        name: "rust-analyzer".to_owned(),
        program: "rust-analyzer".to_owned(),
        args: Vec::new(),
        env: Vec::new(),
        extensions: vec!["rs".to_owned()],
        root_markers: vec!["Cargo.toml".to_owned()],
        initialization_options: None,
        settings: Some(Value::Null),
        min_severity: Severity::Error,
    });
    let at = |line, column| Position { line, column };
    let definition = navigate_until(
        services.as_ref(),
        || Query::Definition {
            path: caller.clone(),
            position: at(2, 25),
        },
        |response| matches!(response, Navigation::Locations { locations, .. } if !locations.is_empty()),
    );
    assert_eq!(
        definition,
        Navigation::Locations {
            locations: vec![Location {
                path: callee.clone(),
                start: at(1, 8),
                end: at(1, 13),
            }],
            outside_workspace: 0,
        }
    );

    let references = navigate_until(
        services.as_ref(),
        || Query::References {
            path: callee.clone(),
            position: at(1, 8),
            include_declaration: true,
        },
        |response| matches!(response, Navigation::Locations { locations, .. } if locations.len() >= 2),
    );
    let Navigation::Locations { locations, .. } = references else {
        panic!("expected rust-analyzer references, got {references:?}");
    };
    assert!(
        locations
            .iter()
            .any(|location| { location.path == caller && location.start == at(2, 25) })
    );
    assert!(
        locations
            .iter()
            .any(|location| { location.path == callee && location.start == at(1, 8) })
    );

    let hover = navigate_until(
        services.as_ref(),
        || Query::Hover {
            path: workspace.file("src/lib.rs"),
            position: at(1, 8),
        },
        |response| matches!(response, Navigation::Hover(text) if text.contains("parse")),
    );
    let Navigation::Hover(text) = hover else {
        panic!("expected rust-analyzer hover, got {hover:?}");
    };
    assert!(text.contains("parse"), "rust-analyzer hover omitted the symbol: {text}");
    block_on(services.shutdown());
}
