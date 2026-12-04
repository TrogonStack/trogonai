//! Unit tests for the `ask::task_contract_tool` module.

use std::rc::Rc;

use futures_executor::block_on;
use trogonai_harness_host::{ScriptedContractApprover, ScriptedContractChecker};
use trogonai_harness_types::contract::Baseline;
use trogonai_harness_types::{ContentHash, SessionId, ToolCallId};

use super::*;

fn checker(_root: PathBuf) -> Option<Arc<dyn ContractChecker>> {
    Some(Arc::new(ScriptedContractChecker::new().with_baseline(Baseline::new([
        ("tests/a.rs".to_owned(), ContentHash::of(b"a")),
    ]))))
}

fn context() -> ToolContext {
    ToolContext {
        host: trogonai_harness_host::memory::memory_host(trogonai_harness_host::memory::MemoryFileSystem::new()),
        session_id: SessionId::new("s").unwrap(),
        call_id: ToolCallId::new("c").unwrap(),
        mode: trogonai_harness_contracts::PermissionMode::Auto,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
        cancel: trogonai_harness_host::CancelToken::new(),
        trace_parent: None,
    }
}

fn person(answer: PermissionApprovalPromptResult) -> PersonPrompt {
    PersonPrompt {
        write: Rc::new(|_| Ok(PermissionPromptAvailability::Ready)),
        read: Rc::new(move || Box::pin(std::future::ready(Ok(answer)))),
    }
}

fn nobody_at_the_terminal() -> PersonPrompt {
    PersonPrompt {
        write: Rc::new(|_| Ok(PermissionPromptAvailability::Unavailable)),
        read: Rc::new(|| unreachable!("nobody is asked when nobody can answer")),
    }
}

fn proposal() -> Value {
    serde_json::json!({
        "action": "propose",
        "id": "fix",
        "goal": "the parser passes",
        "checks": [{"id": "tests", "run": ["cargo", "test"]}],
        "protect": ["tests/**"],
        "max_attempts": 3
    })
}

fn call(tool: &TaskContractTool, arguments: Value) -> Result<ToolOutcome, ToolError> {
    block_on(tool.call(arguments, &context()))
}

fn text(outcome: &ToolOutcome) -> String {
    format!("{outcome:?}")
}

#[test]
fn a_proposed_contract_is_inert_until_approved() {
    let slot = ContractSlot::default();
    let policy = Arc::new(ScriptedContractApprover::answering(Some(ApprovalDecision::Deny {
        reason: "checks must run cargo".to_owned(),
    })));
    let tool = TaskContractTool::new(
        slot.clone(),
        Some(checker),
        Some(nobody_at_the_terminal()),
        Some(policy.clone()),
    );

    let outcome = call(&tool, proposal()).unwrap();

    assert!(slot.current().is_none());
    assert!(text(&outcome).contains("checks must run cargo"));
    assert_eq!(policy.reviewed().len(), 1);
}

#[test]
fn an_approved_proposal_holds_the_run() {
    let slot = ContractSlot::default();
    let policy = Arc::new(ScriptedContractApprover::answering(Some(ApprovalDecision::Approve)));
    let tool = TaskContractTool::new(slot.clone(), Some(checker), None, Some(policy));

    let outcome = call(&tool, proposal()).unwrap();

    let held = slot.current().expect("the approved contract holds the run");
    assert_eq!(held.contract().id().as_str(), "fix");
    assert!(text(&outcome).contains("approval policy"));
}

#[test]
fn an_unanswered_approval_leaves_the_draft_inactive() {
    let slot = ContractSlot::default();
    let silent = Arc::new(ScriptedContractApprover::answering(None));
    let tool = TaskContractTool::new(slot.clone(), Some(checker), None, Some(silent));
    let outcome = call(&tool, proposal()).unwrap();
    assert!(slot.current().is_none());
    assert!(text(&outcome).contains("gave no answer"));

    let nobody = TaskContractTool::new(slot.clone(), Some(checker), Some(nobody_at_the_terminal()), None);
    let outcome = call(&nobody, proposal()).unwrap();
    assert!(slot.current().is_none());
    assert!(text(&outcome).contains("nobody can approve"));
}

#[test]
fn a_person_who_declines_is_final_even_with_an_approval_policy() {
    let slot = ContractSlot::default();
    let policy = Arc::new(ScriptedContractApprover::answering(Some(ApprovalDecision::Approve)));
    let tool = TaskContractTool::new(
        slot.clone(),
        Some(checker),
        Some(person(PermissionApprovalPromptResult::Deny)),
        Some(policy.clone()),
    );

    call(&tool, proposal()).unwrap();

    assert!(slot.current().is_none());
    assert!(policy.reviewed().is_empty(), "a person's no is not appealed");
}

#[test]
fn the_model_can_add_a_check_to_an_active_contract() {
    let slot = ContractSlot::default();
    let tool = TaskContractTool::new(
        slot.clone(),
        Some(checker),
        Some(person(PermissionApprovalPromptResult::Approve)),
        None,
    );
    call(&tool, proposal()).unwrap();

    call(
        &tool,
        serde_json::json!({"action": "add_check", "id": "lint", "run": ["cargo", "clippy"]}),
    )
    .unwrap();
    call(
        &tool,
        serde_json::json!({"action": "protect", "patterns": ["Cargo.lock"]}),
    )
    .unwrap();

    let contract = slot.current().unwrap().contract();
    assert_eq!(contract.checks().len(), 2);
    assert_eq!(contract.protected().len(), 2);
}

#[test]
fn the_model_cannot_loosen_an_active_contract() {
    let slot = ContractSlot::default();
    let tool = TaskContractTool::new(
        slot.clone(),
        Some(checker),
        Some(person(PermissionApprovalPromptResult::Approve)),
        None,
    );
    call(&tool, proposal()).unwrap();
    let duplicate = call(
        &tool,
        serde_json::json!({"action": "add_check", "id": "tests", "run": ["true"]}),
    );
    assert!(matches!(duplicate, Err(ToolError::InvalidArguments(_))));
    assert_eq!(slot.current().unwrap().contract().checks().len(), 1);
}

#[test]
fn tightening_without_a_contract_is_a_result_the_model_can_correct() {
    let tool = TaskContractTool::new(ContractSlot::default(), Some(checker), None, None);
    assert!(matches!(
        call(&tool, serde_json::json!({"action": "protect", "patterns": ["x"]})),
        Err(ToolError::InvalidArguments(_))
    ));
}

#[test]
fn the_tool_is_not_offered_without_a_checker() {
    let host = trogonai_harness_host::memory::memory_host(trogonai_harness_host::memory::MemoryFileSystem::new());
    assert!(!TaskContractTool::new(ContractSlot::default(), None, None, None).is_available(&host));
    assert!(TaskContractTool::new(ContractSlot::default(), Some(checker), None, None).is_available(&host));
}

#[test]
fn the_tool_is_not_registered_without_a_checker() {
    assert!(TaskContractTool::offered(ContractSlot::default(), None, None, None).is_none());
    assert!(TaskContractTool::offered(ContractSlot::default(), Some(checker), None, None).is_some());
}

#[test]
fn only_view_reads_without_changing_anything() {
    let tool = TaskContractTool::new(ContractSlot::default(), Some(checker), None, None);
    assert!(tool.call_reads_only(&serde_json::json!({"action": "view"})));
    assert!(!tool.call_reads_only(&proposal()));
}

#[test]
fn schema_serializes_to_the_bytes_the_json_macro_produced() {
    assert_eq!(
        serde_json::to_string(&schema()).unwrap(),
        r#"{"type":"object","properties":{"action":{"type":"string","enum":["view","propose","add_check","protect"],"description":"view: show the contract in force. propose: draft a contract for approval. add_check / protect: make the active contract stricter."},"id":{"type":"string","description":"propose: the contract's name (optional). add_check: the new check's name."},"goal":{"type":"string","description":"propose: what done means, in a sentence or two."},"checks":{"type":"array","description":"propose: the acceptance checks, run in order from the workspace root.","items":{"type":"object","properties":{"id":{"type":"string"},"run":{"type":"array","items":{"type":"string"},"description":"The command as a list of words, never a shell string."},"timeout_secs":{"type":"integer"}},"required":["id","run"]}},"run":{"type":"array","items":{"type":"string"},"description":"add_check: the command as a list of words."},"timeout_secs":{"type":"integer","description":"add_check: seconds before the check counts as timed out."},"protect":{"type":"array","items":{"type":"string"},"description":"propose: workspace-relative globs of files the checks read, which must not change."},"patterns":{"type":"array","items":{"type":"string"},"description":"protect: more workspace-relative globs to protect."},"max_attempts":{"type":"integer","description":"propose: how many times you may claim to be done (default 3)."}},"required":["action"]}"#
    );
}
