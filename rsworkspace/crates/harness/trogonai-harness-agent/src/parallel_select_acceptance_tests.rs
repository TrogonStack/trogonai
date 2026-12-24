//! Several `mcp_select_tool` calls in one step all select their tool.

use super::empty_turn_tests::{RegisteredExecutor, Scripted, stopped};
use super::*;
use crate::step_dispatch::SerialCallSurfaces;
use crate::tool_preparation::{NoClassification, PreparationConfig};
use std::path::{Path, PathBuf};
use trogonai_harness_contracts::{ToolContext, permission::PermissionMode};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_mcp::runtime::{
    Access, DynamicToolCatalog, RuntimeError, SchemaPayload, SearchResult, ToolSchemaResult,
};
use trogonai_harness_permissions::{command_effect::TargetOs, mutation::FileTargetPreparer, target::WorkspaceTargets};
use trogonai_harness_tooling::{
    call_target::{CallJudgement, NoDynamicTools},
    run_command::CommandHost,
};
use trogonai_harness_tools::mcp_meta::McpSelectToolTool;
use trogonai_harness_workspace::{PathResolver, WorkspaceRoot};

/// The tools the model selects, in the order it asks for them.
const SELECTED: [&str; 3] = ["mcp__docs__search", "mcp__docs__get", "mcp__docs__list"];

/// A catalogue that selects any tool it is asked for.
struct SelectsAnything;

#[async_trait(?Send)]
impl DynamicToolCatalog for SelectsAnything {
    async fn search(
        &self,
        _query: &str,
        _limit: usize,
        _access: Access<'_>,
        _cancel: Option<&CancelToken>,
    ) -> Result<SearchResult, RuntimeError> {
        panic!("the turn only selects")
    }

    async fn schema_for(
        &self,
        name: &str,
        _access: Access<'_>,
        _cancel: Option<&CancelToken>,
    ) -> Result<Option<ToolSchemaResult>, RuntimeError> {
        let schema = serde_json::json!({
            "name": name,
            "description": format!("the {name} tool"),
            "inputSchema": {"type": "object"},
        });
        Ok(Some(ToolSchemaResult::Selected(SchemaPayload {
            model_output: schema.to_string(),
            notice: None,
            binding: None,
        })))
    }
}

/// The model selecting every tool in `names` in one step, in that order.
fn select_each(names: &[&str]) -> StreamEvent {
    StreamEvent::Finished(Box::new(ProviderCompletion {
        tool_calls: names
            .iter()
            .map(|name| {
                trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new(format!("select-{name}")).unwrap(),
                    ToolName::new("mcp_select_tool").unwrap(),
                    serde_json::json!({ "name": name }).to_string(),
                )
            })
            .collect(),
        ..answering(None, FinishReason::ToolCalls)
    }))
}

#[test]
fn every_tool_selected_in_one_step_is_offered_on_the_next() {
    let mut rig = Rig::new();
    rig.scope = Scope::interactive("/w");
    let catalog: Arc<dyn DynamicToolCatalog> = Arc::new(SelectsAnything);
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "Registry stores Arc tools on the single-threaded turn loop"
    )]
    let select = Arc::new(McpSelectToolTool::new().selecting(catalog));
    rig.registry = trogonai_harness_tooling::Registry::new()
        .with(select)
        .expect("a registry of one");
    let mut job = a_named_job();
    job.permission.mode = PermissionMode::Yolo;
    let config = a_config();
    let files = MemoryFileSystem::new();
    let context = ToolContext {
        cancel: config.cancel.clone(),
        trace_parent: None,
        host: memory_host(files.clone()),
        session_id: trogonai_harness_types::SessionId::new("parallel-select").unwrap(),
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
    let executor = RegisteredExecutor(crate::tool_runtime::ToolMachine {
        dispatcher: &dispatcher,
        context: &context,
        clock: &rig.clock,
        dynamic_tools: None,
        admission: None,
        directory: None,
        approver: None,
        mutations: None,
        journal: None,
        script_replay: None,
        turn_source: trogonai_harness_types::TurnSource::Process,
        subagent: None,
    });
    let provider = Scripted::new(vec![vec![select_each(&SELECTED)], vec![stopped(Some("done"))]]);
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

    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let results: Vec<&str> = requests[1]
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), SELECTED.len(), "{results:?}");
    assert!(
        results.iter().all(|content| !content.contains("side-effect")),
        "every selection succeeds: {results:?}"
    );
    let offered: Vec<&str> = requests[1]
        .selected_dynamic
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(
        offered, SELECTED,
        "every selected tool is offered, in the order the model asked for them"
    );
}
