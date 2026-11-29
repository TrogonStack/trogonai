use trogonai_harness_host::language_services::ScriptedLanguageServices;

use std::path::PathBuf;

use trogonai_harness_host::{Position, Severity, Unavailable};

use super::*;

fn diagnostic(message: &str, line: u32) -> Diagnostic {
    Diagnostic {
        severity: Severity::Error,
        start: Position { line, column: 5 },
        end: Position { line, column: 9 },
        code: Some("E0308".to_owned()),
        source: Some("rustc".to_owned()),
        message: message.to_owned(),
    }
}

fn file(listed: Vec<Diagnostic>, persisting: usize, resolved: usize) -> FileDiagnostics {
    FileDiagnostics {
        path: PathBuf::from("/work/src/lib.rs"),
        server: "rust".to_owned(),
        listed,
        persisting,
        resolved,
        without_baseline: false,
    }
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new(PathBuf::from("/work")).unwrap()
}

#[test]
fn a_new_error_is_listed_with_its_place_relative_to_the_workspace() {
    let report = DiagnosticsReport {
        files: vec![file(vec![diagnostic("mismatched types", 41)], 1, 2)],
        unavailable: Vec::new(),
    };
    let text = render_report(&report, Some(&root()), ReportStyle::AfterStep).unwrap();
    assert_eq!(
        text,
        "Language server diagnostics after this step:\n\
             src/lib.rs (rust): 1 new diagnostic, 1 persisting, 2 resolved\n\
             \x20 error[E0308] 41:5 mismatched types"
    );
}

#[test]
fn a_step_that_introduced_and_fixed_nothing_says_nothing() {
    let report = DiagnosticsReport {
        files: vec![file(Vec::new(), 3, 0)],
        unavailable: Vec::new(),
    };
    assert_eq!(render_report(&report, Some(&root()), ReportStyle::AfterStep), None);
    assert_eq!(
        render_report(&DiagnosticsReport::default(), None, ReportStyle::Current),
        None
    );
}

#[test]
fn a_file_nobody_answered_for_is_named_rather_than_left_out() {
    let report = DiagnosticsReport {
        files: Vec::new(),
        unavailable: vec![(PathBuf::from("/work/a.rs"), Unavailable::Starting)],
    };
    let text = render_report(&report, Some(&root()), ReportStyle::AfterStep).unwrap();
    assert!(text.ends_with("a.rs: language server still starting"), "{text}");
}

#[test]
fn more_diagnostics_than_the_caps_allow_are_counted_not_listed() {
    let many = (1..=25).map(|n| diagnostic("bad", n)).collect();
    let report = DiagnosticsReport {
        files: vec![file(many, 0, 0)],
        unavailable: Vec::new(),
    };
    let text = render_report(&report, Some(&root()), ReportStyle::AfterStep).unwrap();
    assert_eq!(text.matches("error[E0308]").count(), MAX_PER_FILE);
    assert!(text.ends_with("and 15 more not shown"), "{text}");
}

fn context(files: trogonai_harness_host::memory::MemoryFileSystem) -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: trogonai_harness_host::memory::memory_host(files),
        session_id: trogonai_harness_types::SessionId::new("s1").unwrap(),
        call_id: trogonai_harness_types::ToolCallId::new("c1").unwrap(),
        mode: trogonai_harness_contracts::PermissionMode::Auto,
        workspace_roots: vec![PathBuf::from("/work")],
        home: None,
        tool_result_store: None,
    }
}

fn call(
    tool: &LspTool,
    arguments: serde_json::Value,
    files: trogonai_harness_host::memory::MemoryFileSystem,
) -> Result<ToolOutcome, ToolError> {
    futures_executor::block_on(tool.call(arguments, &context(files)))
}

#[test]
fn asking_about_a_file_resyncs_it_and_reports_what_the_server_says_now() {
    let services = Arc::new(ScriptedLanguageServices::new().answering(DiagnosticsReport {
        files: vec![file(vec![diagnostic("mismatched types", 3)], 0, 0)],
        unavailable: Vec::new(),
    }));
    let tool = LspTool::new(services.clone(), Duration::from_secs(1));
    let files = trogonai_harness_host::memory::MemoryFileSystem::new().with_file("/work/src/lib.rs", "fn a() {}\n");

    let outcome = call(
        &tool,
        serde_json::json!({"operation": "diagnostics", "path": "src/lib.rs"}),
        files,
    )
    .unwrap();

    let text = format!("{outcome:?}");
    assert!(text.contains("src/lib.rs (rust): 1 diagnostic"), "{text}");
    assert!(text.contains("error[E0308] 3:5 mismatched types"), "{text}");
    assert_eq!(
        services.changes(),
        vec![FileChange::Modified {
            path: PathBuf::from("/work/src/lib.rs"),
            previous: "fn a() {}\n".to_owned()
        }]
    );
    assert_eq!(
        services.requests(),
        vec![(vec![PathBuf::from("/work/src/lib.rs")], DiagnosticsView::Current)]
    );
}

#[test]
fn an_unknown_operation_or_a_path_outside_the_workspace_is_refused_without_asking() {
    let services = Arc::new(ScriptedLanguageServices::new());
    let tool = LspTool::new(services.clone(), Duration::from_secs(1));
    let files = trogonai_harness_host::memory::MemoryFileSystem::new()
        .with_file("/work/a.rs", "x")
        .with_file("/elsewhere/b.rs", "x");

    assert!(matches!(
        call(
            &tool,
            serde_json::json!({"operation": "rename", "path": "a.rs"}),
            files.clone()
        ),
        Err(ToolError::InvalidArguments(_))
    ));
    assert!(
        call(
            &tool,
            serde_json::json!({"operation": "diagnostics", "path": "/elsewhere/b.rs"}),
            files
        )
        .is_err()
    );
    assert!(services.requests().is_empty());
}

#[test]
fn a_secret_in_a_message_is_masked() {
    let report = DiagnosticsReport {
        files: vec![file(
            vec![diagnostic(
                "unused value sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789",
                1,
            )],
            0,
            0,
        )],
        unavailable: Vec::new(),
    };
    let text = render_report(&report, None, ReportStyle::Current).unwrap();
    assert!(!text.contains("abcdefghijklmnopqrstuvwxyz0123456789"), "{text}");
}

mod navigation_tests;
