use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use trogonai_harness_host::language_services::ScriptedLanguageServices;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};

use trogonai_harness_types::ToolActivityKind;

use super::*;

/// A tool that never returns, even once it is cancelled.
struct Deaf {
    spec: ToolSpec,
    dropped: Arc<AtomicBool>,
}

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait(?Send)]
impl Tool for Deaf {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let _held = DropFlag(Arc::clone(&self.dropped));
        std::future::pending().await
    }
}

/// A timer that fires only once the test opens it.
#[derive(Default)]
struct Gate {
    open: AtomicBool,
}

#[async_trait]
impl trogonai_harness_host::Timer for Gate {
    async fn sleep(&self, _duration: Duration) {
        std::future::poll_fn(|_| {
            if self.open.load(Ordering::SeqCst) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}

#[test]
fn an_mcp_call_that_ignores_cancellation_is_abandoned_at_the_cancel_deadline() {
    let dropped = Arc::new(AtomicBool::new(false));
    let name = ToolName::new("deaf").expect("tool name");
    let registry = Registry::new()
        .with(Arc::new(Deaf {
            spec: ToolSpec {
                name: name.clone(),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: trogonai_harness_contracts::PermissionTarget::ToolName,
                risk: trogonai_harness_contracts::ToolRisk::ReadOnly,
                permission_category: None,
            },
            dropped: Arc::clone(&dropped),
        }))
        .expect("registered tool");
    let gate = Arc::new(Gate::default());
    let dispatcher = mcp_dispatcher(registry, Arc::new(trogonai_harness_contracts::AllowAll), gate.clone());
    let context = ToolContext {
        host: memory_host(MemoryFileSystem::new()),
        session_id: trogonai_harness_types::SessionId::new("deadline-session").expect("session"),
        call_id: ToolCallId::new("deadline-call").expect("call"),
        mode: PermissionMode::Ask,
        workspace_roots: Vec::new(),
        home: None,
        tool_result_store: None,
        cancel: CancelToken::new(),
        trace_parent: None,
    };
    let call = ToolCall::local(context.call_id.clone(), name, "{}".to_owned());
    let mut dispatch = Box::pin(dispatcher.dispatch(&call, &context));
    let mut task = Context::from_waker(Waker::noop());
    assert!(dispatch.as_mut().poll(&mut task).is_pending());

    context.cancel.cancel();
    assert!(
        dispatch.as_mut().poll(&mut task).is_pending(),
        "a started call is given the deadline to answer"
    );
    assert!(!dropped.load(Ordering::SeqCst));

    gate.open.store(true, Ordering::SeqCst);
    let Poll::Ready(result) = dispatch.as_mut().poll(&mut task) else {
        panic!("the call must be abandoned once the deadline passes");
    };
    assert_eq!(result.status, trogonai_harness_types::ToolStatus::Cancelled);
    assert!(
        result.content.contains("may already have taken effect"),
        "{}",
        result.content
    );
    assert!(dropped.load(Ordering::SeqCst), "the abandoned call is dropped");
}

pub(super) fn host_definition(
    name: &str,
    target: wit_tool::PermissionTarget,
    activity: wit_tool::ActivityKind,
) -> wit_tool::Definition {
    wit_tool::Definition {
        name: name.to_owned(),
        description: String::new(),
        input_schema_json: r#"{"type":"object"}"#.to_owned(),
        risk: wit_tool::Risk::Irreversible,
        approval_policy: wit_tool::ApprovalPolicy::Standard,
        permission_target: target,
        requires_approval: true,
        available: true,
        provider_executed: false,
        runs_in_parallel: false,
        execution_policy: None,
        advertised: false,
        guidance: None,
        presentation: wit_tool::Presentation {
            activity,
            action_label: "Working".to_owned(),
            completed_action_label: "Completed".to_owned(),
            label_arg_kind: wit_tool::LabelArgKind::None,
            label_arg_default: String::new(),
        },
        file_mutation: None,
    }
}

#[test]
fn only_workspace_command_tools_are_shown_as_commands() {
    let registry = registry(
        &[
            host_definition(
                "workspace_execute",
                wit_tool::PermissionTarget::CommandCwd,
                wit_tool::ActivityKind::Command,
            ),
            host_definition(
                "legacy",
                wit_tool::PermissionTarget::ToolName,
                wit_tool::ActivityKind::Command,
            ),
            host_definition(
                "nested",
                wit_tool::PermissionTarget::ToolName,
                wit_tool::ActivityKind::Subagent,
            ),
        ],
        &Rc::default(),
    )
    .expect("registry");
    let kind = |name: &str| registry.activity_kind(&ToolName::new(name).expect("tool"));

    assert_eq!(kind("workspace_execute"), ToolActivityKind::Command);
    assert_eq!(kind("legacy"), ToolActivityKind::Read);
    assert_eq!(kind("nested"), ToolActivityKind::Read);
}

#[test]
fn post_edit_diagnostics_only_visit_the_committed_workspace_path_before_cancellation() {
    let services = Arc::new(ScriptedLanguageServices::new());
    let language = trogonai_harness_acp::server::OpenedLanguage {
        services: services.clone(),
        deadline: Duration::from_secs(1),
    };
    let session = trogonai_harness_types::SessionId::new("terminal").unwrap();
    let cancel = CancelToken::new();
    let check = |path: &str| {
        mutation_diagnostics(&language, &session, "/work", path, &cancel)
            .now_or_never()
            .expect("scripted response")
    };
    assert!(check("/work/file.rs").is_none());
    assert!(check("/outside/file.rs").is_none());
    cancel.cancel();
    assert!(check("/work/cancelled.rs").is_none());
    assert_eq!(
        services.requests(),
        vec![(
            vec![std::path::PathBuf::from("/work/file.rs")],
            DiagnosticsView::Changes
        )]
    );
}

#[test]
fn code_mode_is_reachable_from_lsp_without_an_mcp_broker() {
    let mut registry = Registry::new();
    registry
        .register(Arc::new(trogonai_harness_tools::lsp::LspTool::by_position(
            Arc::new(ScriptedLanguageServices::new()),
            Duration::from_secs(1),
        )))
        .expect("lsp tool");

    register_code_mode(&mut registry, false).expect("code mode registration");

    let script = registry
        .tools()
        .find(|tool| tool.spec().name.as_str() == trogonai_harness_types::script_tool::SCRIPT_TOOL_NAME)
        .expect("code mode tool");
    assert!(!script.spec().description.contains("MCP"));
    let code = script.spec().input_schema["properties"]["code"]["description"]
        .as_str()
        .expect("code description");
    assert!(code.contains("lsp.references(path, line, column)"));
    assert!(!code.contains("occurrence"));
}

#[test]
fn code_mode_stays_unavailable_without_a_callable_surface() {
    let mut registry = Registry::new();

    register_code_mode(&mut registry, false).expect("code mode registration");

    assert!(
        !registry
            .tools()
            .any(|tool| tool.spec().name.as_str() == trogonai_harness_types::script_tool::SCRIPT_TOOL_NAME)
    );
}
