//! A committed edit, the language servers' account of it, and where that account
//! lands in the next request.

use std::path::Path;

use trogonai_harness_host::language_services::ScriptedLanguageServices;
use trogonai_harness_host::{
    Diagnostic, DiagnosticsReport, DiagnosticsView, FileChange, FileDiagnostics, Position, Severity, Unavailable,
};

use super::*;
use crate::language_diagnostics::LanguageSurface;

const SOURCE: &str = "/w/pkg/settings.txt";

/// Answers with the calls it was given, one per request, then a final answer,
/// keeping every request it saw.
struct ScriptedTurn {
    calls: Mutex<Vec<trogonai_harness_types::ToolCall>>,
    requests: Mutex<Vec<ProviderRequest>>,
}

impl ScriptedTurn {
    fn new(calls: Vec<trogonai_harness_types::ToolCall>) -> Self {
        Self {
            calls: Mutex::new(calls),
            requests: Mutex::default(),
        }
    }
}

#[async_trait]
impl StreamProvider for ScriptedTurn {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().unwrap().push(request);
        let mut calls = self.calls.lock().unwrap();
        let completion = if calls.is_empty() {
            answering(Some("Done."), FinishReason::Stop)
        } else {
            ProviderCompletion {
                tool_calls: vec![calls.remove(0)],
                ..answering(None, FinishReason::ToolCalls)
            }
        };
        let mut events = Vec::new();
        if let Some(content) = &completion.content {
            events.push(Ok(StreamEvent::Content(content.clone())));
        }
        events.push(Ok(StreamEvent::Finished(Box::new(completion))));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn error(message: &str, line: u32) -> Diagnostic {
    Diagnostic {
        severity: Severity::Error,
        start: Position { line, column: 1 },
        end: Position { line, column: 4 },
        code: Some("E1".to_owned()),
        source: Some("fake".to_owned()),
        message: message.to_owned(),
    }
}

fn report(listed: Vec<Diagnostic>, persisting: usize, resolved: usize) -> DiagnosticsReport {
    DiagnosticsReport {
        files: vec![FileDiagnostics {
            path: PathBuf::from(SOURCE),
            server: "fake".to_owned(),
            listed,
            persisting,
            resolved,
            without_baseline: false,
        }],
        unavailable: Vec::new(),
    }
}

fn edit(id: &str, old: &str, new: &str) -> trogonai_harness_types::ToolCall {
    call(
        id,
        "edit_file",
        serde_json::json!({"path": "pkg/settings.txt", "old_string": old, "new_string": new}),
    )
}

fn create(id: &str) -> trogonai_harness_types::ToolCall {
    call(
        id,
        "write_file",
        serde_json::json!({"path": "pkg/new.txt", "content": "fresh\n"}),
    )
}

fn read(id: &str) -> trogonai_harness_types::ToolCall {
    call(id, "read_file", serde_json::json!({"path": "pkg/settings.txt"}))
}

/// Runs a turn making `calls` against a workspace holding [`SOURCE`], with
/// `services` as its language servers, and returns every provider request.
fn run(services: &ScriptedLanguageServices, calls: Vec<trogonai_harness_types::ToolCall>) -> Vec<ProviderRequest> {
    let mut rig = Rig::new();
    rig.scope = Scope::interactive("/w");
    let config = a_config();
    let mut job = a_named_job();
    job.prompt = "Change the setting.".into();
    let files = MemoryFileSystem::new().with_file(SOURCE, "enabled=false\n");
    rig.registry = crate::turn_execution::tests::registry_with_file_tools(&files, "/w");
    let provider = Arc::new(ScriptedTurn::new(calls));
    let surface = LanguageSurface {
        services,
        session: trogonai_harness_types::SessionId::new("file-task-session").unwrap(),
        deadline: std::time::Duration::from_secs(1),
        workspace_root: Some(WorkspaceRoot::new("/w").unwrap()),
    };
    let rules = PermissionRuleSet::new(vec![PermissionRule::new("*", "*", PermissionAction::Allow)]);
    run_file_task_with_policy(
        &rig,
        &config,
        &job,
        &files,
        Scenario::Allowed,
        provider.clone(),
        FileTaskPolicy {
            host: memory_host(files.clone()),
            directories: Arc::new(files.clone()),
            rules,
            grants: SessionGrants::new(),
        },
        Some(&surface),
    );
    provider.requests.lock().unwrap().clone()
}

fn system_texts(messages: &[Message]) -> Vec<&str> {
    messages
        .iter()
        .filter_map(|message| match message {
            Message::System { content } if content.starts_with("Language server") => Some(content.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_edit_that_breaks_the_build_reports_the_new_error_after_the_step() {
    let services = ScriptedLanguageServices::new().answering(report(vec![error("bad thing", 1)], 0, 0));

    let requests = run(&services, vec![edit("edit", "false", "BAD")]);

    let after_edit = &requests[1].messages;
    let reported = system_texts(after_edit);
    assert_eq!(reported.len(), 1, "{after_edit:?}");
    assert!(
        reported[0].contains("pkg/settings.txt (fake): 1 new diagnostic"),
        "{}",
        reported[0]
    );
    assert!(reported[0].contains("error[E1] 1:1 bad thing"), "{}", reported[0]);
    assert_eq!(
        services.requests(),
        vec![(vec![PathBuf::from(SOURCE)], DiagnosticsView::Changes)]
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn diagnostics_follow_every_tool_result_of_the_step() {
    let services = ScriptedLanguageServices::new().answering(report(vec![error("bad thing", 1)], 0, 0));

    let requests = run(&services, vec![edit("edit", "false", "BAD")]);

    let after_edit = &requests[1].messages;
    let diagnostics = after_edit
        .iter()
        .position(|message| matches!(message, Message::System { content } if content.starts_with("Language server")))
        .expect("diagnostics were appended");
    let last_result = after_edit
        .iter()
        .rposition(|message| matches!(message, Message::ToolResult { .. }))
        .expect("the edit's result");
    assert!(diagnostics > last_result, "{after_edit:?}");
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_fix_reports_the_error_as_resolved() {
    let services = ScriptedLanguageServices::new()
        .answering(report(vec![error("bad thing", 1)], 0, 0))
        .answering(report(Vec::new(), 0, 1));

    let requests = run(
        &services,
        vec![edit("break", "false", "BAD"), edit("fix", "BAD", "true")],
    );

    let reported = system_texts(&requests[2].messages);
    assert_eq!(reported.len(), 2);
    assert!(reported[1].contains("1 resolved"), "{}", reported[1]);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_step_without_writes_asks_nothing_and_appends_nothing() {
    let services = ScriptedLanguageServices::new();

    let requests = run(&services, vec![read("read")]);

    assert!(services.requests().is_empty());
    assert!(services.changes().is_empty());
    assert!(system_texts(&requests[1].messages).is_empty());
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn nothing_new_appends_nothing() {
    let services = ScriptedLanguageServices::new().answering(report(Vec::new(), 2, 0));

    let requests = run(&services, vec![edit("edit", "false", "true")]);

    assert_eq!(services.requests().len(), 1);
    assert!(system_texts(&requests[1].messages).is_empty());
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_file_nobody_answered_for_is_named() {
    let services = ScriptedLanguageServices::new().answering(DiagnosticsReport {
        files: Vec::new(),
        unavailable: vec![(PathBuf::from(SOURCE), Unavailable::Starting)],
    });

    let requests = run(&services, vec![edit("edit", "false", "true")]);

    let reported = system_texts(&requests[1].messages);
    assert!(
        reported[0].ends_with("pkg/settings.txt: language server still starting"),
        "{}",
        reported[0]
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_created_file_is_reported_as_created_and_a_modified_one_with_its_previous_text() {
    let services = ScriptedLanguageServices::new();

    let _ = run(&services, vec![create("create"), edit("edit", "false", "true")]);

    assert_eq!(
        services.changes(),
        vec![
            FileChange::Created {
                path: PathBuf::from("/w/pkg/new.txt")
            },
            FileChange::Modified {
                path: PathBuf::from(SOURCE),
                previous: "enabled=false\n".to_owned()
            },
        ]
    );
    assert!(Path::new(SOURCE).is_absolute());
}
