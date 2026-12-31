use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use trogon_decider::Evolve;
use trogon_decider::testing::TestCase;

use super::*;
use crate::board::{AccessContext, Permission, Principal};
use crate::issue::IssueStatus;
use crate::workflow::{Workflow, WorkflowIntent, WorkflowUsage};
use crate::workflow_step::{WorkflowBaseStatus, WorkflowStepId};

fn at(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value).unwrap().with_timezone(&Utc)
}

fn rule() -> AutomationRule {
    AutomationRule {
        id: GITHUB_AUTOMATION_RULE_ID.into(),
        enabled: true,
        integration_id: "app".into(),
        repository_id: RepositoryId::new(42).unwrap(),
        allowed_base_branch: "main".into(),
        required_approvals: 0,
        draft_target: WorkflowTarget::new(IssueStatus::InProgress, Some("wfs_implementing".into())),
        review_target: WorkflowTarget::new(IssueStatus::InReview, Some("wfs_review".into())),
        merge_target: WorkflowTarget::new(IssueStatus::Done, Some("wfs_custom-done".into())),
        revision: 1,
    }
}

fn link() -> IssueLink {
    IssueLink {
        issue_id: "issue-1".into(),
        repository_id: RepositoryId::new(42).unwrap(),
        pull_number: PullRequestNumber::new(7).unwrap(),
        role: IssueLinkRole::Closing,
        confirmed: true,
        confirmed_by: MaintainerAuthority {
            principal: Principal::Person("maintainer".to_owned().try_into().unwrap()),
            groups: BTreeSet::new(),
            role_cap: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
            actor: "person:maintainer".into(),
        },
        confirmed_at_ms: 1,
        rule_version: 1,
        revision: 1,
        manual_override: false,
        completion_operation_id: None,
    }
}

fn observation(trigger: AutomationTransition) -> PullRequestObservation {
    PullRequestObservation {
        repository_id: RepositoryId::new(42).unwrap(),
        number: PullRequestNumber::new(7).unwrap(),
        state: "open".into(),
        draft: false,
        merged: false,
        base_branch: "main".into(),
        head_sha: "head-1".into(),
        merge_commit_sha: None,
        updated_at: at("2026-12-02T09:00:00Z"),
        trigger,
        delivery_id: "delivery-1".into(),
    }
}

fn context(access: AutomationAccess) -> EvaluationContext {
    let link = link();
    let mut workflow = Workflow::default();
    for (id, name, base_status, position) in [
        ("wfs_implementing", "Implementing", WorkflowBaseStatus::InProgress, 3),
        ("wfs_review", "Review", WorkflowBaseStatus::InReview, 4),
        ("wfs_custom-done", "Done custom", WorkflowBaseStatus::Done, 5),
    ] {
        workflow = workflow
            .decide(
                workflow.revision,
                WorkflowIntent::CreateStep {
                    step_id: WorkflowStepId::parse(id).unwrap(),
                    name: name.into(),
                    base_status,
                    position: Some(position),
                    make_default: false,
                },
                WorkflowUsage::default(),
            )
            .unwrap()
            .workflow;
    }
    EvaluationContext {
        issues: BTreeMap::from([(
            link.issue_id.clone(),
            IssueAutomationFacts {
                issue_id: link.issue_id.clone(),
                revision: 3,
                status: IssueStatus::InProgress,
                workflow_step_id: Some(WorkflowStepId::parse("wfs_in-progress").unwrap()),
                assignees: BTreeSet::new(),
                channel: "eng".into(),
            },
        )]),
        access: BTreeMap::from([(link.issue_id.clone(), access)]),
        maintainer_access: BTreeMap::from([(link.key(), true)]),
        workflow,
        actor: "workload:connector".into(),
        integration_id: "app".into(),
        repository_bound: true,
        now_ms: 10,
    }
}

fn expected_events(json: &str) -> Vec<Vec<GitHubAutomationEvent>> {
    serde_json::from_str(json).unwrap()
}

fn run(
    state: &GitHubAutomationState,
    intent: AutomationIntent,
    expected: Result<Vec<GitHubAutomationEvent>, GitHubAutomationError>,
) -> Result<(GitHubAutomationState, Vec<GitHubAutomationEvent>), GitHubAutomationError> {
    let command = GitHubAutomationCommand::new("board-1", intent);
    let case = TestCase::<GitHubAutomationCommand>::new()
        .given_state(state.clone())
        .when(command);
    match expected {
        Ok(events) => {
            let result = case.then(events);
            Ok((result.resulting_state().clone(), result.then_events().to_vec()))
        }
        Err(error) => {
            case.then_error(error.clone());
            Err(error)
        }
    }
}

#[test]
fn a_malformed_rule_is_rejected_on_replay_and_on_save() {
    let mut invalid = rule();
    invalid.allowed_base_branch.clear();
    let error = GitHubAutomationError::Invalid("automation rule");
    assert_eq!(
        GitHubAutomationState::default().evolve(&GitHubAutomationEvent::RuleSaved(invalid.clone())),
        Err(error.clone()),
    );
    TestCase::<GitHubAutomationCommand>::new()
        .given_no_history()
        .when(GitHubAutomationCommand::new(
            "board-1",
            AutomationIntent::SaveRule(SaveRule {
                expected_revision: 0,
                rule: invalid,
            }),
        ))
        .then_error(error);
}

fn observed_state() -> GitHubAutomationState {
    let mut state = GitHubAutomationState::default();
    state = state.evolve(&GitHubAutomationEvent::RuleSaved(rule())).unwrap();
    state = state.evolve(&GitHubAutomationEvent::LinkSaved(link())).unwrap();
    state
}

fn write_access() -> AutomationAccess {
    AutomationAccess {
        can_read: true,
        can_post: true,
        can_manage: true,
    }
}

fn review(review_id: u64, delivery_id: &str) -> ReviewObservation {
    ReviewObservation {
        repository_id: RepositoryId::new(42).unwrap(),
        number: PullRequestNumber::new(7).unwrap(),
        review_id,
        reviewer: "github:user:42".into(),
        bot: false,
        state: ReviewState::Approved,
        commit_id: Some("head-1".into()),
        submitted_at: at("2026-12-02T09:00:30Z"),
        delivery_id: delivery_id.into(),
    }
}

#[test]
fn ready_for_review_plans_the_configured_target() {
    let expected = expected_events(include_str!(
        "fixtures/ready_for_review_plans_the_configured_target.json"
    ));
    let state = observed_state();
    let (state, events) = run(
        &state,
        AutomationIntent::ObservePullRequest {
            observation: observation(AutomationTransition::ReadyForReview),
            context: context(write_access()),
        },
        Ok(expected[0].clone()),
    )
    .unwrap();

    let operation = events
        .iter()
        .find_map(|event| match event {
            GitHubAutomationEvent::TransitionPlanned(operation) => Some(operation),
            _ => None,
        })
        .unwrap();
    assert_eq!(operation.expected_issue_revision, 3);
    assert_eq!(operation.target.base_status, IssueStatus::InReview);
    assert_eq!(operation.target.step_id.as_deref(), Some("wfs_review"));
    assert_eq!(state.operations().len(), 1);
}

#[test]
fn configured_target_already_at_the_current_step_is_a_noop() {
    let expected = expected_events(include_str!(
        "fixtures/configured_target_already_at_the_current_step_is_a_noop.json"
    ));
    let state = observed_state();
    let mut context = context(write_access());
    let issue = context.issues.get_mut("issue-1").unwrap();
    issue.status = IssueStatus::InReview;
    issue.workflow_step_id = Some(WorkflowStepId::parse("wfs_review").unwrap());
    let (state, events) = run(
        &state,
        AutomationIntent::ObservePullRequest {
            observation: observation(AutomationTransition::ReadyForReview),
            context,
        },
        Ok(expected[0].clone()),
    )
    .unwrap();

    assert!(state.operations().is_empty());
    assert!(events.iter().any(|event| matches!(
        event,
        GitHubAutomationEvent::AuditRecorded(AuditEntry {
            reason: Some(AutomationReason::AlreadyInTarget),
            ..
        })
    )));
}

#[test]
fn permission_blocked_operation_is_skipped_and_reevaluation_can_retry_it() {
    let expected = expected_events(include_str!(
        "fixtures/permission_blocked_operation_is_skipped_and_reevaluation_can_retry_it.json"
    ));
    let state = observed_state();
    let (state, events) = run(
        &state,
        AutomationIntent::ObservePullRequest {
            observation: observation(AutomationTransition::ReadyForReview),
            context: context(write_access()),
        },
        Ok(expected[0].clone()),
    )
    .unwrap();
    let operation_id = events
        .iter()
        .find_map(|event| match event {
            GitHubAutomationEvent::TransitionPlanned(operation) => Some(operation.id.clone()),
            _ => None,
        })
        .unwrap();

    let (state, _) = run(
        &state,
        AutomationIntent::BlockTransition {
            operation_id: operation_id.clone(),
            reason: AutomationReason::PermissionChanged,
            actor: "workload:connector".into(),
            now_ms: 11,
        },
        Ok(expected[1].clone()),
    )
    .unwrap();
    let blocked = state.operations().get(&operation_id).unwrap();
    assert_eq!(blocked.state, OperationState::Skipped);
    assert_eq!(blocked.blocked_reason, Some(AutomationReason::PermissionChanged));

    let (state, events) = run(
        &state,
        AutomationIntent::Reevaluate {
            issue_id: Some(link().issue_id),
            context: context(write_access()),
        },
        Ok(expected[2].clone()),
    )
    .unwrap();
    let retry = events
        .iter()
        .find_map(|event| match event {
            GitHubAutomationEvent::TransitionPlanned(operation) => Some(operation),
            _ => None,
        })
        .unwrap();
    assert_ne!(retry.id, operation_id);
    assert_eq!(retry.expected_issue_revision, 3);
    assert_eq!(state.operations().len(), 2);
}

#[test]
fn informational_links_have_no_closing_authority() {
    let expected = expected_events(include_str!(
        "fixtures/informational_links_have_no_closing_authority.json"
    ));
    let state = observed_state();
    let mut informational = link();
    informational.role = IssueLinkRole::Informational;
    let state = state
        .evolve(&GitHubAutomationEvent::LinkSaved(informational.clone()))
        .unwrap();
    let context = EvaluationContext {
        maintainer_access: BTreeMap::from([(informational.key(), true)]),
        ..context(write_access())
    };
    let mut observed = observation(AutomationTransition::Merged);
    observed.state = "closed".into();
    observed.merged = true;
    observed.merge_commit_sha = Some("merge-1".into());
    let (_, events) = run(
        &state,
        AutomationIntent::ObservePullRequest {
            observation: observed,
            context,
        },
        Ok(expected[0].clone()),
    )
    .unwrap();

    assert!(
        !events
            .iter()
            .any(|event| matches!(event, GitHubAutomationEvent::TransitionPlanned(_)))
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            GitHubAutomationEvent::AuditRecorded(AuditEntry {
                reason: Some(AutomationReason::NoConfirmedLink),
                ..
            })
        )),
        "events: {events:#?}"
    );
}

#[test]
fn access_context_keeps_the_confirming_maintainer_capabilities() {
    let authority = link().confirmed_by;
    let access: AccessContext = authority.access_context();
    assert_eq!(access.principal, authority.principal);
    assert_eq!(access.role_cap, authority.role_cap);
    assert!(access.delegated_cap.is_none());
}

#[test]
fn repeated_review_delivery_and_same_reviewer_count_once() {
    let expected = expected_events(include_str!(
        "fixtures/repeated_review_delivery_and_same_reviewer_count_once.json"
    ));
    let state = observed_state();
    let mut observed = observation(AutomationTransition::Merged);
    observed.state = "closed".into();
    observed.merged = true;
    observed.merge_commit_sha = Some("merge-1".into());
    let (state, _) = run(
        &state,
        AutomationIntent::ObservePullRequest {
            observation: observed,
            context: context(write_access()),
        },
        Ok(expected[0].clone()),
    )
    .unwrap();

    let (state, _) = run(
        &state,
        AutomationIntent::ObserveReview {
            review: review(1, "review-delivery-1"),
            context: context(write_access()),
        },
        Ok(expected[1].clone()),
    )
    .unwrap();
    let duplicate = run(
        &state,
        AutomationIntent::ObserveReview {
            review: review(1, "review-delivery-1-replay"),
            context: context(write_access()),
        },
        Err(GitHubAutomationError::AlreadyApplied),
    );
    assert_eq!(duplicate.unwrap_err(), GitHubAutomationError::AlreadyApplied);

    let (state, _) = run(
        &state,
        AutomationIntent::ObserveReview {
            review: review(2, "review-delivery-2"),
            context: context(write_access()),
        },
        Ok(expected[2].clone()),
    )
    .unwrap();
    assert_eq!(
        state
            .approved_reviewers(
                &pull_key(RepositoryId::new(42).unwrap(), PullRequestNumber::new(7).unwrap()),
                "head-1"
            )
            .len(),
        1
    );

    let mut dismissed = review(2, "review-delivery-dismissed");
    dismissed.state = ReviewState::Dismissed;
    let (state, _) = run(
        &state,
        AutomationIntent::ObserveReview {
            review: dismissed,
            context: context(write_access()),
        },
        Ok(expected[3].clone()),
    )
    .unwrap();
    assert!(
        state
            .approved_reviewers(
                &pull_key(RepositoryId::new(42).unwrap(), PullRequestNumber::new(7).unwrap()),
                "head-1"
            )
            .is_empty()
    );
}

#[test]
fn replayed_approval_cannot_restore_a_dismissed_review() {
    let expected = expected_events(include_str!(
        "fixtures/replayed_approval_cannot_restore_a_dismissed_review.json"
    ));
    let mut state = observed_state();
    let approval = review(2, "approval");
    let mut dismissed = approval.clone();
    dismissed.state = ReviewState::Dismissed;
    dismissed.delivery_id = "dismissal".into();
    for (batch, observation) in [approval.clone(), dismissed].into_iter().enumerate() {
        (state, _) = run(
            &state,
            AutomationIntent::ObserveReview {
                review: observation,
                context: context(write_access()),
            },
            Ok(expected[batch].clone()),
        )
        .unwrap();
    }
    for replay in [review(2, "same-review"), review(1, "older-review-in-same-second")] {
        let result = run(
            &state,
            AutomationIntent::ObserveReview {
                review: replay,
                context: context(write_access()),
            },
            Err(GitHubAutomationError::AlreadyApplied),
        );
        assert_eq!(result.err(), Some(GitHubAutomationError::AlreadyApplied));
    }
    let (state, _) = run(
        &state,
        AutomationIntent::ObserveReview {
            review: review(3, "fresh-review"),
            context: context(write_access()),
        },
        Ok(expected[2].clone()),
    )
    .unwrap();
    assert_eq!(state.approved_reviewers(&approval.key(), "head-1").len(), 1);
}

#[test]
fn replay_of_another_closing_pull_preserves_a_manual_reopen() {
    let expected = expected_events(include_str!(
        "fixtures/replay_of_another_closing_pull_preserves_a_manual_reopen.json"
    ));
    let mut state = observed_state();
    let mut other = link();
    other.pull_number = PullRequestNumber::new(8).unwrap();
    state = state.evolve(&GitHubAutomationEvent::LinkSaved(other.clone())).unwrap();
    let mut facts = context(write_access());
    facts.maintainer_access.insert(other.key(), true);
    let mut merged = observation(AutomationTransition::Merged);
    merged.state = "closed".into();
    merged.merged = true;
    merged.merge_commit_sha = Some("merge-1".into());
    for (batch, number) in [link().pull_number, other.pull_number].into_iter().enumerate() {
        let observation = PullRequestObservation {
            number,
            delivery_id: format!("merged-{}", number.get()),
            ..merged.clone()
        };
        (state, _) = run(
            &state,
            AutomationIntent::ObservePullRequest {
                observation,
                context: facts.clone(),
            },
            Ok(expected[batch].clone()),
        )
        .unwrap();
    }
    assert_eq!(state.operations().len(), 1);
    let operation_id = state.operations().keys().next().unwrap().clone();
    (state, _) = run(
        &state,
        AutomationIntent::SettleTransition {
            operation_id,
            outcome: Settlement::Applied {
                issue_revision: 4,
                previous_step_id: Some("wfs_in-progress".into()),
                resulting_step_id: Some("wfs_custom-done".into()),
            },
            actor: facts.actor.clone(),
            now_ms: 11,
        },
        Ok(expected[2].clone()),
    )
    .unwrap();

    facts.issues.get_mut("issue-1").unwrap().revision = 5;
    let (state, _) = run(
        &state,
        AutomationIntent::ObservePullRequest {
            observation: merged,
            context: facts,
        },
        Ok(expected[3].clone()),
    )
    .unwrap();
    assert_eq!(state.operations().len(), 1, "replay planned a second issue closure");
}

#[test]
fn informational_merge_cannot_activate_another_links_satisfied_gate() {
    let expected = expected_events(include_str!(
        "fixtures/informational_merge_cannot_activate_another_links_satisfied_gate.json"
    ));
    let mut merged = observation(AutomationTransition::Merged);
    merged.merged = true;
    merged.state = "closed".into();
    merged.merge_commit_sha = Some("merged".into());
    let mut informational = link();
    informational.role = IssueLinkRole::Informational;
    informational.pull_number = PullRequestNumber::new(8).unwrap();
    let mut facts = context(write_access());
    facts.maintainer_access.insert(informational.key(), true);
    let state = observed_state()
        .evolve(&GitHubAutomationEvent::PullRequestObserved(PullRequestFacts::from(
            &merged,
        )))
        .unwrap()
        .evolve(&GitHubAutomationEvent::LinkSaved(informational.clone()))
        .unwrap();

    merged.number = informational.pull_number;
    let (state, _) = run(
        &state,
        AutomationIntent::ObservePullRequest {
            observation: merged,
            context: facts,
        },
        Ok(expected[0].clone()),
    )
    .unwrap();
    assert!(
        state.operations().is_empty(),
        "an informational merge planned a closure"
    );
}
