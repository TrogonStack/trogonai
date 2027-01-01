use trogon_decider_testing::TestCase;

use super::*;

fn create_intent() -> ProjectIntent {
    ProjectIntent::Create(CreateProject {
        home_board_id: "brd_00000000000000000000000001".into(),
        name: "Billing reliability".into(),
        outcome: "Duplicate invoices stop before they reach customers.".into(),
        lead_id: "lead".into(),
        start_date: Some("2026-12-01".into()),
        target_date: Some("2026-12-31".into()),
    })
}

fn command(intent: ProjectIntent) -> ProjectInput {
    ProjectInput {
        parent: "tenant-a".into(),
        project_id: "bpr_00000000000000000000000001".into(),
        expected_revision: 0,
        can_edit: true,
        now: 1,
        intent,
    }
}

fn created_event() -> ProjectEvent {
    ProjectEvent {
        operation: "created".into(),
        project: Project {
            parent: "tenant-a".into(),
            home_board_id: "brd_00000000000000000000000001".into(),
            id: "bpr_00000000000000000000000001".into(),
            revision: 1,
            name: "Billing reliability".into(),
            outcome: "Duplicate invoices stop before they reach customers.".into(),
            lead_id: "lead".into(),
            start_date: Some("2026-12-01".into()),
            target_date: Some("2026-12-31".into()),
            lifecycle: ProjectLifecycle::Active,
            milestones: Vec::new(),
            memberships: BTreeMap::new(),
            health_updates: Vec::new(),
            created_at_ms: 1,
            updated_at_ms: 1,
        },
    }
}

fn project() -> Project {
    TestCase::<ProjectCommand>::new()
        .given_no_history()
        .when(ProjectCommand::try_from(command(create_intent())).unwrap())
        .then([created_event()])
        .resulting_state()
        .projects
        .values()
        .next()
        .unwrap()
        .clone()
}

fn issue_status(status: IssueStatus) -> ProjectProgress {
    project().progress([&status])
}

#[test]
fn project_ids_require_a_canonical_prefixed_ulid() {
    assert!(valid_project_id("bpr_01hzx3k5m7n9p1q3r5s7t9v0w2"));
    for invalid in [
        "bpr-00000000000000000000000001",
        "bpr_fedcba98765432100000000001",
        "bpr_0000000000000000000000000i",
        "bpr_0000000000000000000000000A",
        "bpr_",
    ] {
        assert!(!valid_project_id(invalid), "{invalid}");
    }
}

#[test]
fn replay_rejects_memberships_indexed_by_another_issue() {
    let mut event = created_event();
    let member = ProjectMembership {
        board_id: event.project.home_board_id.clone(),
        issue_id: "iss_00000000000000000000000002".into(),
        planned_start_date: None,
        planned_target_date: None,
        linked_at_ms: 2,
    };
    event.project.memberships.insert("wrong-key".into(), member);
    assert_eq!(
        ProjectState::default().evolve(&event),
        Err(ProjectError::Invalid("project membership")),
    );
}

#[test]
fn project_memberships_require_a_canonical_issue_id() {
    let mut project = project();
    let member = ProjectMembership {
        board_id: project.home_board_id.clone(),
        issue_id: "thr_00000000000000000000000002".into(),
        planned_start_date: None,
        planned_target_date: None,
        linked_at_ms: 2,
    };
    project.memberships.insert(member.coordinate(), member);
    assert_eq!(project.validate(), Err(ProjectError::Invalid("project membership")));
}

#[test]
fn create_requires_name_outcome_lead_and_valid_dates() {
    let mut missing = create_intent();
    let ProjectIntent::Create(create) = &mut missing else {
        unreachable!()
    };
    create.outcome.clear();
    assert_eq!(
        ProjectCommand::try_from(command(missing)),
        Err(ProjectError::Invalid("project"))
    );

    let mut inverted = command(create_intent());
    let ProjectIntent::Create(create) = &mut inverted.intent else {
        unreachable!()
    };
    create.start_date = Some("2026-12-31".into());
    create.target_date = Some("2026-12-01".into());
    assert_eq!(
        ProjectCommand::try_from(inverted),
        Err(ProjectError::Invalid("project"))
    );
}

#[test]
fn duplicate_membership_is_one_entry_and_replays_are_noops() {
    let create = command(create_intent());
    let created = TestCase::<ProjectCommand>::new()
        .given_no_history()
        .when(ProjectCommand::try_from(create.clone()).unwrap())
        .then([created_event()]);
    let membership = ProjectMembership {
        board_id: "brd_00000000000000000000000002".into(),
        issue_id: "iss_00000000000000000000000002".into(),
        planned_start_date: Some("2026-12-02".into()),
        planned_target_date: Some("2026-12-03".into()),
        linked_at_ms: 2,
    };
    let link = ProjectInput {
        expected_revision: 1,
        now: 2,
        intent: ProjectIntent::LinkMemberships {
            memberships: vec![membership.clone()],
        },
        ..command(create_intent())
    };
    let mut linked_project = created_event().project;
    linked_project.revision = 2;
    linked_project.updated_at_ms = 2;
    linked_project.memberships.insert(membership.coordinate(), membership);
    let linked = TestCase::<ProjectCommand>::new()
        .given(created.history())
        .when(ProjectCommand::try_from(link.clone()).unwrap())
        .then([ProjectEvent {
            operation: "memberships_linked".into(),
            project: linked_project,
        }]);
    let state = linked.resulting_state();
    assert_eq!(state.projects[&link.project_id].memberships.len(), 1);
    assert_eq!(state.projects[&link.project_id].revision, 2);

    let replay = ProjectInput {
        expected_revision: 2,
        ..link
    };
    TestCase::<ProjectCommand>::new()
        .given(linked.history())
        .when(ProjectCommand::try_from(replay.clone()).unwrap())
        .then_error(ProjectError::Unchanged);
    assert_eq!(state.projects[&replay.project_id].revision, 2);
}

#[test]
fn progress_excludes_duplicate_and_not_planned_and_omits_empty_percentage() {
    let statuses = [
        IssueStatus::Done,
        IssueStatus::InProgress,
        IssueStatus::Duplicate {
            canonical: "iss_00000000000000000000000003".into(),
        },
    ];
    let progress = project().progress(statuses.iter());
    assert_eq!(progress.visible_members, 3);
    assert_eq!(progress.eligible_members, 2);
    assert_eq!(progress.completed_members, 1);
    assert_eq!(progress.percent_completed, Some(50));
    assert_eq!(progress.calculation_scope, PROJECT_CALCULATION_SCOPE_VISIBLE_MEMBERS);

    let excluded = [
        IssueStatus::NotPlanned,
        IssueStatus::Duplicate {
            canonical: "iss_00000000000000000000000003".into(),
        },
    ];
    let empty = project().progress(excluded.iter());
    assert_eq!(empty.eligible_members, 0);
    assert_eq!(empty.percent_completed, None);
    assert_eq!(issue_status(IssueStatus::Done).percent_completed, Some(100));
}

#[test]
fn health_history_is_retained_and_latest_is_the_dated_update() {
    let mut project = project();
    let first = ProjectHealthUpdate {
        id: "health-1".into(),
        author: "lead".into(),
        health: ProjectHealth::OnTrack,
        explanation: "Initial plan".into(),
        occurred_on: "2026-12-02".into(),
        created_at_ms: 2,
    };
    let second = ProjectHealthUpdate {
        id: "health-2".into(),
        author: "lead".into(),
        health: ProjectHealth::AtRisk,
        explanation: "Vendor delay".into(),
        occurred_on: "2026-12-03".into(),
        created_at_ms: 3,
    };
    project.health_updates = vec![first.clone(), second.clone()];
    project.validate().unwrap();
    assert_eq!(project.latest_health_update(), Some(&second));
}

#[test]
fn lifecycle_completion_is_independent_of_member_reopen_and_health() {
    let mut project = project();
    project.lifecycle = ProjectLifecycle::Completed;
    project.health_updates.push(ProjectHealthUpdate {
        id: "health-1".into(),
        author: "lead".into(),
        health: ProjectHealth::AtRisk,
        explanation: "Rollout risk".into(),
        occurred_on: "2026-12-03".into(),
        created_at_ms: 3,
    });
    let before = project.clone();
    let progress = project.progress([&IssueStatus::InProgress]);
    assert_eq!(progress.percent_completed, Some(0));
    assert_eq!(project.lifecycle, before.lifecycle);
    assert_eq!(project.health_updates, before.health_updates);
    assert_eq!(project.start_date, before.start_date);
    assert_eq!(project.target_date, before.target_date);
}

#[test]
fn milestone_outside_project_dates_is_rejected_without_changing_timeline() {
    let create = command(create_intent());
    let created = TestCase::<ProjectCommand>::new()
        .given_no_history()
        .when(ProjectCommand::try_from(create.clone()).unwrap())
        .then([created_event()]);
    let state = created.resulting_state();
    let before = state.projects[&create.project_id].clone();
    let save = ProjectInput {
        expected_revision: 1,
        now: 2,
        intent: ProjectIntent::SaveMilestone {
            milestone: ProjectMilestone {
                id: "milestone-1".into(),
                name: "Rollout".into(),
                date: "2027-01-01".into(),
                position: 0,
            },
        },
        ..create
    };
    TestCase::<ProjectCommand>::new()
        .given(created.history())
        .when(ProjectCommand::try_from(save.clone()).unwrap())
        .then_error(ProjectError::Invalid("project milestone"));
    assert_eq!(state.projects[&save.project_id], before);
}

#[test]
fn health_retry_preserves_the_original_entry_after_a_lost_acknowledgement() {
    let mut project = project();
    let mut update = ProjectHealthUpdate {
        id: "delivery".into(),
        author: "lead".into(),
        health: ProjectHealth::AtRisk,
        explanation: "Late".into(),
        occurred_on: "2026-12-02".into(),
        created_at_ms: 2,
    };
    project.health_updates.push(update.clone());
    project.advance(2).unwrap();
    let state = ProjectState {
        projects: BTreeMap::from([(project.id.clone(), project)]),
    };
    let retry = |update| ProjectInput {
        expected_revision: 1,
        now: 3,
        ..command(ProjectIntent::PostHealthUpdate { update })
    };
    update.created_at_ms = 3;
    TestCase::<ProjectCommand>::new()
        .given_state(state.clone())
        .when(ProjectCommand::try_from(retry(update.clone())).unwrap())
        .then_error(ProjectError::Unchanged);
    update.explanation = "Different content".into();
    TestCase::<ProjectCommand>::new()
        .given_state(state)
        .when(ProjectCommand::try_from(retry(update)).unwrap())
        .then_error(ProjectError::Invalid("project health update id"));
}
