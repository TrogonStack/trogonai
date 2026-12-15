#![allow(clippy::expect_used, clippy::panic)]

//! Putting a change to a file to a person, and what their answer lets it do.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::mutation::{FileApprovalIntent, MutationInput, MutationOperation};
use trogonai_harness_contracts::{
    DenialReason, FileMutationTool, PermissionAction, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError,
    ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_permissions::grant::SessionGrant;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::prompt::{PromptAnswer, PromptResponse};
use trogonai_harness_permissions::prompter::{PromptFailed, Prompter};
use trogonai_harness_permissions::request::PermissionRequest;
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_text::FileReview;
use trogonai_harness_tooling::command_admission::{
    HumanApprovalProvenance, PermissionOutcome, PermissionRequirement, ToolExecutionAuthority,
};
use trogonai_harness_tooling::mutation::FileExecutionAuthorization;
use trogonai_harness_tooling::mutation_admission::FileMutationPreflight;
use trogonai_harness_tooling::{
    FILE_MUTATION_LABEL, FileMutationAdmission, FileMutationRequest, FileMutationVerdict, MutationPromptError,
    Registry, UnaskableMutationError, admit_file_mutation, approved_change, file_mutation_outcome_asking,
    file_mutation_permission_request, prepare_file_mutation_call,
};
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::WorkspaceRoot;

/// The tool whose calls are changes to a file.
struct Writing {
    spec: ToolSpec,
}

#[async_trait(?Send)]
impl Tool for Writing {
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

impl FileMutationTool for Writing {
    fn mutation_input(&self, arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        let text = |field: &str| {
            arguments
                .get(field)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| ToolError::InvalidArguments(format!("{field} is required")))
        };
        Ok(MutationInput::Write {
            path: text("path")?,
            content: text("content")?,
        })
    }
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    registry
        .register(Arc::new(Writing {
            spec: ToolSpec {
                name: ToolName::new("write_file").expect("a static tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                risk: ToolRisk::Irreversible,
                permission_target: PermissionTarget::PathCreateParent,
                permission_category: None,
            },
        }) as Arc<dyn Tool>)
        .expect("a distinct name");
    registry
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/ws").expect("an absolute root")
}

fn writing(path: &str, content: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        ToolName::new("write_file").expect("a static tool name"),
        serde_json::json!({ "path": path, "content": content }).to_string(),
    )
}

/// What the person was shown, kept apart from the change it describes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Shown {
    label: String,
    operation: MutationOperation,
    intent: FileApprovalIntent,
    path: String,
    saw_the_change_itself: bool,
    offered: Vec<SessionGrant>,
}

/// What a transport answers, without having anything to draw on.
#[derive(Debug, Clone)]
enum Answer {
    Says(PromptAnswer),
    Noting(PromptAnswer, &'static str),
    Unavailable,
    Broken(&'static str),
}

/// A transport that answers what it was built with and remembers the question.
struct Asked {
    answer: Answer,
    shown: Mutex<Option<Shown>>,
}

impl Asked {
    fn answering(answer: Answer) -> Self {
        Self {
            answer,
            shown: Mutex::new(None),
        }
    }

    fn question(&self) -> Option<Shown> {
        self.shown.lock().expect("no test panics here").clone()
    }
}

#[async_trait(?Send)]
impl Prompter for Asked {
    async fn request(
        &self,
        request: PermissionRequest,
        _call: &ToolCall,
        review: Option<&FileReview<'_>>,
        grant_offer: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailed> {
        let file = request.file().expect("a change is asked about as one");
        *self.shown.lock().expect("no test panics here") = Some(Shown {
            label: request.label().to_owned(),
            operation: file.operation(),
            intent: file.intent(),
            path: file.preview().path().as_str().to_owned(),
            saw_the_change_itself: review.is_some(),
            offered: grant_offer.to_vec(),
        });
        match self.answer {
            Answer::Says(answer) => Ok(PromptResponse::new(answer, None)),
            Answer::Noting(answer, note) => Ok(PromptResponse::new(answer, Some(note.to_owned()))),
            Answer::Unavailable => Err(PromptFailed::Unavailable),
            Answer::Broken(reason) => Err(PromptFailed::Broken(reason.to_owned())),
        }
    }
}

/// Everything one change is judged against.
struct Setup {
    files: MemoryFileSystem,
    rules: PermissionRuleSet,
    mode: PermissionMode,
    can_prompt: bool,
    prepare_permission_identity: bool,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            files: MemoryFileSystem::new().with_file("/ws/note.txt", "before\n"),
            rules: PermissionRuleSet::new(Vec::new()),
            mode: PermissionMode::Ask,
            can_prompt: true,
            prepare_permission_identity: false,
        }
    }
}

impl Setup {
    fn ruled(mut self, permission: &str, pattern: &str, action: PermissionAction) -> Self {
        self.rules = PermissionRuleSet::new(vec![PermissionRule::new(permission, pattern, action)]);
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

    const fn only_naming_the_call(mut self) -> Self {
        self.prepare_permission_identity = true;
        self
    }
}

/// How far admission got with one change, kept alive by the file it borrows.
struct Judged {
    preflight: FileMutationPreflight<'static>,
}

/// Runs admission over one change and hands back what it settled on.
///
/// The prepared change borrows the bytes that were read, so those bytes are
/// leaked for the length of the test rather than threaded through every
/// assertion.
fn admit(setup: &Setup, call: &ToolCall) -> Judged {
    let registry = registry();
    let root = root();
    let request = FileMutationRequest {
        root: &root,
        mode: setup.mode,
        rules: &setup.rules,
        session_grants: &Default::default(),
        local_grants: &Default::default(),
        can_prompt: setup.can_prompt,
        session_state: None,
        prepare_permission_identity: setup.prepare_permission_identity,
    };
    let prepared = block_on(prepare_file_mutation_call(
        &registry,
        &FileTargetPreparer::new(Arc::new(setup.files.clone())),
        &root,
        call,
    ))
    .expect("the call is a change to a file");

    let preflight = match admit_file_mutation(call, prepared, &request).expect("an admissible call") {
        FileMutationAdmission::Decided(preflight) => preflight,
        FileMutationAdmission::Pending(pending) => {
            let change = Box::leak(Box::new(
                block_on(approved_change(&setup.files, pending.input(), pending.policy_targets()))
                    .expect("the file can be read"),
            ));
            pending.settle(change, &request).expect("the change can be shown")
        }
    };
    Judged { preflight }
}

/// The authorization one change came back as, whichever arm it came back in.
fn authorization(judged: Judged) -> FileExecutionAuthorization<'static> {
    match judged.preflight {
        FileMutationPreflight::Allowed(authorization)
        | FileMutationPreflight::Prompt(authorization)
        | FileMutationPreflight::PermissionRequired(authorization) => authorization,
        FileMutationPreflight::Denied(_) => panic!("this change was not denied"),
    }
}

/// The change a person still has to answer about.
fn to_ask_about(setup: &Setup) -> FileMutationVerdict<'static> {
    FileMutationVerdict::Prompt(authorization(admit(setup, &writing("note.txt", "after\n"))))
}

/// Asks about one change and reports what it may then do.
fn ask(
    verdict: FileMutationVerdict<'static>,
    prompter: Option<&dyn Prompter>,
) -> Result<PermissionOutcome<'static>, MutationPromptError> {
    block_on(file_mutation_outcome_asking(
        verdict,
        prompter,
        &writing("note.txt", "after\n"),
        7,
    ))
}

/// The path a change was admitted for, read back off the authority it carries.
fn admitted_path(outcome: &PermissionOutcome<'_>) -> String {
    let Some(ToolExecutionAuthority::FileMutation(authorization)) = outcome.execution_authority() else {
        panic!("a change to a file is admitted as one");
    };
    authorization.policy_targets().canonical_target_path().to_owned()
}

#[test]
fn a_change_nobody_can_be_asked_about_waits_on_an_approval() {
    let outcome = ask(to_ask_about(&Setup::default()), None).expect("an outcome");

    assert!(outcome.is_denied());
    assert_eq!(outcome.denial_reason(), Some(DenialReason::PermissionRequired));
    assert!(matches!(
        outcome,
        PermissionOutcome::Refused {
            requirement: Some(PermissionRequirement::ApprovalRequired),
            ..
        }
    ));
}

#[test]
fn a_change_a_rule_asks_about_waits_on_that_rule_even_with_nobody_to_ask() {
    let setup = Setup::default().ruled("write_file", "note.txt", PermissionAction::Ask);

    let outcome = ask(to_ask_about(&setup), None).expect("an outcome");

    assert!(matches!(
        outcome,
        PermissionOutcome::Refused {
            requirement: Some(PermissionRequirement::ConfiguredRule),
            ..
        }
    ));
}

#[test]
fn a_transport_that_cannot_show_anything_is_the_same_as_having_none() {
    let prompter = Asked::answering(Answer::Unavailable);

    let outcome = ask(to_ask_about(&Setup::default()), Some(&prompter)).expect("an outcome");

    assert!(matches!(
        outcome,
        PermissionOutcome::Refused {
            denial: DenialReason::PermissionRequired,
            requirement: Some(PermissionRequirement::ApprovalRequired),
            ..
        }
    ));
}

#[test]
fn a_transport_that_broke_is_not_an_answer() {
    let prompter = Asked::answering(Answer::Broken("the editor went away"));

    let failed = ask(to_ask_about(&Setup::default()), Some(&prompter));

    assert_eq!(
        failed.err(),
        Some(MutationPromptError::Broken("the editor went away".to_owned()))
    );
}

#[test]
fn a_person_who_allows_the_change_once_says_so_for_this_call_only() {
    let prompter = Asked::answering(Answer::Says(PromptAnswer::Once));

    let outcome = ask(to_ask_about(&Setup::default()), Some(&prompter)).expect("an outcome");

    assert!(!outcome.is_denied());
    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Once);
}

#[test]
fn a_person_who_allows_the_change_always_says_so_durably() {
    let prompter = Asked::answering(Answer::Says(PromptAnswer::Always));

    let outcome = ask(to_ask_about(&Setup::default()), Some(&prompter)).expect("an outcome");

    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Always);
}

#[test]
fn a_person_who_refuses_is_the_reason_the_change_is_refused() {
    let prompter = Asked::answering(Answer::Says(PromptAnswer::Deny));

    let outcome = ask(to_ask_about(&Setup::default()), Some(&prompter)).expect("an outcome");

    assert_eq!(outcome.denial_reason(), Some(DenialReason::UserDenied));
    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::None);
}

#[test]
fn a_note_typed_beside_an_approval_comes_back_with_it() {
    let prompter = Asked::answering(Answer::Noting(PromptAnswer::Once, "keep the header"));

    let outcome = ask(to_ask_about(&Setup::default()), Some(&prompter)).expect("an outcome");

    assert_eq!(outcome.feedback(), Some("keep the header"));
}

#[test]
fn a_note_typed_beside_a_refusal_comes_back_with_it() {
    let prompter = Asked::answering(Answer::Noting(PromptAnswer::Deny, "write the other file"));

    let outcome = ask(to_ask_about(&Setup::default()), Some(&prompter)).expect("an outcome");

    assert_eq!(outcome.feedback(), Some("write the other file"));
}

#[test]
fn the_question_names_the_change_the_tool_asked_for() {
    let prompter = Asked::answering(Answer::Says(PromptAnswer::Once));

    ask(to_ask_about(&Setup::default()), Some(&prompter)).expect("an outcome");

    let shown = prompter.question().expect("the person was asked");
    assert_eq!(shown.label, "write_file note.txt");
    assert_eq!(shown.operation, MutationOperation::Write);
    assert_eq!(shown.intent, FileApprovalIntent::Mutation);
    assert_eq!(shown.path, "note.txt");
}

#[test]
fn the_person_is_shown_the_change_itself_and_not_only_a_few_rows_of_it() {
    let prompter = Asked::answering(Answer::Says(PromptAnswer::Once));

    ask(to_ask_about(&Setup::default()), Some(&prompter)).expect("an outcome");

    assert!(prompter.question().expect("the person was asked").saw_the_change_itself);
}

#[test]
fn the_question_offers_exactly_the_approval_the_change_would_be_remembered_by() {
    let prompter = Asked::answering(Answer::Says(PromptAnswer::Always));
    let verdict = to_ask_about(&Setup::default());
    let FileMutationVerdict::Prompt(authorization) = &verdict else {
        panic!("this change is one to ask about");
    };
    let offered = authorization
        .grant_offer()
        .expect("an approval to offer")
        .grants()
        .to_vec();

    ask(verdict, Some(&prompter)).expect("an outcome");

    assert_eq!(prompter.question().expect("the person was asked").offered, offered);
    assert!(!offered.is_empty(), "an approval covers something");
}

#[test]
fn a_change_a_person_allowed_is_the_change_they_were_shown() {
    let prompter = Asked::answering(Answer::Says(PromptAnswer::Once));

    let outcome = ask(to_ask_about(&Setup::default()), Some(&prompter)).expect("an outcome");

    assert_eq!(admitted_path(&outcome), "/ws/note.txt");
    assert_eq!(prompter.question().expect("the person was asked").path, "note.txt");
}

#[test]
fn a_change_that_is_already_settled_is_not_put_to_anybody() {
    let prompter = Asked::answering(Answer::Says(PromptAnswer::Deny));
    let settled = FileMutationVerdict::Settled(PermissionOutcome::refused(DenialReason::PolicyDenied));

    let outcome = ask(settled, Some(&prompter)).expect("an outcome");

    assert_eq!(outcome.denial_reason(), Some(DenialReason::PolicyDenied));
    assert_eq!(prompter.question(), None, "nobody was asked");
}

#[test]
fn a_change_nobody_has_read_off_the_filesystem_is_not_one_to_ask_about() {
    let setup = Setup::default().in_mode(PermissionMode::Yolo);
    let authorization = authorization(admit(&setup, &writing("note.txt", "after\n")));

    let refused = file_mutation_permission_request(1, FILE_MUTATION_LABEL, &authorization);

    assert_eq!(refused.err(), Some(UnaskableMutationError::NotPrepared));
}

#[test]
fn a_change_with_no_approval_to_offer_is_not_one_to_ask_about() {
    let setup = Setup::default().with_nobody_to_ask();
    let authorization = authorization(admit(&setup, &writing("note.txt", "after\n")));

    let refused = file_mutation_permission_request(1, FILE_MUTATION_LABEL, &authorization);

    assert!(authorization.prepared().is_some(), "the change was read");
    assert_eq!(refused.err(), Some(UnaskableMutationError::NoGrantOffer));
}

#[test]
fn a_change_that_does_not_say_what_an_approval_permits_is_not_one_to_ask_about() {
    let setup = Setup::default().only_naming_the_call();
    let authorization = authorization(admit(&setup, &writing("note.txt", "after\n")));

    let refused = file_mutation_permission_request(1, FILE_MUTATION_LABEL, &authorization);

    assert!(authorization.prepared().is_some(), "the change was read");
    assert_eq!(refused.err(), Some(UnaskableMutationError::NoApprovalIntent));
}

#[test]
fn the_question_is_the_one_it_was_given_a_number_for() {
    let authorization = authorization(admit(&Setup::default(), &writing("note.txt", "after\n")));

    let request = file_mutation_permission_request(11, FILE_MUTATION_LABEL, &authorization).expect("a question");

    assert_eq!(request.id(), 11);
    assert!(request.file_footprint().is_some(), "it is about a change");
}
