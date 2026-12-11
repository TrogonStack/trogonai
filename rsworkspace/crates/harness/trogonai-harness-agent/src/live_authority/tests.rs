use std::path::Path;
use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::PermissionTarget;
use trogonai_harness_tooling::command_admission::PermissionRequirement;
use trogonai_harness_types::ToolName;
use trogonai_harness_types::id::ToolCallId;

use trogonai_harness_contracts::mutation::{
    FileIdentity, FileKind, FileTargetDisposition, MutationInput, PathSpan, PermissionTargetKind,
    PolicyEvaluatedFileTargets, ResolvedFileMutationTargets, ResolvedPermissionTarget, TraversalAnchor,
    TraversalDirectory, TraversalScope, TraversalState,
};
use trogonai_harness_permissions::{SessionGrant, authorize_prepared, structured_file_grant_offer};
use trogonai_harness_tooling::mutation::FileExecutionAuthorization;

use super::*;
use crate::tool_contracts::LiveToolAuthority;

/// An authority that answers the same way and remembers being asked.
struct Asked {
    seen: Mutex<Vec<(String, PermissionTarget)>>,
}

impl Asked {
    fn new() -> Self {
        Self {
            seen: Mutex::new(Vec::new()),
        }
    }

    fn seen(&self) -> Vec<(String, PermissionTarget)> {
        self.seen.lock().expect("no test holds this twice").clone()
    }
}

#[async_trait(?Send)]
impl LiveToolAuthorityProvider for Asked {
    async fn resolve(
        &self,
        _call: &ToolCall,
        _workspace_root: &WorkspaceRoot,
        target: &str,
        target_kind: PermissionTarget,
    ) -> Result<ResolvedLiveToolAuthority, AuthorityUnreadableError> {
        self.seen
            .lock()
            .expect("no test holds this twice")
            .push((target.to_owned(), target_kind));
        Ok(resolved(LiveToolAuthorityDecision::Allow))
    }
}

fn call(name: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        ToolName::new(name).expect("a static tool name"),
        "{}".to_owned(),
    )
}

fn read(provider: &Asked, identity: &CallPermissionIdentity, target: &str) {
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let call = call("read_file");
    block_on(resolve_live_authority(
        provider,
        LiveAuthorityRequest {
            call: &call,
            identity,
            workspace_root: &root,
            target,
        },
    ))
    .expect("the test's provider always answers");
}

#[test]
fn a_call_that_runs_a_command_is_read_under_command_authority() {
    let provider = Asked::new();
    read(&provider, &CallPermissionIdentity::Command, "/w");
    assert_eq!(provider.seen(), vec![("/w".to_owned(), PermissionTarget::CommandCwd)]);
}

#[test]
fn any_other_call_is_read_under_the_target_its_tool_declares() {
    let provider = Asked::new();
    read(
        &provider,
        &CallPermissionIdentity::Named {
            name: ToolName::new("read_file").expect("a static tool name"),
            target: PermissionTarget::PathExisting,
            category: None,
        },
        "/w/note.txt",
    );
    assert_eq!(
        provider.seen(),
        vec![("/w/note.txt".to_owned(), PermissionTarget::PathExisting)]
    );
}

fn resolved(decision: LiveToolAuthorityDecision) -> ResolvedLiveToolAuthority {
    ResolvedLiveToolAuthority {
        authority: LiveToolAuthority::new(1, "root", PermissionMode::Yolo),
        decision,
    }
}

#[test]
fn an_authority_nobody_could_read_refuses_like_one_that_said_no() {
    assert!(resolved(LiveToolAuthorityDecision::Unavailable).rejects_execution());
    assert!(resolved(LiveToolAuthorityDecision::Deny).rejects_execution());
    assert!(!resolved(LiveToolAuthorityDecision::Allow).rejects_execution());
    assert!(
        !resolved(LiveToolAuthorityDecision::Ask).rejects_execution(),
        "an action still worth asking about has not been refused"
    );
}

#[test]
fn only_an_unreadable_authority_is_unavailable() {
    assert!(resolved(LiveToolAuthorityDecision::Unavailable).is_unavailable());
    assert!(!resolved(LiveToolAuthorityDecision::Deny).is_unavailable());
}

#[test]
fn a_refusal_keeps_what_the_call_would_still_need() {
    let refused = PermissionOutcome::Refused {
        denial: DenialReason::UserDenied,
        requirement: Some(PermissionRequirement::ApprovalRequired),
        tool_failure: Some("no".to_owned()),
        feedback: Some("not this one".to_owned()),
        auto_review: None,
        rule: None,
    };
    let PermissionOutcome::Refused {
        denial,
        requirement,
        tool_failure,
        feedback,
        ..
    } = reject_for_live_authority(refused)
    else {
        panic!("the live authority refuses");
    };
    assert_eq!(denial, DenialReason::PolicyDenied);
    assert_eq!(requirement, Some(PermissionRequirement::ApprovalRequired));
    assert_eq!(tool_failure.as_deref(), Some("no"));
    assert!(
        feedback.is_none(),
        "what a person typed answered a question the authority has overruled"
    );
}

#[test]
fn an_allowed_action_is_not_refused_by_its_authority() {
    for decision in [LiveToolAuthorityDecision::Allow, LiveToolAuthorityDecision::Ask] {
        assert_eq!(LiveAuthorityRefusal::of(&resolved(decision)), None);
    }
}

#[test]
fn a_refusal_says_the_same_thing_to_the_trace_and_to_the_model() {
    let denied =
        LiveAuthorityRefusal::of(&resolved(LiveToolAuthorityDecision::Deny)).expect("a denied action is refused");
    assert_eq!(denied.outcome(), "denied");
    assert_eq!(denied.not_executed().label(), "live_authority_denied");

    let unavailable = LiveAuthorityRefusal::of(&resolved(LiveToolAuthorityDecision::Unavailable))
        .expect("an unreadable authority refuses");
    assert_eq!(unavailable.outcome(), "unavailable");
    assert_eq!(unavailable.not_executed().label(), "live_authority_unavailable");
}

fn grants(names: &[&str]) -> SessionGrants {
    let mut held = SessionGrants::new();
    for name in names {
        held.allow(SessionGrant::new(*name, "**"));
    }
    held
}

#[test]
fn without_a_live_authority_an_action_is_decided_against_the_turn() {
    let held = grants(&["read_file"]);
    let authority = ActionAuthority::of(None, PermissionMode::Auto, &held);
    assert_eq!(authority.permission_mode, PermissionMode::Auto);
    assert_eq!(authority.grants.grants().len(), 1);
}

#[test]
fn a_live_authority_supplies_both_the_mode_and_the_grants() {
    let mut live = resolved(LiveToolAuthorityDecision::Allow);
    live.authority.permission_mode = PermissionMode::Yolo;
    let session = grants(&["read_file", "write_file"]);
    let authority = ActionAuthority::of(Some(&live), PermissionMode::Auto, &session);
    assert_eq!(authority.permission_mode, PermissionMode::Yolo);
    assert!(authority.grants.is_empty(), "the session's grants are not the child's");
}

#[test]
fn an_answer_given_under_the_authority_still_in_force_stands() {
    assert_eq!(
        AuthorityRevalidation::of(&resolved(LiveToolAuthorityDecision::Allow), 1),
        AuthorityRevalidation::Stands
    );
}

#[test]
fn an_authority_that_moved_on_makes_the_answer_be_asked_for_again() {
    assert_eq!(
        AuthorityRevalidation::of(&resolved(LiveToolAuthorityDecision::Allow), 7),
        AuthorityRevalidation::AskAgain
    );
}

#[test]
fn an_authority_nobody_can_read_any_more_refuses_the_answer_it_gave() {
    assert_eq!(
        AuthorityRevalidation::of(&resolved(LiveToolAuthorityDecision::Unavailable), 1),
        AuthorityRevalidation::Refused
    );
}

#[test]
fn an_unreadable_authority_of_a_later_generation_is_still_asked_again() {
    assert_eq!(
        AuthorityRevalidation::of(&resolved(LiveToolAuthorityDecision::Unavailable), 9),
        AuthorityRevalidation::AskAgain
    );
}

#[test]
fn an_answer_of_just_this_once_survives_every_later_reading() {
    let mut approval = ExactApproval::of(HumanApprovalProvenance::Once);
    approval.revalidated(HumanApprovalProvenance::None);
    assert_eq!(approval.provenance(), HumanApprovalProvenance::Once);
}

#[test]
fn any_other_answer_is_replaced_by_what_the_revalidation_returned() {
    let mut approval = ExactApproval::of(HumanApprovalProvenance::None);
    approval.revalidated(HumanApprovalProvenance::Always);
    assert_eq!(approval.provenance(), HumanApprovalProvenance::Always);
}

const MUTATION_PATH: &str = "/workspace/parent/note.txt";

fn mutation_directory(inode: u64) -> FileIdentity {
    FileIdentity {
        birth: trogonai_harness_types::FileBirth::Unreported,
        device: 1,
        inode,
        kind: FileKind::Directory,
    }
}

/// The proof for [`MUTATION_PATH`], every target allowed.
fn mutation_proof() -> PolicyEvaluatedFileTargets {
    let anchor = TraversalAnchor {
        scope: TraversalScope::Workspace,
        path_end: "/workspace".len(),
        identity: mutation_directory(10),
        relative_components: vec![
            PathSpan {
                start: "/workspace/".len(),
                end: "/workspace/parent".len(),
            },
            PathSpan {
                start: "/workspace/parent/".len(),
                end: MUTATION_PATH.len(),
            },
        ],
    };
    let traversal = vec![TraversalDirectory {
        component_index: 0,
        path_end: "/workspace/parent".len(),
        state: TraversalState::Existing(mutation_directory(11)),
    }];
    let items = vec![
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Target,
            disposition: FileTargetDisposition::TargetEntry,
            path_end: MUTATION_PATH.len(),
            expected_identity: None,
        },
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Parent,
            disposition: FileTargetDisposition::ExistingParent,
            path_end: "/workspace/parent".len(),
            expected_identity: Some(mutation_directory(11)),
        },
    ];
    authorize_prepared(
        ResolvedFileMutationTargets::new(MUTATION_PATH, anchor, traversal, items)
            .expect("the proof describes the path it names"),
    )
}

/// A file mutation carrying the one approval it can be answered with.
fn frozen_mutation() -> ToolExecutionAuthority<'static> {
    let targets = mutation_proof();
    let offer = structured_file_grant_offer(
        Some(Path::new("/workspace")),
        &ToolName::new("write_file").expect("static tool name"),
        &targets,
    )
    .expect("the workspace covers every target");
    ToolExecutionAuthority::FileMutation(Box::new(
        FileExecutionAuthorization::new(
            MutationInput::Write {
                path: MUTATION_PATH.to_owned(),
                content: "after\n".to_owned(),
            },
            targets,
        )
        .with_grant_offer(offer),
    ))
}

fn offered_grants() -> Vec<SessionGrant> {
    let ToolExecutionAuthority::FileMutation(mutation) = frozen_mutation() else {
        unreachable!("the fixture is a file mutation")
    };
    mutation
        .grant_offer()
        .expect("the fixture carries an offer")
        .grants()
        .to_vec()
}

struct RootMode(PermissionMode);

impl RootPermissionModeSnapshot for RootMode {
    fn snapshot_root_permission_mode(&self) -> PermissionMode {
        self.0
    }
}

#[test]
fn a_missing_root_snapshot_has_no_live_mode() {
    assert_eq!(snapshot_root_permission_mode(None), None);
}

#[test]
fn a_root_snapshot_is_read_when_present() {
    assert_eq!(
        snapshot_root_permission_mode(Some(&RootMode(PermissionMode::Auto))),
        Some(PermissionMode::Auto)
    );
}

#[test]
fn a_one_time_file_mutation_runs_under_the_grants_it_was_frozen_with() {
    let held = SessionGrants::new();
    let action = ActionAuthority::of(None, PermissionMode::Auto, &held);

    let running = ExecutionGrants::of(&action, &frozen_mutation(), HumanApprovalProvenance::Once);

    assert_eq!(running.grants().grants(), offered_grants());
    assert!(held.is_empty());
}

#[test]
fn an_answer_that_outlives_the_call_widens_nothing_for_it() {
    let held = SessionGrants::new();
    let action = ActionAuthority::of(None, PermissionMode::Auto, &held);

    let running = ExecutionGrants::of(&action, &frozen_mutation(), HumanApprovalProvenance::Always);

    assert!(running.grants().is_empty());
}

#[test]
fn a_one_time_answer_on_a_call_that_changes_nothing_widens_nothing() {
    let held = SessionGrants::new();
    let action = ActionAuthority::of(None, PermissionMode::Auto, &held);

    let running = ExecutionGrants::of(
        &action,
        &ToolExecutionAuthority::Ordinary,
        HumanApprovalProvenance::Once,
    );

    assert!(running.grants().is_empty());
}

#[test]
fn an_offer_the_session_already_holds_widens_nothing() {
    let mut held = SessionGrants::new();
    for grant in offered_grants() {
        held.allow(grant);
    }
    let before = held.grants().len();
    let action = ActionAuthority::of(None, PermissionMode::Auto, &held);

    let running = ExecutionGrants::of(&action, &frozen_mutation(), HumanApprovalProvenance::Once);

    assert_eq!(running.grants().grants().len(), before);
}
