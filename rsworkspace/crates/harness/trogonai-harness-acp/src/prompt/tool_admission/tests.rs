use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::permission::AllowAll;
use trogonai_harness_contracts::{
    PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::{FixedClock, MemoryFileSystem, memory_host};
use trogonai_harness_tooling::dispatch::Dispatcher;
use trogonai_harness_tooling::{Mode, ReadOnlyTools, Registry};
use trogonai_harness_types::{SessionId, ToolCallId, ToolName};

use super::*;

struct Registered(ToolSpec);

#[async_trait(?Send)]
impl Tool for Registered {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }
}

fn registered(name: &str) -> Arc<dyn Tool> {
    Arc::new(Registered(ToolSpec {
        name: ToolName::new(name).expect("a usable tool name"),
        description: String::new(),
        input_schema: serde_json::json!({}),
        permission_target: PermissionTarget::ToolName,
        risk: ToolRisk::ReadOnly,
        permission_category: None,
    }))
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    registry.register(registered("read_file")).expect("distinct tool names");
    registry
        .register(registered("write_file"))
        .expect("distinct tool names");
    registry
}

struct Session {
    dispatcher: Dispatcher,
    context: ToolContext,
    clock: FixedClock,
    modes: Modes,
}

impl Session {
    fn new(modes: Modes) -> Self {
        Self {
            dispatcher: Dispatcher::new(registry(), Arc::new(AllowAll)),
            context: ToolContext {
                cancel: trogonai_harness_host::cancel::CancelToken::new(),
                trace_parent: None,
                host: memory_host(MemoryFileSystem::new()),
                session_id: SessionId::new("s1").expect("a usable session id"),
                call_id: ToolCallId::new("c1").expect("a usable call id"),
                mode: PermissionMode::Yolo,
                workspace_roots: vec![PathBuf::from("/w")],
                home: None,
                tool_result_store: None,
            },
            clock: FixedClock::new(),
            modes,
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
            turn_source: trogonai_harness_types::TurnSource::Process,
            subagent: None,
        }
    }
}

fn a_call(name: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("a usable call id"),
        ToolName::new(name).expect("a usable tool name"),
        "{}".to_owned(),
    )
}

fn read_only_modes() -> Modes {
    let id = ModeId::new("inspect").expect("a usable mode id");
    Modes::new(
        id.clone(),
        ReadOnlyTools::only([ToolName::new("read_file").expect("a usable tool name")]),
        [Mode::new(id, "Inspect").confirming(PermissionMode::Ask).reading_only()],
    )
}

#[test]
fn a_mode_that_admits_the_tool_falls_through_to_the_shared_dispatch_answer() {
    let mode = ModeId::new("inspect").expect("a usable mode id");
    let session = Session::new(read_only_modes());
    let machine = session.machine();
    let admission = AcpToolAdmission::new(&machine, &session.modes, &mode, &[]);

    let validation = futures_executor::block_on(admission.validate(&a_call("read_file")))
        .expect("a turn's own host always has an answer");

    assert_eq!(
        validation,
        ToolCallValidation::Valid,
        "read_file is a mode-admitted, registered tool, so the mode gate must \
             step aside and let the shared dispatch answer stand"
    );
}

#[test]
fn a_call_naming_a_tool_nothing_registered_is_not_reported_by_the_mode_gate() {
    let mode = ModeId::new("inspect").expect("a usable mode id");
    let session = Session::new(read_only_modes());
    let machine = session.machine();
    let admission = AcpToolAdmission::new(&machine, &session.modes, &mode, &[]);

    let validation = futures_executor::block_on(admission.validate(&a_call("no_such_tool")))
        .expect("a turn's own host always has an answer");

    assert_eq!(
        validation,
        ToolCallValidation::NotRegistered,
        "a name no tool answers to is not this mode's to refuse; dispatch \
             reports it as unregistered, the same as an unrestricted mode would"
    );
}

#[test]
fn a_mode_that_blocks_the_tool_refuses_before_dispatch_ever_sees_the_call() {
    let mode = ModeId::new("inspect").expect("a usable mode id");
    let session = Session::new(read_only_modes());
    let machine = session.machine();
    let admission = AcpToolAdmission::new(&machine, &session.modes, &mode, &[]);

    let validation = futures_executor::block_on(admission.validate(&a_call("write_file")))
        .expect("a turn's own host always has an answer");

    let ToolCallValidation::Failure(body) = validation else {
        panic!("a read-only mode must refuse a mutating tool");
    };
    assert_eq!(
        body,
        ExecutionFailure::blocked_before_use(
            ToolName::new("write_file").expect("a usable tool name"),
            trogonai_harness_tooling::DEFAULT_DENIAL_MESSAGE,
        )
        .to_json(),
        "the wire body must match what toolPolicyDeniedJson writes: a \
             tool_execution_failed envelope carrying the mode's own denial \
             message and the shared retry suggestion"
    );
}

#[test]
fn a_name_nothing_is_registered_under_is_not_reported_unavailable() {
    let mode = ModeId::new("inspect").expect("a usable mode id");
    let session = Session::new(read_only_modes());
    let machine = session.machine();
    let admission = AcpToolAdmission::new(&machine, &session.modes, &mode, &[]);

    let unavailable = futures_executor::block_on(admission.unavailable(&a_call("no_such_tool")))
        .expect("a turn's own host always has an answer");

    assert_eq!(unavailable, None);
}

#[test]
fn a_registered_and_available_tool_is_not_reported_unavailable() {
    let mode = ModeId::new("inspect").expect("a usable mode id");
    let session = Session::new(read_only_modes());
    let machine = session.machine();
    let admission = AcpToolAdmission::new(&machine, &session.modes, &mode, &[]);

    let unavailable = futures_executor::block_on(admission.unavailable(&a_call("read_file")))
        .expect("a turn's own host always has an answer");

    assert_eq!(unavailable, None);
}
