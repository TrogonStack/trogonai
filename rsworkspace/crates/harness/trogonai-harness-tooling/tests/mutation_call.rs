#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Reading a tool call as a change to a file.

use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::mutation::{MutationInput, TraversalScope};
use trogonai_harness_contracts::{
    FileMutationTool, PermissionTarget, RetainedMutation, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_text::{FileChangePreview, PreviewPath, PreviewRow, PreviewSummary};
use trogonai_harness_tooling::{
    FileMutationActionIdentity, MutationCallError, PreparedFileMutationCall, Registry, prepare_file_mutation_call,
};
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::WorkspaceRoot;

/// The two file mutation tools, as far as preparation can tell them apart.
struct Mutating {
    spec: ToolSpec,
    edits: bool,
}

impl Mutating {
    fn writing() -> Arc<dyn Tool> {
        Arc::new(Self {
            spec: spec("write_file"),
            edits: false,
        })
    }

    fn editing() -> Arc<dyn Tool> {
        Arc::new(Self {
            spec: spec("edit_file"),
            edits: true,
        })
    }
}

#[async_trait(?Send)]
impl Tool for Mutating {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        Some(self)
    }
}

impl FileMutationTool for Mutating {
    fn mutation_input(&self, arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        let text = |field: &str| {
            arguments
                .get(field)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| ToolError::InvalidArguments(format!("{} field \"{field}\" is required", self.spec.name)))
        };
        let path = text("path")?;
        if self.edits {
            return Ok(MutationInput::Edit {
                path,
                old_string: text("old_string")?,
                new_string: text("new_string")?,
            });
        }
        Ok(MutationInput::Write {
            path,
            content: text("content")?,
        })
    }
}

/// A tool that changes nothing a file mutation would recognise.
struct Reading {
    spec: ToolSpec,
}

impl Reading {
    fn reading_only() -> Arc<dyn Tool> {
        Arc::new(Self {
            spec: spec("read_file"),
        })
    }
}

#[async_trait(?Send)]
impl Tool for Reading {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }
}

fn spec(name: &str) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(name).expect("a static tool name"),
        description: String::new(),
        input_schema: serde_json::json!({}),
        risk: ToolRisk::Reversible,
        permission_target: PermissionTarget::PathCreateParent,
        permission_category: None,
    }
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    for tool in [Mutating::writing(), Mutating::editing(), Reading::reading_only()] {
        registry.register(tool).expect("distinct names");
    }
    registry
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/ws").expect("an absolute root")
}

fn call(name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a static call id"),
        ToolName::new(name).expect("a static tool name"),
        arguments_json.to_owned(),
    )
}

fn prepare(files: MemoryFileSystem, call: &ToolCall) -> Result<PreparedFileMutationCall, MutationCallError> {
    block_on(prepare_file_mutation_call(
        &registry(),
        &FileTargetPreparer::new(Arc::new(files)),
        &root(),
        call,
    ))
}

fn workspace() -> MemoryFileSystem {
    MemoryFileSystem::new().with_file("/ws/note.txt", "before")
}

#[test]
fn a_write_is_prepared_as_the_change_and_the_entry_it_lands_on() {
    let call = call("write_file", r#"{"path":"note.txt","content":"after"}"#);

    let prepared = prepare(workspace(), &call).expect("the call is a change to a file");

    assert_eq!(prepared.target_path(), "/ws/note.txt");
    assert_eq!(prepared.call_id(), &ToolCallId::new("q-call").expect("id"));
    assert_eq!(prepared.workspace_root(), &root());
    assert_eq!(
        prepared.input(),
        &MutationInput::Write {
            path: "note.txt".to_owned(),
            content: "after".to_owned(),
        }
    );
    assert_eq!(prepared.targets().anchor().scope, TraversalScope::Workspace);
}

#[test]
fn the_digest_is_of_the_arguments_as_the_model_sent_them() {
    let sent = r#"{"path":"note.txt","content":"after"}"#;
    let respaced = r#"{"path":"note.txt", "content":"after"}"#;

    let first = prepare(workspace(), &call("write_file", sent)).expect("a change");
    let again = prepare(workspace(), &call("write_file", sent)).expect("a change");
    let spaced = prepare(workspace(), &call("write_file", respaced)).expect("a change");

    assert_eq!(first.arguments_hash(), again.arguments_hash());
    assert_ne!(first.arguments_hash(), spaced.arguments_hash());
}

#[test]
fn a_name_nothing_answers_to_is_not_a_change_to_a_file() {
    let failure = prepare(workspace(), &call("nobody_registered_this", "{}")).expect_err("no such tool");

    assert_eq!(failure, MutationCallError::NotRegistered);
    assert_eq!(failure.to_string(), "file mutation tool is not registered");
}

#[test]
fn a_tool_that_changes_no_file_is_not_a_change_to_a_file() {
    let failure =
        prepare(workspace(), &call("read_file", r#"{"path":"note.txt"}"#)).expect_err("read_file changes nothing");

    assert_eq!(failure, MutationCallError::Unsupported);
    assert_eq!(failure.to_string(), "unsupported file mutation tool");
}

#[test]
fn arguments_that_are_not_json_are_refused_before_the_tool_sees_them() {
    let failure = prepare(workspace(), &call("write_file", "{")).expect_err("not json");

    let MutationCallError::Arguments(message) = &failure else {
        panic!("expected an arguments refusal, got {failure}");
    };
    assert!(message.starts_with("arguments were not valid JSON:"), "{failure}");
}

#[test]
fn the_reason_a_tool_refuses_its_own_arguments_is_what_the_model_reads() {
    let failure =
        prepare(workspace(), &call("write_file", r#"{"path":"note.txt"}"#)).expect_err("no content was given");

    assert_eq!(
        failure,
        MutationCallError::Arguments("write_file field \"content\" is required".to_owned())
    );
}

#[test]
fn a_path_that_does_not_resolve_is_refused_under_the_name_the_contract_uses() {
    let call = call(
        "edit_file",
        r#"{"path":"missing.txt","old_string":"a","new_string":"b"}"#,
    );

    let failure = prepare(workspace(), &call).expect_err("nothing is there to edit");

    assert_eq!(
        failure.to_string(),
        "file mutation target resolution failed: file_not_found"
    );
}

#[test]
fn a_change_inside_the_workspace_is_not_remembered_by_identity() {
    let call = call("write_file", r#"{"path":"note.txt","content":"after"}"#);

    let prepared = prepare(workspace(), &call).expect("a change");

    assert!(prepared.external_action_identity().is_none());
}

#[test]
fn a_change_outside_the_workspace_is_recognised_again_by_what_it_is() {
    let files = MemoryFileSystem::new()
        .with_directory("/ws")
        .with_file("/ext/note.txt", "before");
    let asked = call("write_file", r#"{"path":"/ext/note.txt","content":"after"}"#);
    let again = call("write_file", r#"{"path":"/ext/note.txt", "content":"after"}"#);
    let different = call("write_file", r#"{"path":"/ext/note.txt","content":"something else"}"#);

    let first = prepare(files.clone(), &asked).expect("a change");
    let repeated = prepare(files.clone(), &again).expect("a change");
    let other = prepare(files, &different).expect("a change");

    let identity = first.external_action_identity().expect("outside the workspace");
    assert_eq!(repeated.external_action_identity().expect("outside"), identity);
    assert_ne!(other.external_action_identity().expect("outside"), identity);
}

#[test]
fn writing_a_file_is_never_the_same_action_as_editing_it() {
    let files = MemoryFileSystem::new()
        .with_directory("/ws")
        .with_file("/ext/note.txt", "before");
    let written = prepare(
        files.clone(),
        &call("write_file", r#"{"path":"/ext/note.txt","content":"after"}"#),
    )
    .expect("a change");
    let edited = prepare(
        files,
        &call(
            "edit_file",
            r#"{"path":"/ext/note.txt","old_string":"before","new_string":"after"}"#,
        ),
    )
    .expect("a change");

    assert_ne!(
        written.external_action_identity().expect("outside"),
        edited.external_action_identity().expect("outside")
    );
}

#[test]
fn an_identity_is_of_the_target_and_the_text_and_nothing_else() {
    let write = MutationInput::Write {
        path: "note.txt".to_owned(),
        content: "after".to_owned(),
    };
    let same_change_named_differently = MutationInput::Write {
        path: "./note.txt".to_owned(),
        content: "after".to_owned(),
    };

    assert_eq!(
        FileMutationActionIdentity::of("/ws/note.txt", &write),
        FileMutationActionIdentity::of("/ws/note.txt", &same_change_named_differently)
    );
    assert_ne!(
        FileMutationActionIdentity::of("/ws/note.txt", &write),
        FileMutationActionIdentity::of("/ws/other.txt", &write)
    );
}

#[test]
fn the_change_and_the_proof_are_handed_out_together() {
    let call = call("write_file", r#"{"path":"note.txt","content":"after"}"#);
    let prepared = prepare(workspace(), &call).expect("a change");

    let (input, targets) = prepared.into_parts();

    assert_eq!(input.path(), "note.txt");
    assert_eq!(targets.canonical_target_path(), "/ws/note.txt");
}

#[derive(Debug)]
struct RetainedProjection {
    call: ToolCall,
    session: trogonai_harness_types::SessionId,
    proof: trogonai_harness_contracts::mutation::ResolvedFileMutationTargets,
    preview: trogonai_harness_text::FileChangePreview<String>,
}
#[async_trait(?Send)]
impl trogonai_harness_contracts::RetainedFileMutation for RetainedProjection {
    fn session_id(&self) -> &trogonai_harness_types::SessionId {
        &self.session
    }
    fn invocation(&self) -> trogonai_harness_contracts::AdmittedToolInvocation {
        trogonai_harness_contracts::AdmittedToolInvocation {
            turn_id: trogonai_harness_types::TurnId::new(1),
            input_bytes: std::num::NonZeroU64::new(self.call.arguments_json.len() as u64).unwrap(),
            max_result_bytes: std::num::NonZeroU64::new(4096).unwrap(),
            deadline: None,
        }
    }
    fn call(&self) -> &ToolCall {
        &self.call
    }
    fn proof(&self) -> &trogonai_harness_contracts::mutation::ResolvedFileMutationTargets {
        &self.proof
    }
    fn preview(&self) -> &trogonai_harness_text::FileChangePreview<String> {
        &self.preview
    }
    fn before_hash(&self) -> Option<trogonai_harness_types::ContentHash> {
        None
    }
    fn after_hash(&self) -> trogonai_harness_types::ContentHash {
        trogonai_harness_types::ContentHash::of(b"after")
    }
    async fn commit(
        &self,
        _approver: &trogonai_harness_contracts::MutationApprover,
        _cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<ToolOutcome, ToolError> {
        Err(ToolError::Failed("projection only".into()))
    }
}
#[test]
fn retained_host_proof_cannot_redirect_an_already_classified_target() {
    let asked = call("write_file", r#"{"path":"note.txt","content":"after"}"#);
    let prepared = prepare(workspace(), &asked).unwrap();
    let retained = |proof| {
        RetainedMutation(std::rc::Rc::new(RetainedProjection {
            call: asked.clone(),
            session: trogonai_harness_types::SessionId::new("s1").unwrap(),
            proof,
            preview: FileChangePreview::new(
                PreviewPath::new("note.txt".into(), 0, false).unwrap(),
                vec![PreviewRow::Addition {
                    new_line: Some(1),
                    text: "after".into(),
                }],
                PreviewSummary {
                    additions: 1,
                    deletions: 0,
                    truncated: false,
                },
            )
            .unwrap(),
        }))
    };
    assert!(
        prepared
            .clone()
            .with_retained(retained(prepared.targets().clone()))
            .is_ok()
    );
    let redirected = prepare(
        workspace(),
        &call("write_file", r#"{"path":"other.txt","content":"after"}"#),
    )
    .unwrap();
    assert!(
        prepared.with_retained(retained(redirected.targets().clone())).is_err(),
        "context gathered for note.txt cannot authorize a host proof for other.txt"
    );
}
