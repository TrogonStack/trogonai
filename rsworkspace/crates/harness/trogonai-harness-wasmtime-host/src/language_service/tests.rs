//! Unit tests.

use super::*;
use trogonai_harness_host_native::language_services::LspComponent;
use trogonai_harness_lsp::{LspConfig, ServerSpec};

fn counting_opener(opened: Arc<Mutex<Vec<Vec<PathBuf>>>>) -> LanguageOpenFn {
    Arc::new(move |roots: &[PathBuf]| {
        opened.lock().unwrap().push(roots.to_vec());
        None
    })
}

#[test]
fn without_an_opener_nothing_is_available_or_opened() {
    let runs = LanguageRuns::default();
    assert!(!runs.available());
    assert_eq!(runs.open(&["/work".to_owned()]), None);
}

#[test]
fn only_plain_absolute_roots_inside_the_admitted_workspace_reach_the_opener() {
    let opened = Arc::new(Mutex::new(Vec::new()));
    let runs = LanguageRuns::default();
    runs.install(counting_opener(Arc::clone(&opened)), PathBuf::from("/work"));
    assert!(runs.available());

    for refused in [
        vec![],
        vec!["work".to_owned()],
        vec!["/elsewhere".to_owned()],
        vec!["/work/../etc".to_owned()],
        vec!["/work".to_owned(), "/elsewhere".to_owned()],
    ] {
        assert_eq!(runs.open(&refused), None, "{refused:?}");
    }
    assert!(opened.lock().unwrap().is_empty(), "the opener was never asked");

    assert_eq!(runs.open(&["/work/crate".to_owned()]), None, "nothing configured");
    assert_eq!(*opened.lock().unwrap(), vec![vec![PathBuf::from("/work/crate")]]);
}

#[test]
fn host_answers_cross_into_the_guests_types_unchanged() {
    let report = report_out(DiagnosticsReport {
        files: Vec::new(),
        unavailable: vec![(PathBuf::from("/work/a.rs"), Unavailable::Starting)],
    });
    assert_eq!(report.unavailable[0].path, "/work/a.rs");
    assert!(matches!(report.unavailable[0].reason, wit::Unavailable::Starting));

    let query = query_in(wit::Query::References(wit::ReferencesQuery {
        path: "/work/a.rs".to_owned(),
        position: wit::Position { line: 3, column: 7 },
        include_declaration: true,
    }));
    assert_eq!(
        query,
        Query::References {
            path: PathBuf::from("/work/a.rs"),
            position: Position { line: 3, column: 7 },
            include_declaration: true,
        }
    );
}

/// The real `trogonai-lsp.wasm`, opened through the host's own session table
/// against the fixture server, with every call made through the futures
/// the host's async imports hold.
#[test]
#[ignore = "needs target/components/trogonai-lsp.wasm (mise run harness:component-lsp) and python3"]
fn a_session_opened_for_the_guest_answers_diagnostics_and_navigation() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let component = LspComponent::from_file(&manifest.join("../../../target/components/trogonai-lsp.wasm"))
        .expect("run mise run harness:component-lsp first");
    let root = std::env::temp_dir().join(format!("trogonai-lsp-embed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("Cargo.toml"), "[package]\n").unwrap();
    let root = std::fs::canonicalize(root).unwrap();
    let main = root.join("src/main.rs");
    let callee = root.join("src/parse.rs");
    std::fs::write(&main, "fn main() {\n    parse();\n}\n").unwrap();
    std::fs::write(&callee, "pub fn parse() {}\nBAD\n").unwrap();
    let fixture = manifest
        .join("tests/fixtures/lsp_fake_server.py")
        .to_string_lossy()
        .into_owned();
    let spec = ServerSpec {
        name: "fake".to_owned(),
        program: "python3".to_owned(),
        args: vec![fixture],
        env: Vec::new(),
        extensions: vec!["rs".to_owned()],
        root_markers: vec!["Cargo.toml".to_owned()],
        initialization_options: None,
        settings: None,
        min_severity: Severity::Error,
    };
    let opener: LanguageOpenFn = Arc::new(move |roots: &[PathBuf]| {
        let config = LspConfig::new(vec![spec.clone()], roots.to_vec());
        Some((component.open_session(config), Duration::from_secs(3)))
    });
    let runs = LanguageRuns::default();
    runs.install(opener, root.clone());

    let (rep, deadline) = runs
        .open(&[root.to_string_lossy().into_owned()])
        .expect("a session for the admitted workspace");
    assert_eq!(deadline, 3_000);
    let services = runs.get(rep).expect("the session is open");

    let report = futures_executor::block_on(services.diagnostics_owned(
        "r-session",
        vec![callee.clone()],
        DiagnosticsView::Current,
        Duration::from_secs(10),
    ));
    assert!(report.unavailable.is_empty(), "{report:?}");
    assert_eq!(report.files[0].listed[0].message, "bad thing");
    assert_eq!(report.files[0].listed[0].start.line, 2);

    let definition = futures_executor::block_on(services.navigate_owned(
        "r-session",
        &Query::Definition {
            path: main,
            position: Position { line: 2, column: 5 },
        },
        Duration::from_secs(10),
    ));
    assert_eq!(
        definition,
        Navigation::Locations {
            locations: vec![Location {
                path: callee,
                start: Position { line: 1, column: 8 },
                end: Position { line: 1, column: 13 },
            }],
            outside_workspace: 0,
        }
    );

    futures_executor::block_on(services.shutdown_owned());
    assert!(runs.close(rep).is_some());
    let _ = std::fs::remove_dir_all(&root);
}
