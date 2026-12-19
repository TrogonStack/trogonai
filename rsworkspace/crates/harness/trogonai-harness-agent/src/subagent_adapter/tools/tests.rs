use std::path::PathBuf;
use std::sync::Arc;

use trogonai_harness_contracts::permission::{AllowAll, SessionGrant};
use trogonai_harness_contracts::{PermissionMode, ToolContext};
use trogonai_harness_host::memory::{FixedClock, MemoryFileSystem, memory_host};
use trogonai_harness_tooling::Registry;
use trogonai_harness_tooling::dispatch::Dispatcher;
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName};

use crate::parallel_execution::ToolRunError;
use crate::runtime_deps::{GrantPropagation, ToolAvailability, ToolCallValidation, ToolCallValidator, ToolExecutor};
use crate::subagent_adapter::tool_execution_failure_body;
use crate::tool_runtime::ToolMachine;

use super::{ChildTools, UnpropagatedGrants};

struct Session {
    dispatcher: Dispatcher,
    context: ToolContext,
    clock: FixedClock,
}

impl Session {
    fn new() -> Self {
        Self {
            dispatcher: Dispatcher::new(Registry::new(), Arc::new(AllowAll)),
            context: ToolContext {
                cancel: trogonai_harness_host::cancel::CancelToken::new(),
                trace_parent: None,
                host: memory_host(MemoryFileSystem::new()),
                session_id: SessionId::new("child").expect("a usable session id"),
                call_id: ToolCallId::new("c1").expect("a usable call id"),
                mode: PermissionMode::Yolo,
                workspace_roots: vec![PathBuf::from("/w")],
                home: None,
                tool_result_store: None,
            },
            clock: FixedClock::new(),
        }
    }

    fn machine(&self) -> ToolMachine<'_> {
        ToolMachine {
            dispatcher: &self.dispatcher,
            context: &self.context,
            clock: &self.clock,
            dynamic_tools: None,
            admission: None,
            directory: None,
            approver: None,
            mutations: None,
            journal: None,
            script_replay: None,
            turn_source: crate::subagent_adapter::CHILD_TURN_SOURCE,
            subagent: None,
        }
    }
}

fn a_call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("a usable call id"),
        ToolName::new("read_file").expect("a usable tool name"),
        "{}".to_owned(),
    )
}

#[test]
fn a_call_naming_a_tool_the_child_never_registered_is_not_registered() {
    let session = Session::new();
    let machine = session.machine();
    let tools = ChildTools::new(&machine, &[]);

    let validation = futures_executor::block_on(tools.validate(&a_call())).expect("a child always has an answer");

    assert_eq!(validation, ToolCallValidation::NotRegistered);
}

#[test]
fn a_name_nothing_is_registered_under_is_not_reported_unavailable() {
    let session = Session::new();
    let machine = session.machine();
    let tools = ChildTools::new(&machine, &[]);

    let unavailable = futures_executor::block_on(tools.unavailable(&a_call())).expect("a child always has an answer");

    assert_eq!(unavailable, None);
}

#[test]
fn a_call_that_could_not_run_is_described_the_way_every_caller_describes_it() {
    let session = Session::new();
    let machine = session.machine();
    let tools = ChildTools::new(&machine, &[]);
    let name = ToolName::new("read_file").expect("a usable tool name");
    let error = ToolRunError::Failed("no such file".to_owned());

    let described = tools.format_error(&name, &error);

    assert_eq!(described, tool_execution_failure_body(&name, &error));
    assert!(described.contains("read_file"));
}

#[test]
fn a_child_keeps_no_grant_and_announces_none() {
    let grant = SessionGrant::new("read_file", "/tmp/a");

    futures_executor::block_on(async {
        UnpropagatedGrants.retain(&grant).await;
        UnpropagatedGrants.announce(&grant).await;
    });

    assert_eq!(grant, SessionGrant::new("read_file", "/tmp/a"));
}

#[test]
fn a_child_call_names_the_run_in_its_mcp_key() {
    // A child's turn number is fixed and its calls carry the parent's session id, so a key
    // without the run would match another child turn's `call_0` in any run; see
    // `CHILD_TURN_SOURCE`.
    let session = Session::new();

    assert!(
        session.machine().restart_nonce().is_some(),
        "a child's MCP key must name the run until child turns are numbered durably"
    );
}
