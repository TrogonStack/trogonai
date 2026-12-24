//! A code-mode program that keeps making the same invalid call is held to the
//! same repeat limit as the model's own calls.

use super::empty_turn_tests::{RegisteredExecutor, Scripted, stopped};
use super::*;
use crate::step_dispatch::SerialCallSurfaces;
use crate::tool_preparation::{NoClassification, PreparationConfig};
use std::path::{Path, PathBuf};
use trogonai_harness_contracts::{ToolContext, permission::PermissionMode};
use trogonai_harness_host::ToolRequest;
use trogonai_harness_host::memory::{MemoryFileSystem, ScriptedAction, ScriptedSandbox, memory_host};
use trogonai_harness_mcp::call_result::CallResult;
use trogonai_harness_mcp::runtime::{Access, DynamicToolAdmission, DynamicToolCaller, RuntimeError, ValidationResult};
use trogonai_harness_permissions::{command_effect::TargetOs, mutation::FileTargetPreparer, target::WorkspaceTargets};
use trogonai_harness_tooling::{
    call_target::{CallJudgement, NoDynamicTools},
    run_command::CommandHost,
};
use trogonai_harness_tools::mcp_run_script::McpRunScriptTool;
use trogonai_harness_workspace::{PathResolver, WorkspaceRoot};

/// An MCP runtime whose one tool refuses every set of arguments it is sent.
struct RefusesEveryArgument;

#[async_trait(?Send)]
impl DynamicToolAdmission for RefusesEveryArgument {
    async fn has(&self, _name: &str, _access: Access<'_>) -> bool {
        true
    }

    async fn validate(
        &self,
        _name: &str,
        _arguments_json: &str,
        _access: Access<'_>,
    ) -> Result<ValidationResult, RuntimeError> {
        Ok(ValidationResult::Invalid("id is required".to_owned()))
    }
}

#[async_trait(?Send)]
impl DynamicToolCaller for RefusesEveryArgument {
    async fn call(&self, _name: &str, _arguments_json: &str) -> Result<Option<CallResult>, RuntimeError> {
        panic!("a call its tool refused is never run")
    }
}

/// The model asking for a program to run, under its own call id.
fn run_script(id: &str) -> StreamEvent {
    StreamEvent::Finished(Box::new(ProviderCompletion {
        tool_calls: vec![trogonai_harness_types::ToolCall::local(
            trogonai_harness_types::ToolCallId::new(id).unwrap(),
            ToolName::new("mcp_run_script").unwrap(),
            r#"{"code":"return await mcp.call('mcp__docs__get', {name: 'a'})"}"#.into(),
        )],
        ..answering(None, FinishReason::ToolCalls)
    }))
}

#[test]
fn a_script_that_repeats_the_same_invalid_call_after_being_told_ends_the_turn() {
    let mut rig = Rig::new();
    rig.scope = Scope::interactive("/w");
    rig.registry = trogonai_harness_tooling::Registry::new()
        .with(Arc::new(McpRunScriptTool::new()))
        .expect("a registry of one");
    let mut job = a_named_job();
    job.permission.mode = PermissionMode::Yolo;
    let config = a_config();
    let files = MemoryFileSystem::new();
    // Every run of the program makes the same call with the same arguments.
    let sandbox = ScriptedSandbox::new(vec![
        ScriptedAction::Call(ToolRequest::new("mcp__docs__get", r#"{"name":"a"}"#)),
        ScriptedAction::ReturnAnswers,
    ]);
    let context = ToolContext {
        cancel: config.cancel.clone(),
        trace_parent: None,
        host: memory_host(files.clone()).with_script_sandbox(Arc::new(sandbox)),
        session_id: trogonai_harness_types::SessionId::new("script-repeat").unwrap(),
        call_id: trogonai_harness_types::ToolCallId::new("initial").unwrap(),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    };
    let resolver = PathResolver::new(Arc::new(files.clone()));
    let targets = WorkspaceTargets::new(PathResolver::new(Arc::new(files.clone())));
    let root = WorkspaceRoot::new("/w").unwrap();
    let command = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::Linux,
        login_shell: Some(Path::new("/bin/sh")),
    };
    let judgement = CallJudgement {
        registry: &rig.registry,
        targets: &targets,
        context: &context,
        command: &command,
        dynamic: &NoDynamicTools,
    };
    let mutations = FileTargetPreparer::new(Arc::new(files));
    let preparation = PreparationConfig {
        judgement: &judgement,
        mutations: &mutations,
        advertised_dynamic: &[],
        cancel: &config.cancel,
        classifiers: &NoClassification,
    };
    let dispatcher =
        trogonai_harness_tooling::Dispatcher::new(rig.registry.clone(), Arc::new(trogonai_harness_contracts::AllowAll));
    let runtime: Arc<dyn DynamicToolCaller> = Arc::new(RefusesEveryArgument);
    let executor = RegisteredExecutor(crate::tool_runtime::ToolMachine {
        dispatcher: &dispatcher,
        context: &context,
        clock: &rig.clock,
        dynamic_tools: Some(&runtime),
        admission: Some(&RefusesEveryArgument),
        directory: None,
        approver: None,
        mutations: None,
        journal: None,
        script_replay: None,
        turn_source: trogonai_harness_types::TurnSource::Process,
        subagent: None,
    });
    let provider = Scripted::new(vec![
        vec![run_script("first-script")],
        vec![run_script("second-script")],
        vec![stopped(Some("never asked for"))],
    ]);
    crate::step_dispatch::tests::with_permissive_tools(&config.cancel, |baseline| {
        let tools = ToolDispatchSeams {
            preparation: &preparation,
            executor: &executor,
            surfaces: SerialCallSurfaces { ..baseline.surfaces },
            ..*baseline
        };
        rig.run_with_tools(
            &config,
            &job,
            &Serving(provider.clone()),
            &VerifiedAttachments::none(),
            Some(&tools),
        )
        .unwrap();
    });

    // The first program's refusal is one the model had not been told about;
    // the second program making it again ends the turn before a third request.
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    let requests = provider.requests.lock().unwrap();
    assert!(requests[1].messages.iter().any(|message| matches!(
        message, Message::ToolResult { content, .. } if content.contains("mcp__docs__get refused")
    )));
    assert!(
        rig.heard
            .said()
            .iter()
            .any(|notice| notice == crate::failure_diagnostic::REPEATED_SCRIPT_REFUSAL_NOTICE),
        "{:?}",
        rig.heard.said()
    );
    assert!(rig.traced().contains("terminal_validation_retry"), "{}", rig.traced());
}
