#![allow(clippy::expect_used, clippy::panic)]

//! Who has to answer for a change to a file, and when nobody does.

use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::mutation::{FileApprovalIntent, MutationInput};
use trogonai_harness_contracts::{
    FileMutationTool, PermissionAction, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome,
    ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_permissions::session_state::{ConfirmedDecision, ConfirmedRuleEvent, SessionPermissions, SetRule};
use trogonai_harness_tooling::{
    FileMutationAdmission, FileMutationPreflight, FileMutationRequest, MutationChange, PendingFileMutation, Registry,
    admit_file_mutation, approved_change, file_mutation_rule_key, prepare_file_mutation_call,
};
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::WorkspaceRoot;

const PATH: &str = "/ws/note.txt";

/// The two tools whose calls are changes to a file.
struct Mutating {
    spec: ToolSpec,
    edits: bool,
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
                .ok_or_else(|| ToolError::InvalidArguments(format!("{field} is required")))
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

fn tool(name: &str, edits: bool) -> Arc<dyn Tool> {
    Arc::new(Mutating {
        spec: ToolSpec {
            name: ToolName::new(name).expect("a static tool name"),
            description: String::new(),
            input_schema: serde_json::json!({}),
            risk: ToolRisk::Irreversible,
            permission_target: PermissionTarget::PathCreateParent,
            permission_category: None,
        },
        edits,
    })
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    registry.register(tool("write_file", false)).expect("write");
    registry.register(tool("edit_file", true)).expect("edit");
    registry
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/ws").expect("an absolute root")
}

fn call(arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a static call id"),
        ToolName::new("write_file").expect("a static tool name"),
        arguments_json.to_owned(),
    )
}

fn writing(content: &str) -> String {
    format!(
        r#"{{"path":"note.txt","content":{}}}"#,
        serde_json::Value::String(content.to_owned())
    )
}

/// The rules, grants and answers one admission is judged against.
struct Session {
    rules: PermissionRuleSet,
    session_grants: SessionGrants,
    local_grants: SessionGrants,
    mode: PermissionMode,
    can_prompt: bool,
    state: Option<SessionPermissions>,
    prepare_permission_identity: bool,
}

impl Session {
    fn new() -> Self {
        Self {
            rules: PermissionRuleSet::default(),
            session_grants: SessionGrants::new(),
            local_grants: SessionGrants::new(),
            mode: PermissionMode::Ask,
            can_prompt: true,
            state: None,
            prepare_permission_identity: false,
        }
    }

    fn ruled(mut self, permission: &str, pattern: &str, action: PermissionAction) -> Self {
        self.rules = PermissionRuleSet::new(vec![PermissionRule::new(
            permission.to_owned(),
            pattern.to_owned(),
            action,
        )]);
        self
    }

    const fn in_mode(mut self, mode: PermissionMode) -> Self {
        self.mode = mode;
        self
    }

    const fn with_nobody_to_ask(mut self) -> Self {
        self.can_prompt = false;
        self
    }

    fn remembering(mut self, state: SessionPermissions) -> Self {
        self.state = Some(state);
        self
    }

    const fn preparing_an_identity(mut self) -> Self {
        self.prepare_permission_identity = true;
        self
    }

    fn request<'a>(&'a self, root: &'a WorkspaceRoot) -> FileMutationRequest<'a> {
        FileMutationRequest {
            root,
            mode: self.mode,
            rules: &self.rules,
            session_grants: &self.session_grants,
            local_grants: &self.local_grants,
            can_prompt: self.can_prompt,
            session_state: self.state.as_ref(),
            prepare_permission_identity: self.prepare_permission_identity,
        }
    }
}

fn admit(
    files: &MemoryFileSystem,
    call: &ToolCall,
    session: &Session,
) -> Result<FileMutationAdmission<'static>, String> {
    let root = root();
    let prepared = block_on(prepare_file_mutation_call(
        &registry(),
        &FileTargetPreparer::new(Arc::new(files.clone())),
        &root,
        call,
    ))
    .expect("the call is a change to a file");
    admit_file_mutation(call, prepared, &session.request(&root)).map_err(|failure| failure.message().to_owned())
}

fn held(admission: FileMutationAdmission<'static>) -> PendingFileMutation {
    match admission {
        FileMutationAdmission::Pending(pending) => pending,
        FileMutationAdmission::Decided(_) => panic!("the rules settled it without the file"),
    }
}

fn decided(admission: FileMutationAdmission<'static>) -> FileMutationPreflight<'static> {
    match admission {
        FileMutationAdmission::Decided(preflight) => preflight,
        FileMutationAdmission::Pending(_) => panic!("the file still has to be read"),
    }
}

fn read_after(files: &MemoryFileSystem, pending: &PendingFileMutation) -> MutationChange {
    block_on(approved_change(files, pending.input(), pending.policy_targets())).expect("the file can be read")
}

fn workspace(before: &str) -> MemoryFileSystem {
    MemoryFileSystem::new().with_file(PATH, before)
}

#[test]
fn a_preparation_of_some_other_call_is_refused_before_anything_is_decided() {
    let files = workspace("before\n");
    let root = root();
    let prepared = block_on(prepare_file_mutation_call(
        &registry(),
        &FileTargetPreparer::new(Arc::new(files)),
        &root,
        &call(&writing("after\n")),
    ))
    .expect("a change");
    let session = Session::new();

    let failure = admit_file_mutation(&call(&writing("something else\n")), prepared, &session.request(&root))
        .expect_err("the arguments are not the ones that were prepared");

    assert_eq!(failure.message(), "prepared file mutation no longer matches tool call");
}

#[test]
fn a_mode_that_asks_nothing_settles_the_change_without_reading_the_file() {
    let files = workspace("before\n");
    let session = Session::new().in_mode(PermissionMode::Yolo);

    let outcome = decided(admit(&files, &call(&writing("after\n")), &session).expect("admitted"));

    assert!(matches!(outcome, FileMutationPreflight::Allowed(_)));
}

#[test]
fn a_rule_that_allows_the_path_and_its_parent_settles_it_without_reading_the_file() {
    let files = workspace("before\n");
    let session = Session::new().ruled("write_file", "**", PermissionAction::Allow);

    let outcome = decided(admit(&files, &call(&writing("after\n")), &session).expect("admitted"));

    assert!(matches!(outcome, FileMutationPreflight::Allowed(_)));
}

#[test]
fn a_rule_that_refuses_the_path_is_the_whole_answer() {
    let files = workspace("before\n");
    let session = Session::new().ruled("write_file", "note.txt", PermissionAction::Deny);

    let outcome = decided(admit(&files, &call(&writing("after\n")), &session).expect("admitted"));

    let FileMutationPreflight::Denied(Some(rule)) = outcome else {
        panic!("the rule should refuse the write and be named: {outcome:?}");
    };
    assert_eq!(rule.rule(), "write_file: note.txt");
}

#[test]
fn an_unruled_change_is_shown_to_the_person_with_the_approval_it_would_take() {
    let files = workspace("before\n");
    let session = Session::new();
    let pending = held(admit(&files, &call(&writing("after\n")), &session).expect("admitted"));
    let change = read_after(&files, &pending);

    let outcome = pending
        .settle(&change, &session.request(&root()))
        .expect("the change can be shown");

    let FileMutationPreflight::Prompt(authorization) = outcome else {
        panic!("an unruled write is asked about")
    };
    assert_eq!(authorization.approval_intent(), Some(FileApprovalIntent::Mutation));
    assert!(authorization.grant_offer().is_some());
    assert_eq!(
        authorization
            .prepared()
            .expect("the mutation was prepared")
            .after_content(),
        "after\n"
    );
}

#[test]
fn with_nobody_to_ask_the_change_is_held_rather_than_refused() {
    let files = workspace("before\n");
    let session = Session::new().with_nobody_to_ask();
    let pending = held(admit(&files, &call(&writing("after\n")), &session).expect("admitted"));
    let change = read_after(&files, &pending);

    let outcome = pending
        .settle(&change, &session.request(&root()))
        .expect("the change can be shown");

    let FileMutationPreflight::PermissionRequired(authorization) = outcome else {
        panic!("there is nobody to answer")
    };
    assert_eq!(authorization.approval_intent(), Some(FileApprovalIntent::Mutation));
    assert!(authorization.grant_offer().is_none());
}

#[test]
fn writing_what_the_file_already_holds_is_not_worth_asking_about() {
    let files = workspace("before\n");
    let session = Session::new();
    let pending = held(admit(&files, &call(&writing("before\n")), &session).expect("admitted"));
    let change = read_after(&files, &pending);

    let outcome = pending
        .settle(&change, &session.request(&root()))
        .expect("the change can be shown");

    let FileMutationPreflight::Allowed(authorization) = outcome else {
        panic!("a write that changes nothing changes nothing")
    };
    assert!(authorization.prepared().expect("the mutation was prepared").is_noop());
}

#[test]
fn saying_the_file_already_matches_is_asked_about_when_reading_it_is() {
    let files = workspace("before\n");
    let session = Session::new().ruled("read_file", "note.txt", PermissionAction::Deny);
    let pending = held(admit(&files, &call(&writing("before\n")), &session).expect("admitted"));
    let change = read_after(&files, &pending);

    let outcome = pending
        .settle(&change, &session.request(&root()))
        .expect("the change can be shown");

    let FileMutationPreflight::Prompt(authorization) = outcome else {
        panic!("the disclosure is asked about")
    };
    assert_eq!(
        authorization.approval_intent(),
        Some(FileApprovalIntent::EqualityDisclosure)
    );
    assert!(authorization.read_disclosure_required());
}

#[test]
fn an_answer_this_session_already_gave_is_not_asked_again() {
    let files = workspace("before\n");
    let session = Session::new();
    let pending = held(admit(&files, &call(&writing("after\n")), &session).expect("admitted"));
    let change = read_after(&files, &pending);
    let asked = pending
        .settle(&change, &session.request(&root()))
        .expect("the change can be shown");
    let FileMutationPreflight::Prompt(authorization) = asked else {
        panic!("an unruled write is asked about")
    };
    let key = file_mutation_rule_key(authorization.prepared().expect("prepared")).expect("the identity fits");
    let answered = SessionPermissions::new()
        .apply(&ConfirmedRuleEvent::Set(SetRule {
            key,
            display_identity: trogonai_harness_permissions::session_state::DisplayIdentity::new(b"note.txt")
                .expect("a display identity"),
            decision: ConfirmedDecision::Allow,
            expected_generation: None,
        }))
        .applied()
        .expect("the answer was written down");

    let session = Session::new().remembering(answered);
    let pending = held(admit(&files, &call(&writing("after\n")), &session).expect("admitted"));
    let change = read_after(&files, &pending);
    let outcome = pending
        .settle(&change, &session.request(&root()))
        .expect("the change can be shown");

    assert!(matches!(outcome, FileMutationPreflight::Allowed(_)));
}

#[test]
fn an_answer_this_session_already_refused_is_not_asked_again_either() {
    let files = workspace("before\n");
    let session = Session::new();
    let pending = held(admit(&files, &call(&writing("after\n")), &session).expect("admitted"));
    let change = read_after(&files, &pending);
    let FileMutationPreflight::Prompt(authorization) = pending
        .settle(&change, &session.request(&root()))
        .expect("the change can be shown")
    else {
        panic!("an unruled write is asked about")
    };
    let key = file_mutation_rule_key(authorization.prepared().expect("prepared")).expect("the identity fits");
    let answered = SessionPermissions::new()
        .apply(&ConfirmedRuleEvent::Set(SetRule {
            key,
            display_identity: trogonai_harness_permissions::session_state::DisplayIdentity::new(b"note.txt")
                .expect("a display identity"),
            decision: ConfirmedDecision::Deny,
            expected_generation: None,
        }))
        .applied()
        .expect("the answer was written down");

    let session = Session::new().remembering(answered);
    let pending = held(admit(&files, &call(&writing("after\n")), &session).expect("admitted"));
    let change = read_after(&files, &pending);
    let outcome = pending
        .settle(&change, &session.request(&root()))
        .expect("the change can be shown");

    assert!(matches!(outcome, FileMutationPreflight::Denied(None)));
}

#[test]
fn preparing_an_identity_never_ends_in_a_question() {
    let files = workspace("before\n");
    let session = Session::new().preparing_an_identity();
    let pending = held(admit(&files, &call(&writing("after\n")), &session).expect("admitted"));
    let change = read_after(&files, &pending);

    let outcome = pending
        .settle(&change, &session.request(&root()))
        .expect("the change can be shown");

    let FileMutationPreflight::Allowed(authorization) = outcome else {
        panic!("an identity is prepared, not asked about")
    };
    assert!(authorization.prepared().is_some());
}

#[test]
fn a_change_nobody_can_be_asked_about_at_all_is_held_before_the_file_is_read() {
    let files = workspace("before\n");
    let session = Session::new()
        .ruled("read_file", "note.txt", PermissionAction::Deny)
        .with_nobody_to_ask();

    let outcome = decided(admit(&files, &call(&writing("after\n")), &session).expect("admitted"));

    let FileMutationPreflight::PermissionRequired(authorization) = outcome else {
        panic!("both questions have nobody to answer them")
    };
    assert!(authorization.read_disclosure_required());
    assert!(authorization.prepared().is_none());
}
