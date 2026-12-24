use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::{
    AllowAll, PermissionMode, PermissionTarget, Tool, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_types::{SessionId, ToolCallId};
use trogonai_harness_workspace::RecordedChange;

use crate::registry::Registry;

use super::*;

/// A stand-in for the three entry tools, doing what they do and no more.
///
/// This is that seam: it moves the entry around for real, so a test can ask both what the
/// tracker holds and what is left on disk.
struct Mutator {
    spec: ToolSpec,
    performs: TrackedTool,
    refuses: bool,
}

impl Mutator {
    fn new(performs: TrackedTool, refuses: bool) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::new(performs.name()).expect("a static tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::default(),
                risk: ToolRisk::Irreversible,
                permission_category: None,
            },
            performs,
            refuses,
        }
    }
}

#[async_trait(?Send)]
impl Tool for Mutator {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        if self.refuses {
            return Err(ToolError::Failed("the tool refused".to_owned()));
        }
        let named = |field: &str| {
            arguments[field]
                .as_str()
                .map(at)
                .ok_or_else(|| ToolError::InvalidArguments(format!("{field} is required")))
        };
        let files = context.host.files();
        let failed = |_| ToolError::Failed("the host refused".to_owned());
        match self.performs {
            TrackedTool::Delete => files.remove(&named("path")?).await.map_err(failed)?,
            TrackedTool::Rename => files
                .rename(&named("old_path")?, &named("new_path")?)
                .await
                .map_err(failed)?,
            TrackedTool::Copy => {
                let bytes = files.read(&named("source")?).await.map_err(failed)?;
                files.write(&named("destination")?, &bytes).await.map_err(failed)?;
            }
        }
        Ok(ToolOutcome::text("done"))
    }
}

fn at(name: &str) -> PathBuf {
    PathBuf::from("/w").join(name)
}

fn seeded() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/delete.txt", "delete\n")
        .with_file("/w/old.txt", "old\n")
        .with_file("/w/taken.txt", "taken\n")
        .with_file("/w/source.txt", "source\n")
}

fn context(files: MemoryFileSystem) -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(files),
        session_id: SessionId::new("s1").expect("a static session id"),
        call_id: ToolCallId::new("c1").expect("a static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn dispatcher(refuses: bool) -> Dispatcher {
    let mut registry = Registry::new();
    for tool in TrackedTool::ALL {
        registry
            .register(Arc::new(Mutator::new(tool, refuses)))
            .expect("the three tools are named differently");
    }
    registry
        .register(Arc::new(Mutator {
            spec: ToolSpec {
                name: ToolName::new("touch_nothing").expect("a static tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::default(),
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
            performs: TrackedTool::Delete,
            refuses: true,
        }))
        .expect("a fourth name");
    Dispatcher::new(registry, Arc::new(AllowAll))
}

fn call(name: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        ToolName::new(name).expect("a static tool name"),
        arguments.to_string(),
    )
}

struct Session {
    dispatcher: Dispatcher,
    tracker: ChangeTracker,
    files: MemoryFileSystem,
}

impl Session {
    fn new(refuses: bool) -> Self {
        Self {
            dispatcher: dispatcher(refuses),
            tracker: ChangeTracker::new(),
            files: seeded(),
        }
    }

    fn run(&mut self, name: &str, arguments: serde_json::Value) -> DispatchOutcome {
        let context = context(self.files.clone());
        let mut tracked = TrackedMutations::new(&self.dispatcher, &mut self.tracker);
        block_on(tracked.dispatch(&call(name, arguments), &context))
    }

    fn recorded(&self) -> &[RecordedChange] {
        self.tracker.changes()
    }

    fn entry(&self, path: &str) -> MovedEntry {
        block_on(MovedEntry::capture(&self.files, &at(path)))
    }

    fn holds(&self, path: &str) -> bool {
        block_on(self.files.exists(&at(path)))
    }
}

#[test]
fn a_delete_is_recorded_with_what_the_file_held() {
    let mut session = Session::new(false);
    let outcome = session.run("delete_file", serde_json::json!({"path": "delete.txt"}));

    assert!(outcome.is_success());
    assert!(!session.holds("delete.txt"));
    assert_eq!(
        session.recorded()[0].change(),
        &FileChange::Deleted {
            path: at("delete.txt"),
            previous: Preimage::Contents(b"delete\n".to_vec()),
        }
    );
}

#[test]
fn a_refused_call_leaves_nothing_on_the_stack() {
    let mut session = Session::new(true);
    let outcome = session.run("delete_file", serde_json::json!({"path": "delete.txt"}));

    assert!(!outcome.is_success());
    assert!(session.holds("delete.txt"));
    assert!(session.recorded().is_empty());
}

#[test]
fn a_rename_records_both_names_and_what_the_new_one_held() {
    let mut session = Session::new(false);
    session.run(
        "rename_file",
        serde_json::json!({"old_path": "old.txt", "new_path": "taken.txt"}),
    );

    assert_eq!(
        session.recorded()[0].change(),
        &FileChange::Renamed {
            from: at("old.txt"),
            to: at("taken.txt"),
            moved: session.entry("taken.txt"),
            overwritten: Preimage::Contents(b"taken\n".to_vec()),
        }
    );
}

#[test]
fn a_rename_onto_a_free_name_records_that_nothing_was_there() {
    let mut session = Session::new(false);
    session.run(
        "rename_file",
        serde_json::json!({"old_path": "old.txt", "new_path": "free.txt"}),
    );

    assert_eq!(
        session.recorded()[0].change(),
        &FileChange::Renamed {
            from: at("old.txt"),
            to: at("free.txt"),
            moved: session.entry("free.txt"),
            overwritten: Preimage::Absent,
        }
    );
}

#[test]
fn a_recorded_rename_is_taken_back() {
    let mut session = Session::new(false);
    session.run(
        "rename_file",
        serde_json::json!({"old_path": "old.txt", "new_path": "taken.txt"}),
    );

    block_on(session.tracker.undo_last(&session.files)).expect("a restore");

    assert_eq!(session.files.snapshot("/w/old.txt").as_deref(), Some("old\n"));
    assert_eq!(session.files.snapshot("/w/taken.txt").as_deref(), Some("taken\n"));
}

#[test]
fn a_copy_is_recorded_at_the_destination_it_wrote() {
    let mut session = Session::new(false);
    session.run(
        "copy_file",
        serde_json::json!({"source": "source.txt", "destination": "taken.txt"}),
    );

    assert_eq!(
        session.recorded()[0].change(),
        &FileChange::Written {
            path: at("taken.txt"),
            previous: Preimage::Contents(b"taken\n".to_vec()),
        }
    );
}

#[test]
fn a_tool_that_moves_no_entry_is_dispatched_and_not_recorded() {
    let mut session = Session::new(false);
    session.run("touch_nothing", serde_json::json!({"path": "delete.txt"}));

    assert!(session.recorded().is_empty());
}

#[test]
fn a_path_that_resolves_nowhere_is_left_to_the_tool_to_refuse() {
    let mut session = Session::new(false);
    let outcome = session.run("delete_file", serde_json::json!({"path": "../outside.txt"}));

    assert!(session.recorded().is_empty());
    assert!(!outcome.is_success());
}

#[test]
fn arguments_that_do_not_parse_are_left_to_the_tool_to_refuse() {
    let mut session = Session::new(false);
    session.run("delete_file", serde_json::json!({"paths": ["delete.txt"]}));

    assert!(session.recorded().is_empty());
}

#[test]
fn every_tracked_name_is_recognized_and_nothing_else_is() {
    for tool in TrackedTool::ALL {
        let name = ToolName::new(tool.name()).expect("a static tool name");
        assert_eq!(TrackedTool::of(&name), Some(tool));
    }
    let other = ToolName::new("write_file").expect("a static tool name");
    assert_eq!(TrackedTool::of(&other), None);
}
