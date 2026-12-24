//! Staged changes, approved and committed through real write and edit tool
//! components.

use std::cell::Cell;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_contracts::{
    AdmittedToolInvocation, MutationApprover, Rationale, RetainedFileMutation, Risk, ToolError,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName, TurnId};

use super::*;
use crate::ComponentProfile;
use crate::mutation_approval::ApprovalCheck;
use crate::native_tool_roles::{NativeToolRoles, ToolComponentPath};
use crate::test_artifacts::required_component;
use crate::tool_types::trogonstack::trogonai_tool::types::{
    ActivityKind, ApprovalPolicy, LabelArgKind, PermissionTarget, Presentation, Risk as DeclaredRisk,
};
use crate::workspace_files::{MutationTarget, Precondition, WorkspaceChange, WorkspaceRevision};

const WORKSPACE: &str = "workspace-0";

fn authority() -> CapabilityAuthority {
    let authority = CapabilityAuthority::new(ComponentProfile::Terminal);
    authority.grant(Capability::ToolCall).unwrap();
    authority.set_available(Capability::ToolCall, true).unwrap();
    authority
}

/// A canonical workspace and a sibling directory outside it.
struct Roots {
    _temp: tempfile::TempDir,
    workspace: PathBuf,
    outside: PathBuf,
}

impl Roots {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let workspace = base.join("workspace");
        let outside = base.join("outside");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&outside).unwrap();
        Self {
            _temp: temp,
            workspace,
            outside,
        }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.workspace.join(relative)
    }

    fn write(&self, relative: &str, text: &str) {
        std::fs::write(self.path(relative), text).unwrap();
    }

    fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.path(relative)).unwrap()
    }
}

fn request(id: u64, name: &str, arguments: &serde_json::Value) -> StageRequest {
    let input_json = arguments.to_string();
    StageRequest {
        session_id: "mutation-session".to_owned(),
        turn_id: 1,
        id: format!("call-{id}"),
        name: name.to_owned(),
        input_byte_length: input_json.len() as u64,
        input_json,
        workspace_ids: vec![WORKSPACE.to_owned()],
        max_result_bytes: 16384,
        deadline_after: Some(Duration::from_secs(30)),
    }
}

/// A write tool's definition, as the write tool component declares it.
fn write_definition() -> Definition {
    Definition {
        name: "write_file".to_owned(),
        description: "Write a UTF-8 file under the workspace root".to_owned(),
        input_schema_json: r#"{"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"],"additionalProperties":false}"#.to_owned(),
        risk: DeclaredRisk::Reversible,
        approval_policy: ApprovalPolicy::Standard,
        permission_target: PermissionTarget::PathCreateParent,
        requires_approval: true,
        available: true,
        provider_executed: false,
        runs_in_parallel: false,
        execution_policy: None,
        advertised: false,
        guidance: None,
        presentation: Presentation {
            activity: ActivityKind::Write,
            action_label: "Working".to_owned(),
            completed_action_label: "Completed".to_owned(),
            label_arg_kind: LabelArgKind::Path,
            label_arg_default: "a file".to_owned(),
        },
        file_mutation: Some(FileMutation::Write),
    }
}

/// Admission that serves fixed definitions, for staging without a component.
struct Declared {
    definitions: Vec<Definition>,
    workspace: MutationWorkspace,
}

impl MutationAdmission for Declared {
    fn definitions(&self) -> Result<Vec<Definition>, StagedMutationError> {
        Ok(self.definitions.clone())
    }
    fn requires_mutation_resource(&self, _name: &str) -> bool {
        false
    }
    fn mutation_workspace(&self, _name: &str) -> Result<MutationWorkspace, StagedMutationError> {
        Ok(self.workspace.clone())
    }
}

/// Staging against a declared write tool, with nothing to commit it.
struct Declaring {
    roots: Roots,
    admission: Declared,
    service: StagedMutations,
    registry: InvocationRegistry,
    authority: CapabilityAuthority,
    sequence: Cell<u64>,
}

impl Declaring {
    fn new() -> Self {
        let roots = Roots::new();
        let admission = Declared {
            definitions: vec![write_definition()],
            workspace: MutationWorkspace {
                id: WORKSPACE.to_owned(),
                root: roots.workspace.clone(),
                directories: Arc::new(trogonai_harness_host_native::NativeDirectoryTree::new()),
            },
        };
        Self {
            roots,
            admission,
            service: StagedMutations::new(),
            registry: InvocationRegistry::default(),
            authority: authority(),
            sequence: Cell::new(0),
        }
    }

    fn stage(&self, arguments: serde_json::Value) -> StagedChange {
        let id = self.sequence.get() + 1;
        self.sequence.set(id);
        futures_executor::block_on(self.service.stage(
            &self.admission,
            &self.registry,
            &self.authority,
            request(id, "write_file", &arguments),
        ))
        .unwrap()
    }
}

/// A session serving `write_file` and `edit_file` from their components.
struct Serving {
    roots: Roots,
    roles: Rc<NativeToolRoles>,
    service: StagedMutations,
    registry: InvocationRegistry,
    authority: CapabilityAuthority,
    sequence: Cell<u64>,
}

impl Serving {
    async fn new() -> Self {
        let write = required_component("trogonai-write-tool.wasm");
        let edit = required_component("trogonai-edit-tool.wasm");
        let roots = Roots::new();
        let roles = NativeToolRoles::load(
            &[
                ToolComponentPath::new(write).unwrap(),
                ToolComponentPath::new(edit).unwrap(),
            ],
            Some(&roots.workspace),
        )
        .await
        .expect("the write and edit components load");
        Self {
            roots,
            roles: Rc::new(roles),
            service: StagedMutations::new(),
            registry: InvocationRegistry::default(),
            authority: authority(),
            sequence: Cell::new(0),
        }
    }

    fn next(&self) -> u64 {
        let id = self.sequence.get() + 1;
        self.sequence.set(id);
        id
    }

    async fn stage(&self, name: &str, arguments: &serde_json::Value) -> Result<StagedChange, StagedMutationError> {
        self.service
            .stage(
                self.roles.as_ref(),
                &self.registry,
                &self.authority,
                request(self.next(), name, arguments),
            )
            .await
    }

    /// Stages `arguments` and leases the change as the agent loop holds it.
    async fn lease(&self, name: &str, arguments: &serde_json::Value) -> StagedFileMutation {
        self.lease_under(self.roles.clone(), name, arguments).await
    }

    async fn lease_under(
        &self,
        admission: Rc<dyn MutationAdmission>,
        name: &str,
        arguments: &serde_json::Value,
    ) -> StagedFileMutation {
        self.lease_through(self.roles.clone(), admission, name, arguments).await
    }

    async fn lease_through(
        &self,
        runner: Rc<dyn StagedMutationRunner>,
        admission: Rc<dyn MutationAdmission>,
        name: &str,
        arguments: &serde_json::Value,
    ) -> StagedFileMutation {
        let id = self.next();
        let staged = self
            .service
            .stage(
                admission.as_ref(),
                &self.registry,
                &self.authority,
                request(id, name, arguments),
            )
            .await
            .expect("the change stages");
        let input_json = arguments.to_string();
        StagedFileMutation::new(
            staged,
            StagedCall {
                invocation: AdmittedToolInvocation {
                    turn_id: TurnId::new(1),
                    input_bytes: NonZeroU64::new(input_json.len() as u64).unwrap(),
                    max_result_bytes: NonZeroU64::new(16384).unwrap(),
                    deadline: None,
                },
                call: ToolCall::local(
                    ToolCallId::new(format!("call-{id}")).unwrap(),
                    ToolName::new(name).unwrap(),
                    input_json,
                ),
                session: SessionId::new("mutation-session").unwrap(),
            },
            admission,
            runner,
            self.authority.clone(),
        )
    }
}

async fn commit(lease: &StagedFileMutation) -> Result<trogonai_harness_contracts::ToolOutcome, ToolError> {
    lease.commit(&MutationApprover::PersonOnce, &CancelToken::new()).await
}

/// The component host's own policy, refusing anything but a person's say-so.
struct PeopleOnly(Rc<NativeToolRoles>);

impl MutationAdmission for PeopleOnly {
    fn definitions(&self) -> Result<Vec<Definition>, StagedMutationError> {
        MutationAdmission::definitions(self.0.as_ref())
    }
    fn requires_mutation_resource(&self, name: &str) -> bool {
        self.0.requires_mutation_resource(name)
    }
    fn mutation_workspace(&self, name: &str) -> Result<MutationWorkspace, StagedMutationError> {
        MutationAdmission::mutation_workspace(self.0.as_ref(), name)
    }
    fn accepts_mutation_approval(&self, approver: &MutationApprover) -> bool {
        matches!(approver, MutationApprover::PersonOnce | MutationApprover::PersonAlways)
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_staged_write_lands_only_once_it_is_committed() {
    let session = Serving::new().await;
    let lease = session
        .lease(
            "write_file",
            &serde_json::json!({"path":"result.txt","content":"approved"}),
        )
        .await;
    assert!(!session.roots.path("result.txt").exists(), "staging writes nothing");
    assert_eq!(lease.after_hash(), ContentHash::of(b"approved"));
    assert_eq!(lease.before_hash(), None);

    let outcome = commit(&lease).await.expect("the approved write commits");

    assert!(!outcome.is_error, "{outcome:?}");
    assert_eq!(session.roots.read("result.txt"), "approved");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_approved_edit_replaces_the_previewed_text() {
    let session = Serving::new().await;
    session.roots.write("notes.txt", "one two three");
    let lease = session
        .lease(
            "edit_file",
            &serde_json::json!({"path":"notes.txt","old_string":"two","new_string":"2"}),
        )
        .await;
    assert_eq!(lease.before_hash(), Some(ContentHash::of(b"one two three")));

    commit(&lease).await.expect("the approved edit commits");

    assert_eq!(session.roots.read("notes.txt"), "one 2 three");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_approved_multi_edit_commits_every_replacement_in_order() {
    let session = Serving::new().await;
    session.roots.write("notes.txt", "one two three");
    let lease = session
        .lease(
            "edit_file",
            &serde_json::json!({"path":"notes.txt","edits":[
                {"old_string":"one","new_string":"1"},
                {"old_string":"three","new_string":"3"},
            ]}),
        )
        .await;

    commit(&lease).await.expect("the approved edits commit");

    assert_eq!(session.roots.read("notes.txt"), "1 two 3");
}

/// A file as large as the native preparation takes, short of its bound.
fn twelve_mebibytes() -> String {
    let mut text = "a".repeat(12 * 1024 * 1024);
    text.push_str("\nmarker\n");
    text
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_file_past_the_old_component_bound_is_edited_as_natively() {
    let session = Serving::new().await;
    let before = twelve_mebibytes();
    session.roots.write("large.txt", &before);
    let lease = session
        .lease(
            "edit_file",
            &serde_json::json!({"path":"large.txt","old_string":"marker","new_string":"edited"}),
        )
        .await;

    let outcome = commit(&lease).await.expect("the approved edit commits");

    assert!(!outcome.is_error, "{outcome:?}");
    assert_eq!(session.roots.read("large.txt"), before.replace("marker", "edited"));
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_large_file_is_replaced_by_the_largest_write_native_accepts() {
    let session = Serving::new().await;
    session.roots.write("large.txt", &twelve_mebibytes());
    let content = "b".repeat(trogonai_harness_tooling::mutation_arguments::MAX_ARGUMENT_CONTENT_BYTES);
    let lease = session
        .lease("write_file", &serde_json::json!({"path":"large.txt","content":content}))
        .await;

    let outcome = commit(&lease).await.expect("the approved write commits");

    assert!(!outcome.is_error, "{outcome:?}");
    assert_eq!(session.roots.read("large.txt"), content);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_file_past_the_native_bound_is_refused_in_the_native_words() {
    let session = Serving::new().await;
    let mut oversized = "a".repeat(MAX_MUTATION_CONTENT_BYTES);
    oversized.push_str("marker");
    session.roots.write("oversized.txt", &oversized);

    let refused = session
        .stage(
            "edit_file",
            &serde_json::json!({"path":"oversized.txt","old_string":"marker","new_string":"x"}),
        )
        .await;

    assert_eq!(
        refused.unwrap_err(),
        StagedMutationError::Refused(
            "file mutation preparation failed: preimage exceeds the 16 MiB preparation limit".to_owned()
        )
    );
    assert_eq!(session.service.retained(), 0);
}

// The bound is inclusive: a file of exactly the preparation limit is the
// largest one an edit may change, one byte short of the refusal above.
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_edit_of_a_file_exactly_at_the_preparation_bound_is_accepted() {
    let session = Serving::new().await;
    let mut before = "a".repeat(MAX_MUTATION_CONTENT_BYTES - "marker".len());
    before.push_str("marker");
    assert_eq!(before.len(), 16 * 1024 * 1024);
    session.roots.write("ceiling.txt", &before);
    let lease = session
        .lease(
            "edit_file",
            &serde_json::json!({"path":"ceiling.txt","old_string":"marker","new_string":"edited"}),
        )
        .await;

    let outcome = commit(&lease).await.expect("the approved edit commits");

    assert!(!outcome.is_error, "{outcome:?}");
    assert_eq!(session.roots.read("ceiling.txt"), before.replace("marker", "edited"));
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_denied_change_leaves_the_file_as_it_was() {
    let session = Serving::new().await;
    session.roots.write("kept.txt", "before");
    let arguments = serde_json::json!({"path":"kept.txt","content":"after"});

    // Denied at the prompt: the agent loop drops the lease uncommitted.
    drop(session.lease("write_file", &arguments).await);
    assert_eq!(session.roots.read("kept.txt"), "before");

    // Approved by someone the host does not take approvals from.
    let lease = session
        .lease_under(Rc::new(PeopleOnly(session.roles.clone())), "write_file", &arguments)
        .await;
    let refused = lease
        .commit(
            &MutationApprover::Reviewer {
                risk: Risk::Low,
                rationale: Rationale::parse("overwrites one file").unwrap(),
            },
            &CancelToken::new(),
        )
        .await;
    assert!(matches!(refused, Err(ToolError::Denied(_))), "{refused:?}");
    assert_eq!(session.roots.read("kept.txt"), "before");
    assert_eq!(
        session.service.retained(),
        1,
        "a refused lease still holds its place until it is dropped"
    );
    drop(lease);
    assert_eq!(session.service.retained(), 0);
}

// One case per way a commit finds the preview out of date: the edit no longer
// applies, it still applies to other contents, the file a write would replace
// was rewritten, and a file appeared where a write would create one.
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_change_between_stage_and_commit_is_refused_as_stale() {
    let session = Serving::new().await;
    let edit = |path: &str| serde_json::json!({"path":path,"old_string":"previewed","new_string":"edited"});
    let write = |path: &str| serde_json::json!({"path":path,"content":"written"});

    for (path, before, tool, arguments, since) in [
        (
            "removed.txt",
            Some("previewed"),
            "edit_file",
            edit("removed.txt"),
            "changed since",
        ),
        (
            "appended.txt",
            Some("previewed"),
            "edit_file",
            edit("appended.txt"),
            "previewed, then more",
        ),
        (
            "rewritten.txt",
            Some("previewed"),
            "write_file",
            write("rewritten.txt"),
            "changed since",
        ),
        (
            "appeared.txt",
            None,
            "write_file",
            write("appeared.txt"),
            "changed since",
        ),
    ] {
        if let Some(before) = before {
            session.roots.write(path, before);
        }
        let lease = session.lease(tool, &arguments).await;
        session.roots.write(path, since);

        let stale = commit(&lease).await;

        assert!(
            matches!(&stale, Err(ToolError::Failed(message)) if message
                == "file mutation not applied: the file changed since the preview; read it again before retrying"),
            "{path}: {stale:?}"
        );
        assert_eq!(session.roots.read(path), since, "{path}");
    }
}

/// Runs the component as the host does, after changing a file in the window
/// between the commit's checks and the component's own staging.
struct ChangesFirst {
    roles: Rc<NativeToolRoles>,
    change: Box<dyn Fn()>,
}

#[async_trait(?Send)]
impl StagedMutationRunner for ChangesFirst {
    async fn run_staged(
        &self,
        request: RoleCallRequest,
        context: HostToolCallContext,
        approval: Arc<ComponentMutationApproval>,
    ) -> Result<Outcome, RoleCallError> {
        (self.change)();
        self.roles.run_staged(request, context, approval).await
    }
}

// The file changes after `begin_commit` passed its checks and before the
// component stages its write. Nothing was written, so the refusal is a
// definite one that says the file changed, not an indeterminate outcome or an
// out-of-workspace denial.
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_change_inside_the_commit_window_is_refused_as_stale() {
    let session = Serving::new().await;
    let edit = |path: &str| serde_json::json!({"path":path,"old_string":"previewed","new_string":"edited"});
    let write = |path: &str| serde_json::json!({"path":path,"content":"written"});

    for (path, before, tool, arguments, since) in [
        // The write sees a new revision and stages against it.
        (
            "rewritten.txt",
            Some("previewed"),
            "write_file",
            write("rewritten.txt"),
            "changed since",
        ),
        (
            "appeared.txt",
            None,
            "write_file",
            write("appeared.txt"),
            "changed since",
        ),
        // The edit still applies, to other contents.
        (
            "appended.txt",
            Some("previewed"),
            "edit_file",
            edit("appended.txt"),
            "previewed, then more",
        ),
        // The edit's `old_string` is gone before the component reads it.
        (
            "removed.txt",
            Some("previewed"),
            "edit_file",
            edit("removed.txt"),
            "changed since",
        ),
    ] {
        if let Some(before) = before {
            session.roots.write(path, before);
        }
        let target = session.roots.path(path);
        let runner = Rc::new(ChangesFirst {
            roles: session.roles.clone(),
            change: Box::new(move || std::fs::write(&target, since).unwrap()),
        });
        let lease = session
            .lease_through(runner, session.roles.clone(), tool, &arguments)
            .await;

        let stale = commit(&lease).await;

        assert!(
            matches!(&stale, Err(ToolError::Failed(message)) if message
                == "file mutation not applied: the file changed since the preview; read it again before retrying"),
            "{path}: {stale:?}"
        );
        assert_eq!(session.roots.read(path), since, "{path}");
    }
}

/// Fails the way a component does, either before it stages anything or after
/// it ran the real write.
struct Fails {
    roles: Rc<NativeToolRoles>,
    after_running: bool,
}

#[async_trait(?Send)]
impl StagedMutationRunner for Fails {
    async fn run_staged(
        &self,
        request: RoleCallRequest,
        context: HostToolCallContext,
        approval: Arc<ComponentMutationApproval>,
    ) -> Result<Outcome, RoleCallError> {
        if self.after_running {
            self.roles.run_staged(request, context, approval).await?;
        }
        Err(RoleCallError::Role(Box::new(
            crate::tool_types::trogonstack::trogonai_tool::types::CallError::Failed("the component broke".to_owned()),
        )))
    }
}

// A component only reaches the file through a write accepted for staging, so
// one that fails without any wrote nothing: a definite failure that keeps the
// component's own words, not "indeterminate".
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_component_failure_before_staging_a_write_is_not_applied() {
    let session = Serving::new().await;
    session.roots.write("untouched.txt", "previewed");
    let runner = Rc::new(Fails {
        roles: session.roles.clone(),
        after_running: false,
    });
    let lease = session
        .lease_through(
            runner,
            session.roles.clone(),
            "edit_file",
            &serde_json::json!({"path":"untouched.txt","old_string":"previewed","new_string":"edited"}),
        )
        .await;

    let failed = commit(&lease).await;

    assert!(
        matches!(&failed, Err(ToolError::Failed(message)) if message
            == "file mutation not applied: the component broke"),
        "{failed:?}"
    );
    assert_eq!(session.roots.read("untouched.txt"), "previewed");
}

// A write that was staged may have landed before the failure, so that stays
// indeterminate.
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_component_failure_after_staging_a_write_stays_indeterminate() {
    let session = Serving::new().await;
    session.roots.write("staged.txt", "previewed");
    let runner = Rc::new(Fails {
        roles: session.roles.clone(),
        after_running: true,
    });
    let lease = session
        .lease_through(
            runner,
            session.roles.clone(),
            "edit_file",
            &serde_json::json!({"path":"staged.txt","old_string":"previewed","new_string":"edited"}),
        )
        .await;

    let failed = commit(&lease).await;

    assert!(
        matches!(&failed, Err(ToolError::Failed(message)) if message
            == "file mutation outcome is indeterminate: the component broke; inspect target before a new call"),
        "{failed:?}"
    );
}

/// Runs the real component on a different write than the one approved, so it
/// creates the approved directory and then has its write refused.
struct WritesElse(Rc<NativeToolRoles>);

#[async_trait(?Send)]
impl StagedMutationRunner for WritesElse {
    async fn run_staged(
        &self,
        mut request: RoleCallRequest,
        context: HostToolCallContext,
        approval: Arc<ComponentMutationApproval>,
    ) -> Result<Outcome, RoleCallError> {
        request.input_json = request.input_json.replace("approved", "something else");
        self.0.run_staged(request, context, approval).await
    }
}

// A component that makes the approved directory chain and has its write
// refused wrote no file, but it did change the tree: the host's refusal says
// the directory exists, and is not mistaken for a changed file.
#[cfg(unix)]
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_component_failure_after_creating_the_directory_says_it_exists() {
    let session = Serving::new().await;
    let lease = session
        .lease_through(
            Rc::new(WritesElse(session.roles.clone())),
            session.roles.clone(),
            "write_file",
            &serde_json::json!({"path":"missing/deeper/result.txt","content":"approved"}),
        )
        .await;

    let failed = commit(&lease).await;

    assert!(
        session.roots.path("missing/deeper").is_dir(),
        "the component made the chain"
    );
    assert!(!session.roots.path("missing/deeper/result.txt").exists());
    assert!(
        matches!(&failed, Err(ToolError::Denied(message)) if message.contains("missing/deeper was created")),
        "{failed:?}"
    );
}

/// Makes the approved directory chain, as a component does before its write,
/// and ends with the given outcome without a write ever being refused.
struct EndsWith(PathBuf, RoleCallError);

#[async_trait(?Send)]
impl StagedMutationRunner for EndsWith {
    async fn run_staged(
        &self,
        _request: RoleCallRequest,
        _context: HostToolCallContext,
        approval: Arc<ComponentMutationApproval>,
    ) -> Result<Outcome, RoleCallError> {
        std::fs::create_dir_all(&self.0).unwrap();
        approval.note_directory_created();
        Err(self.1.clone())
    }
}

async fn commit_ending_with(
    ending: RoleCallError,
) -> (Result<trogonai_harness_contracts::ToolOutcome, ToolError>, bool) {
    let session = Serving::new().await;
    let lease = session
        .lease_through(
            Rc::new(EndsWith(session.roots.path("missing/deeper"), ending)),
            session.roles.clone(),
            "write_file",
            &serde_json::json!({"path":"missing/deeper/result.txt","content":"approved"}),
        )
        .await;
    let ended = commit(&lease).await;
    (ended, session.roots.path("missing/deeper").is_dir())
}

// A denial keeps its own text for the model, and says the directory it left.
#[cfg(unix)]
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_component_denial_after_creating_the_directory_says_it_exists() {
    let (denied, made) = commit_ending_with(RoleCallError::Denied).await;

    assert!(made, "the component made the chain");
    assert!(
        matches!(&denied, Err(ToolError::Denied(message))
            if message.starts_with("the host refused the call")
                && message.contains("missing/deeper was created and still exists")),
        "{denied:?}"
    );
}

// The directory the component made is not a change by anyone else, so a
// failure keeps its own text instead of being reported as a changed file.
#[cfg(unix)]
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_component_failure_after_creating_the_directory_is_not_a_changed_file() {
    let (failed, made) = commit_ending_with(RoleCallError::Failed).await;

    assert!(made, "the component made the chain");
    assert!(
        matches!(&failed, Err(ToolError::Failed(message))
            if message.starts_with("file mutation not applied: the tool component failed")
                && message.contains("missing/deeper was created and still exists")),
        "{failed:?}"
    );
}

// A cancellation has no text, so it stays a bare cancellation.
#[cfg(unix)]
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_component_cancellation_after_creating_the_directory_stays_cancelled() {
    let (cancelled, made) = commit_ending_with(RoleCallError::Cancelled).await;

    assert!(made, "the component made the chain");
    assert!(matches!(cancelled, Err(ToolError::Cancelled)), "{cancelled:?}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_previewed_file_that_can_no_longer_be_reached_is_refused_as_stale() {
    let session = Serving::new().await;

    for (path, parent_becomes_a_file) in [("deleted.txt", false), ("folder/inner.txt", true)] {
        if parent_becomes_a_file {
            std::fs::create_dir(session.roots.path("folder")).unwrap();
        }
        session.roots.write(path, "previewed");
        let lease = session
            .lease(
                "edit_file",
                &serde_json::json!({"path":path,"old_string":"previewed","new_string":"edited"}),
            )
            .await;
        std::fs::remove_file(session.roots.path(path)).unwrap();
        if parent_becomes_a_file {
            std::fs::remove_dir(session.roots.path("folder")).unwrap();
            session.roots.write("folder", "changed since");
        }

        let stale = commit(&lease).await;

        assert!(
            matches!(&stale, Err(ToolError::Failed(message)) if message
                == "file mutation not applied: the file changed since the preview; read it again before retrying"),
            "{path}: {stale:?}"
        );
        assert!(!session.roots.path(path).exists(), "{path}");
    }
}

// Nothing establishes that an unreadable file changed, so it is not said to have.
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_previewed_file_that_can_no_longer_be_read_says_so() {
    let session = Serving::new().await;
    session.roots.write("opaque.txt", "previewed");
    let lease = session
        .lease(
            "edit_file",
            &serde_json::json!({"path":"opaque.txt","old_string":"previewed","new_string":"edited"}),
        )
        .await;
    std::fs::write(session.roots.path("opaque.txt"), [0xff]).unwrap();

    let unreadable = commit(&lease).await;

    assert!(
        matches!(&unreadable, Err(ToolError::Failed(message)) if message
            == "file mutation not applied: file mutation preparation failed: unable to read the approved preimage"),
        "{unreadable:?}"
    );
    assert_eq!(std::fs::read(session.roots.path("opaque.txt")).unwrap(), [0xff]);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_second_commit_is_refused() {
    let session = Serving::new().await;
    let lease = session
        .lease("write_file", &serde_json::json!({"path":"once.txt","content":"first"}))
        .await;
    commit(&lease).await.expect("the first commit lands");
    session.roots.write("once.txt", "moved on");

    let again = commit(&lease).await;

    assert!(matches!(again, Err(ToolError::Denied(_))), "{again:?}");
    assert_eq!(session.roots.read("once.txt"), "moved on");

    // The service itself refuses a second start, whoever drives it.
    let mut staged = session
        .stage("write_file", &serde_json::json!({"path":"twice.txt","content":"x"}))
        .await
        .unwrap();
    staged
        .approve(session.roles.as_ref(), &session.authority, MutationApprover::PersonOnce)
        .unwrap();
    staged
        .begin_commit(session.roles.as_ref(), &session.authority)
        .await
        .expect("the first start");
    assert_eq!(
        staged
            .begin_commit(session.roles.as_ref(), &session.authority)
            .await
            .unwrap_err(),
        StagedMutationError::Denied
    );
}

#[cfg(unix)]
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_missing_parent_chain_is_created_once() {
    let session = Serving::new().await;
    let first = session
        .lease(
            "write_file",
            &serde_json::json!({"path":"missing/deeper/result.txt","content":"first"}),
        )
        .await;
    assert!(!session.roots.path("missing").exists(), "staging creates nothing");
    commit(&first).await.expect("the chain and the file land");
    assert_eq!(session.roots.read("missing/deeper/result.txt"), "first");

    // The chain exists now, so a second change into it creates nothing.
    let staged = session
        .stage(
            "write_file",
            &serde_json::json!({"path":"missing/deeper/other.txt","content":"second"}),
        )
        .await
        .unwrap();
    let approval = staged.component_approval(MutationApprover::PersonOnce).unwrap();
    assert_eq!(approval.created_directory(), None);
}

#[cfg(unix)]
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_external_target_is_refused() {
    let session = Serving::new().await;
    let escaping = session.roots.outside.join("escaped.txt");
    for path in [
        "../outside/escaped.txt".to_owned(),
        escaping.to_str().unwrap().to_owned(),
    ] {
        let refused = session
            .stage("write_file", &serde_json::json!({"path":path,"content":"x"}))
            .await;
        assert_eq!(refused.unwrap_err(), StagedMutationError::Denied, "{path}");
    }
    std::os::unix::fs::symlink(&session.roots.outside, session.roots.path("link")).unwrap();
    let through_link = session
        .stage(
            "write_file",
            &serde_json::json!({"path":"link/escaped.txt","content":"x"}),
        )
        .await;
    assert_eq!(through_link.unwrap_err(), StagedMutationError::Denied);
    assert!(!escaping.exists());
    assert_eq!(session.service.retained(), 0);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_unstaged_direct_call_is_denied() {
    let session = Serving::new().await;
    // The role trusts its caller to have approved the exact change, so a host
    // refuses every file tool a direct call; only a staged commit reaches it.
    for name in ["write_file", "edit_file"] {
        assert!(changes_files(session.roles.as_ref(), name), "{name}");
    }
    assert!(!changes_files(session.roles.as_ref(), "read_file"));
    let fixture = Declaring::new();
    assert!(changes_files(&fixture.admission, "write_file"));
    assert!(!changes_files(&fixture.admission, "unknown"));
    assert!(!session.roots.path("direct.txt").exists());
}

#[test]
fn the_retention_bound_refuses_a_seventeenth_change() {
    let fixture = Declaring::new();
    let held: Vec<_> = (0..MAX_RETAINED_MUTATIONS)
        .map(|index| fixture.stage(serde_json::json!({"path":format!("f{index}.txt"),"content":"x"})))
        .collect();
    assert_eq!(fixture.service.retained(), MAX_RETAINED_MUTATIONS);
    let refused = futures_executor::block_on(fixture.service.stage(
        &fixture.admission,
        &fixture.registry,
        &fixture.authority,
        request(99, "write_file", &serde_json::json!({"path":"g.txt","content":"x"})),
    ));
    assert_eq!(refused.unwrap_err(), StagedMutationError::InvalidRequest);
    drop(held);
    assert_eq!(fixture.service.retained(), 0);
}

#[test]
fn a_tool_no_component_serves_cannot_be_staged() {
    struct Unserved(Declared);
    impl MutationAdmission for Unserved {
        fn definitions(&self) -> Result<Vec<Definition>, StagedMutationError> {
            self.0.definitions()
        }
        fn requires_mutation_resource(&self, _name: &str) -> bool {
            true
        }
        fn mutation_workspace(&self, name: &str) -> Result<MutationWorkspace, StagedMutationError> {
            self.0.mutation_workspace(name)
        }
    }
    let fixture = Declaring::new();
    let unserved = Unserved(Declared {
        definitions: fixture.admission.definitions.clone(),
        workspace: fixture.admission.workspace.clone(),
    });
    let refused = futures_executor::block_on(fixture.service.stage(
        &unserved,
        &fixture.registry,
        &fixture.authority,
        request(1, "write_file", &serde_json::json!({"path":"a.txt","content":"x"})),
    ));
    assert_eq!(refused.unwrap_err(), StagedMutationError::Unavailable);
}

#[test]
fn arguments_must_carry_exactly_the_keys_the_change_needs() {
    let write = write_definition();
    assert!(matches!(
        decode(&write, r#"{"path":"a.txt","content":"x"}"#),
        Ok(MutationInput::Write { .. })
    ));
    assert_eq!(
        decode(&write, r#"{"path":"a.txt"}"#).unwrap_err(),
        StagedMutationError::InvalidRequest,
        "the schema requires the content"
    );
    let mut open = write.clone();
    open.input_schema_json = r#"{"type":"object"}"#.to_owned();
    assert_eq!(
        decode(&open, r#"{"path":"a.txt","content":"x","mode":"0777"}"#).unwrap_err(),
        StagedMutationError::Denied,
        "a key the host would not commit is refused even when the schema allows it"
    );
    let mut parallel = write;
    parallel.runs_in_parallel = true;
    assert_eq!(
        decode(&parallel, r#"{"path":"a.txt","content":"x"}"#).unwrap_err(),
        StagedMutationError::Denied
    );
}

#[test]
fn component_approval_binds_path_preimage_and_complete_replacement() {
    let fixture = Declaring::new();
    let approval = fixture
        .stage(serde_json::json!({"path":"result.txt","content":"approved"}))
        .component_approval(MutationApprover::PersonOnce)
        .unwrap();
    let mut change = WorkspaceChange::Write {
        target: MutationTarget {
            workspace_id: WORKSPACE.into(),
            relative_path: "result.txt".into(),
            expected: Precondition::Absent,
        },
        bytes: b"approved".to_vec(),
    };
    assert!(approval.matches(&change));
    let WorkspaceChange::Write { target, .. } = &mut change else {
        unreachable!()
    };
    target.relative_path = "other.txt".into();
    assert!(!approval.matches(&change));
    assert_eq!(approval.check(&change), ApprovalCheck::Different);
    let WorkspaceChange::Write { target, bytes } = &mut change else {
        unreachable!()
    };
    target.relative_path = "result.txt".into();
    *bytes = b"different".to_vec();
    assert!(!approval.matches(&change));
    let WorkspaceChange::Write { target, bytes } = &mut change else {
        unreachable!()
    };
    *bytes = b"approved".to_vec();
    target.expected = Precondition::Matches(
        WorkspaceRevision::from_opaque(&[0; WorkspaceRevision::IDENTITY_BYTES], &[0; 32]).unwrap(),
    );
    assert!(!approval.matches(&change));
    // The approved path over a file other than the one previewed is the file
    // having changed, whatever the component would now write to it.
    assert_eq!(approval.check(&change), ApprovalCheck::Changed);
    let WorkspaceChange::Write { bytes, .. } = &mut change else {
        unreachable!()
    };
    *bytes = b"different".to_vec();
    assert_eq!(approval.check(&change), ApprovalCheck::Changed);
}

#[test]
fn the_component_is_handed_who_approved_the_change() {
    let fixture = Declaring::new();
    let mut staged = fixture.stage(serde_json::json!({"path":"result.txt","content":"approved"}));
    let reviewer = MutationApprover::Reviewer {
        risk: Risk::Low,
        rationale: Rationale::parse("writes a new file inside the workspace").unwrap(),
    };
    staged
        .approve(&fixture.admission, &fixture.authority, reviewer.clone())
        .unwrap();
    assert_eq!(staged.approver(), Some(&reviewer));
    assert_eq!(
        staged.component_approval(reviewer.clone()).unwrap().approver(),
        &reviewer
    );
    assert_eq!(
        staged
            .approve(&fixture.admission, &fixture.authority, MutationApprover::PersonOnce)
            .unwrap_err(),
        StagedMutationError::Denied,
        "a change is approved once, by whoever approved it first"
    );
}

#[cfg(unix)]
#[test]
fn a_missing_parent_chain_is_approved_as_one_created_directory() {
    let fixture = Declaring::new();
    let approval = fixture
        .stage(serde_json::json!({"path":"missing/deeper/result.txt","content":"approved"}))
        .component_approval(MutationApprover::PersonOnce)
        .unwrap();
    assert_eq!(approval.created_directory(), Some("missing/deeper"));
    assert_eq!(
        approval.parent(),
        approval.anchor(),
        "the deepest directory that exists is the workspace root"
    );
    assert!(!fixture.roots.path("missing").exists(), "staging creates nothing");
}

#[test]
fn only_the_approved_directory_chain_may_be_created() {
    let fixture = Declaring::new();
    let approval = fixture
        .stage(serde_json::json!({"path":"missing/deeper/result.txt","content":"approved"}))
        .component_approval(MutationApprover::PersonOnce)
        .unwrap();
    let directory = |relative_path: &str, parents: bool| WorkspaceChange::CreateDirectory {
        target: MutationTarget {
            workspace_id: WORKSPACE.into(),
            relative_path: relative_path.into(),
            expected: Precondition::Absent,
        },
        parents,
    };
    assert!(approval.matches_directory(&directory("missing/deeper", true)));
    assert!(
        !approval.matches_directory(&directory("missing", true)),
        "a shallower directory than the change needs"
    );
    assert!(
        !approval.matches_directory(&directory("elsewhere/deeper", true)),
        "a directory the change was not approved into"
    );
    assert!(
        !approval.matches_directory(&directory("missing/deeper", false)),
        "the whole missing chain is created at once, from what exists"
    );
    let plain = fixture
        .stage(serde_json::json!({"path":"result.txt","content":"approved"}))
        .component_approval(MutationApprover::PersonOnce)
        .unwrap();
    assert_eq!(plain.created_directory(), None);
    assert!(
        !plain.matches_directory(&directory("anything", true)),
        "a change into an existing directory creates none"
    );
}

/// The native tree, noting every thread that opens its root.
struct Watched {
    threads: Arc<std::sync::Mutex<Vec<std::thread::ThreadId>>>,
}

#[async_trait]
impl trogonai_harness_host::DirectoryTree for Watched {
    async fn root(&self) -> Result<Box<dyn trogonai_harness_host::Directory>, trogonai_harness_host::FsError> {
        self.threads.lock().unwrap().push(std::thread::current().id());
        trogonai_harness_host_native::NativeDirectoryTree::new().root().await
    }
}

/// The native tree blocks whatever thread polls it, so staging and a
/// commit's start, reached from an agent loop's executor, walk it on the
/// blocking pool instead of the executor thread.
#[tokio::test]
async fn staging_and_starting_a_commit_walk_the_workspace_off_the_callers_thread() {
    let threads = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut fixture = Declaring::new();
    fixture.admission.workspace.directories = Arc::new(Watched {
        threads: Arc::clone(&threads),
    });
    let mut staged = fixture
        .service
        .stage(
            &fixture.admission,
            &fixture.registry,
            &fixture.authority,
            request(1, "write_file", &serde_json::json!({"path":"a.txt","content":"x"})),
        )
        .await
        .expect("the change stages");
    let staging = threads.lock().unwrap().len();
    staged
        .approve(&fixture.admission, &fixture.authority, MutationApprover::PersonOnce)
        .unwrap();
    staged
        .begin_commit(&fixture.admission, &fixture.authority)
        .await
        .expect("the commit starts");

    let caller = std::thread::current().id();
    let walked = threads.lock().unwrap().clone();
    assert!(
        staging > 0 && walked.len() > staging,
        "both steps walk the tree: {walked:?}"
    );
    assert!(
        walked.iter().all(|thread| *thread != caller),
        "the caller's executor thread walked the tree"
    );
}

#[test]
fn a_cancelled_change_cannot_be_approved_or_started() {
    let fixture = Declaring::new();
    let mut staged = fixture.stage(serde_json::json!({"path":"a.txt","content":"x"}));
    assert!(staged.cancel());
    assert!(!staged.cancel(), "a change settles once");
    assert!(staged.is_settled());
    assert!(futures_executor::block_on(staged.begin_commit(&fixture.admission, &fixture.authority)).is_err());
    assert!(!Path::new(&fixture.roots.path("a.txt")).exists());
}
