use super::*;

fn create_intent() -> ProjectIntent {
    ProjectIntent::Create(CreateProject {
        home_board_id: "brd-00000000000000000000000001".into(),
        name: "Billing reliability".into(),
        outcome: "Duplicate invoices stop before they reach customers.".into(),
        lead_id: "lead".into(),
        start_date: Some("2026-12-01".into()),
        target_date: Some("2026-12-31".into()),
    })
}

fn command(intent: ProjectIntent) -> ProjectCommand {
    ProjectCommand {
        tenant_id: "tenant-a".into(),
        project_id: "bpr-00000000000000000000000001".into(),
        expected_revision: 0,
        actor: "lead".into(),
        can_edit: true,
        now: 1,
        intent,
    }
}

fn project() -> Project {
    let mut state = ProjectState::default();
    let event = ProjectCommand::decide(&state, &command(create_intent())).unwrap();
    let Decision::Events(events) = event else {
        panic!("unexpected act")
    };
    state = state.evolve(events.iter().next().unwrap()).unwrap();
    state.projects.into_values().next().unwrap()
}

fn issue_status(status: IssueStatus) -> ProjectProgress {
    project().progress([&status])
}

#[test]
fn create_requires_name_outcome_lead_and_valid_dates() {
    let state = ProjectState::default();
    let mut missing = create_intent();
    let ProjectIntent::Create(create) = &mut missing else {
        unreachable!()
    };
    create.outcome.clear();
    assert!(matches!(
        ProjectCommand::decide(&state, &command(missing)),
        Err(ProjectError::Invalid("project"))
    ));

    let mut inverted = command(create_intent());
    let ProjectIntent::Create(create) = &mut inverted.intent else {
        unreachable!()
    };
    create.start_date = Some("2026-12-31".into());
    create.target_date = Some("2026-12-01".into());
    assert!(matches!(
        ProjectCommand::decide(&state, &inverted),
        Err(ProjectError::Invalid("project"))
    ));
}

#[test]
fn duplicate_membership_is_one_entry_and_replays_are_noops() {
    let mut state = ProjectState::default();
    let create = command(create_intent());
    let Decision::Events(events) = ProjectCommand::decide(&state, &create).unwrap() else {
        panic!("unexpected act")
    };
    state = state.evolve(events.iter().next().unwrap()).unwrap();
    let membership = ProjectMembership {
        board_id: "brd-00000000000000000000000002".into(),
        issue_id: "thr-00000000000000000000000002".into(),
        planned_start_date: Some("2026-12-02".into()),
        planned_target_date: Some("2026-12-03".into()),
        linked_at_ms: 2,
    };
    let link = ProjectCommand {
        expected_revision: 1,
        now: 2,
        intent: ProjectIntent::LinkMemberships {
            memberships: vec![membership.clone()],
        },
        ..command(create_intent())
    };
    let Decision::Events(events) = ProjectCommand::decide(&state, &link).unwrap() else {
        panic!("unexpected act")
    };
    state = state.evolve(events.iter().next().unwrap()).unwrap();
    assert_eq!(state.projects[&link.project_id].memberships.len(), 1);
    assert_eq!(state.projects[&link.project_id].revision, 2);

    let replay = ProjectCommand {
        expected_revision: 2,
        ..link
    };
    assert!(matches!(
        ProjectCommand::decide(&state, &replay),
        Err(ProjectError::Unchanged)
    ));
    assert_eq!(state.projects[&replay.project_id].revision, 2);
}

#[test]
fn progress_excludes_duplicate_and_not_planned_and_omits_empty_percentage() {
    let statuses = [
        IssueStatus::Done,
        IssueStatus::InProgress,
        IssueStatus::Duplicate {
            canonical: "thr-00000000000000000000000003".into(),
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
            canonical: "thr-00000000000000000000000003".into(),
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
    let mut state = ProjectState::default();
    let create = command(create_intent());
    let Decision::Events(events) = ProjectCommand::decide(&state, &create).unwrap() else {
        panic!("unexpected act")
    };
    state = state.evolve(events.iter().next().unwrap()).unwrap();
    let before = state.projects[&create.project_id].clone();
    let save = ProjectCommand {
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
    assert!(matches!(
        ProjectCommand::decide(&state, &save),
        Err(ProjectError::Invalid("project milestone"))
    ));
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
    let retry = |update| ProjectCommand {
        expected_revision: 1,
        now: 3,
        ..command(ProjectIntent::PostHealthUpdate { update })
    };
    update.created_at_ms = 3;
    assert!(matches!(
        ProjectCommand::decide(&state, &retry(update.clone())),
        Err(ProjectError::Unchanged)
    ));
    update.explanation = "Different content".into();
    assert!(matches!(
        ProjectCommand::decide(&state, &retry(update)),
        Err(ProjectError::Invalid(_))
    ));
}
