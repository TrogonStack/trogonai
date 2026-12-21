use super::*;
use crate::issue::{IssueChange, NewIssue};
use crate::issue_status::StatusChange;

fn step_id(value: &str) -> WorkflowStepId {
    WorkflowStepId::parse(value).unwrap()
}

#[test]
fn step_ids_require_the_workflow_prefix_and_a_nonempty_suffix() {
    for invalid in ["custom-review", "wfs-review", "iss_review", "wfs_", "wfs_bad/id"] {
        assert!(WorkflowStepId::parse(invalid).is_err(), "{invalid}");
        assert!(
            serde_json::from_value::<WorkflowStepId>(invalid.into()).is_err(),
            "{invalid}"
        );
    }
    assert_eq!(step_id("wfs_custom-review").as_str(), "wfs_custom-review");
}

fn issue(status: IssueStatus, step: Option<&str>) -> Issue {
    Issue {
        silent_mentions: Default::default(),
        attachments: Vec::new(),
        attachment_origin: None,
        id: "iss_01jd0000000000000000000001".into(),
        thread_id: "thr_01jd0000000000000000000001".into(),
        number: 1,
        revision: 1,
        pinned: false,
        author: "ada".into(),
        created_at_ms: 1,
        updated_at_ms: 1,
        reopened_at_ms: None,
        data: NewIssue {
            tenant: Default::default(),
            channel: "eng".parse().unwrap(),
            title: "Issue".into(),
            body: String::new(),
            status,
            assignees: Default::default(),
            labels: Default::default(),
            issue_type: None,
            milestone: None,
            fields: Default::default(),
        },
        workflow_step_id: step.map(step_id),
        started_at_ms: None,
    }
}

#[test]
fn defaults_preserve_the_seven_statuses_and_their_order() {
    let workflow = Workflow::default();
    assert_eq!(workflow.revision, 0);
    assert_eq!(
        workflow
            .active_steps()
            .into_iter()
            .map(|step| (step.id.as_str(), step.name.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("wfs_backlog", "Backlog"),
            ("wfs_todo", "Todo"),
            ("wfs_in-progress", "In progress"),
            ("wfs_in-review", "In review"),
            ("wfs_done", "Done"),
            ("wfs_not-planned", "Not planned"),
            ("wfs_duplicate", "Duplicate"),
        ]
    );
    assert_eq!(
        workflow.resolve_status(WorkflowBaseStatus::InProgress, None).unwrap(),
        step_id("wfs_in-progress")
    );
}

#[test]
fn custom_steps_keep_identity_order_and_default_mappings() {
    let workflow = Workflow::default();
    let first = workflow
        .decide(
            0,
            WorkflowIntent::CreateStep {
                step_id: step_id("wfs_investigating"),
                name: "Investigating".into(),
                base_status: WorkflowBaseStatus::InProgress,
                position: Some(3),
                make_default: false,
            },
            WorkflowUsage::default(),
        )
        .unwrap()
        .workflow;
    let second = first
        .decide(
            1,
            WorkflowIntent::CreateStep {
                step_id: step_id("wfs_implementing"),
                name: "Implementing".into(),
                base_status: WorkflowBaseStatus::InProgress,
                position: Some(4),
                make_default: false,
            },
            WorkflowUsage::default(),
        )
        .unwrap()
        .workflow;
    assert_eq!(second.active_steps()[3].id, step_id("wfs_investigating"));
    assert_eq!(second.active_steps()[4].id, step_id("wfs_implementing"));
    assert_eq!(
        second
            .resolve_status(WorkflowBaseStatus::InProgress, Some(&step_id("wfs_investigating")),)
            .unwrap(),
        step_id("wfs_investigating")
    );
    assert_eq!(
        second.resolve_status(WorkflowBaseStatus::InProgress, None).unwrap(),
        step_id("wfs_in-progress")
    );
    assert!(matches!(
        second.decide(
            1,
            WorkflowIntent::UpdateStep {
                step_id: step_id("wfs_investigating"),
                name: Some("Investigating".into()),
                position: None,
                make_default: false,
            },
            WorkflowUsage::default()
        ),
        Err(WorkflowError::RevisionConflict)
    ));
}

#[test]
fn retirement_requires_replacement_and_moves_references() {
    let workflow = Workflow::default()
        .decide(
            0,
            WorkflowIntent::CreateStep {
                step_id: step_id("wfs_investigating"),
                name: "Investigating".into(),
                base_status: WorkflowBaseStatus::InProgress,
                position: Some(3),
                make_default: false,
            },
            WorkflowUsage::default(),
        )
        .unwrap()
        .workflow
        .decide(
            1,
            WorkflowIntent::CreateStep {
                step_id: step_id("wfs_implementing"),
                name: "Implementing".into(),
                base_status: WorkflowBaseStatus::InProgress,
                position: Some(4),
                make_default: false,
            },
            WorkflowUsage::default(),
        )
        .unwrap()
        .workflow;
    let workflow = workflow
        .decide(
            2,
            WorkflowIntent::SetReference {
                reference_id: "rule-1".into(),
                kind: "rule".into(),
                step_id: step_id("wfs_investigating"),
            },
            WorkflowUsage::default(),
        )
        .unwrap()
        .workflow;
    assert!(matches!(
        workflow.decide(
            3,
            WorkflowIntent::RetireStep {
                step_id: step_id("wfs_investigating"),
                replacement_id: None,
                confirmed_issue_count: 1,
                confirmed_rule_count: 1,
            },
            WorkflowUsage { issues: 1 }
        ),
        Err(WorkflowError::ReplacementRequired { issues: 1, rules: 1 })
    ));
    let transition = workflow
        .decide(
            3,
            WorkflowIntent::RetireStep {
                step_id: step_id("wfs_investigating"),
                replacement_id: Some(step_id("wfs_implementing")),
                confirmed_issue_count: 1,
                confirmed_rule_count: 1,
            },
            WorkflowUsage { issues: 1 },
        )
        .unwrap();
    assert_eq!(
        transition.retired,
        Some(RetiredStep {
            step_id: step_id("wfs_investigating"),
            replacement_id: Some(step_id("wfs_implementing")),
        })
    );
    assert_eq!(
        transition.workflow.references["rule-1"].step_id,
        step_id("wfs_implementing")
    );
    assert_eq!(
        transition.workflow.canonical_step_id(&step_id("wfs_investigating")),
        Some(step_id("wfs_implementing"))
    );
}

#[test]
fn transfer_mapping_preserves_compatible_steps_and_rejects_ambiguity() {
    let mut destination = Workflow::default();
    destination.steps.push(WorkflowStep {
        id: step_id("wfs_investigating"),
        name: "Investigating".into(),
        base_status: WorkflowBaseStatus::InReview,
        position: 7,
        retired: false,
        replacement_id: None,
    });
    destination.validate().unwrap();
    assert_eq!(
        destination
            .resolve_transfer_step(
                Some(&step_id("wfs_investigating")),
                WorkflowBaseStatus::InProgress,
                None,
            )
            .unwrap_err(),
        WorkflowError::AmbiguousMapping("In progress")
    );
    assert_eq!(
        destination
            .resolve_transfer_step(Some(&step_id("wfs_investigating")), WorkflowBaseStatus::InReview, None,)
            .unwrap(),
        step_id("wfs_investigating")
    );
    assert_eq!(
        destination
            .resolve_transfer_step(Some(&step_id("wfs_unknown")), WorkflowBaseStatus::InProgress, None,)
            .unwrap(),
        step_id("wfs_in-progress")
    );
}

#[test]
fn same_base_step_transition_is_history_and_preserves_start_time() {
    let started = issue(IssueStatus::InProgress, Some("wfs_investigating"));
    let mut moved = started.clone();
    moved.workflow_step_id = Some(step_id("wfs_implementing"));
    let change = StatusChange::capture_with_steps(
        Some(&started),
        &moved,
        Some(StatusStepDescriptor {
            id: "wfs_investigating".into(),
            name: "Investigating".into(),
            base_status: 3,
            category: "started".into(),
            position: 3,
        }),
        Some(StatusStepDescriptor {
            id: "wfs_implementing".into(),
            name: "Implementing".into(),
            base_status: 3,
            category: "started".into(),
            position: 4,
        }),
    )
    .unwrap();
    assert_eq!(change.from.unwrap().id, change.to.id);
    assert_eq!(change.from_step.unwrap().name, "Investigating");
    assert_eq!(change.to_step.unwrap().name, "Implementing");

    let mut started = issue(IssueStatus::InReview, Some("wfs_in-review"));
    started.started_at_ms = Some(50);
    started.updated_at_ms = 50;
    let mut moved = started.clone();
    moved.workflow_step_id = Some(step_id("wfs_implementing"));
    moved.data.status = IssueStatus::InProgress;
    moved = moved
        .apply(&[IssueChange::WorkflowStep(step_id("wfs_implementing"))], 75)
        .unwrap();
    assert_eq!(moved.started_at_ms, Some(50));
}

#[test]
fn proto_round_trip_preserves_stable_steps_and_references() {
    let workflow = Workflow::default();
    let encoded = proto::Workflow::from(&workflow);
    let decoded = Workflow::try_from(&encoded).unwrap();
    assert_eq!(decoded, workflow);
}
