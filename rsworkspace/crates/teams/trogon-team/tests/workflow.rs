#![allow(clippy::unwrap_used)]

use std::num::{NonZeroU32, NonZeroU64};

use trogon_decider::testing::assert_round_trips;
use trogon_decider::{Decider, Evolve, TestCase, WritePrecondition};
use trogon_team::{
    AgentId, CancelJob, Dependency, JobId, JobOpened, JobPlan, JobScope, OpenJob, PanelActivated, PanelDef, PanelId,
    PanelSatisfied, PanelStatus, RequestId, ReviewId, ReviewRecorded, StepActivated, StepDef, StepId,
    StepResultAccepted, StepStatus, SubmitReview, SubmitStepResult, WORKFLOW_HISTORY_LIMIT, WorkflowError,
    WorkflowEvent, WorkflowEvidenceRef as EvidenceRef, WorkflowPhase, WorkflowResultId as ResultId, WorkflowSnapshot,
    WorkflowState, WorkflowStreamId,
};

fn stream() -> WorkflowStreamId {
    WorkflowStreamId::try_from(JobScope::new("tenant", "shop", "checkout", JobId::new("r17-verify").unwrap()).unwrap())
        .unwrap()
}

fn plan() -> JobPlan {
    JobPlan::new(
        RequestId::new("req-1").unwrap(),
        vec![
            StepDef {
                id: StepId::new("fix").unwrap(),
                assignee: AgentId::new("remy").unwrap(),
                depends_on: vec![],
            },
            StepDef {
                id: StepId::new("verify").unwrap(),
                assignee: AgentId::new("kit").unwrap(),
                depends_on: vec![
                    Dependency::Step(StepId::new("fix").unwrap()),
                    Dependency::Panel(PanelId::new("reviews").unwrap()),
                ],
            },
        ],
        vec![PanelDef {
            id: PanelId::new("reviews").unwrap(),
            required_reviewers: vec![AgentId::new("ada").unwrap(), AgentId::new("sol").unwrap()],
            quorum: NonZeroU32::new(2).unwrap(),
            depends_on: vec![Dependency::Step(StepId::new("fix").unwrap())],
        }],
    )
    .unwrap()
}

fn opened_batch() -> Vec<WorkflowEvent> {
    vec![
        WorkflowEvent::Opened(JobOpened {
            scope: stream().scope().clone(),
            revision: 1,
            plan: plan(),
        }),
        WorkflowEvent::StepActivated(StepActivated {
            scope: stream().scope().clone(),
            revision: 2,
            step_id: StepId::new("fix").unwrap(),
        }),
    ]
}

fn completed_history() -> Vec<WorkflowEvent> {
    let mut history = opened_batch();
    history.extend([
        WorkflowEvent::StepResultAccepted(StepResultAccepted {
            scope: stream().scope().clone(),
            revision: 3,
            step_id: StepId::new("fix").unwrap(),
            agent_id: AgentId::new("remy").unwrap(),
            result_id: ResultId::new("fix-1").unwrap(),
            evidence: EvidenceRef::new("ev-fix").unwrap(),
        }),
        WorkflowEvent::PanelActivated(PanelActivated {
            scope: stream().scope().clone(),
            revision: 4,
            panel_id: PanelId::new("reviews").unwrap(),
        }),
        WorkflowEvent::ReviewRecorded(ReviewRecorded {
            scope: stream().scope().clone(),
            revision: 5,
            panel_id: PanelId::new("reviews").unwrap(),
            reviewer_id: AgentId::new("ada").unwrap(),
            review_id: ReviewId::new("r-ada").unwrap(),
            evidence: EvidenceRef::new("ev-ada").unwrap(),
        }),
        WorkflowEvent::ReviewRecorded(ReviewRecorded {
            scope: stream().scope().clone(),
            revision: 6,
            panel_id: PanelId::new("reviews").unwrap(),
            reviewer_id: AgentId::new("sol").unwrap(),
            review_id: ReviewId::new("r-sol").unwrap(),
            evidence: EvidenceRef::new("ev-sol").unwrap(),
        }),
        WorkflowEvent::PanelSatisfied(PanelSatisfied {
            scope: stream().scope().clone(),
            revision: 7,
            panel_id: PanelId::new("reviews").unwrap(),
        }),
        WorkflowEvent::StepActivated(StepActivated {
            scope: stream().scope().clone(),
            revision: 8,
            step_id: StepId::new("verify").unwrap(),
        }),
        WorkflowEvent::StepResultAccepted(StepResultAccepted {
            scope: stream().scope().clone(),
            revision: 9,
            step_id: StepId::new("verify").unwrap(),
            agent_id: AgentId::new("kit").unwrap(),
            result_id: ResultId::new("verify-1").unwrap(),
            evidence: EvidenceRef::new("ev-verify").unwrap(),
        }),
    ]);
    history
}

#[test]
fn open_activates_roots_and_rejects_cycles_and_unknown_inputs() {
    assert_eq!(OpenJob::WRITE_PRECONDITION, WritePrecondition::StreamUnchanged);
    TestCase::<OpenJob>::new()
        .given_no_history()
        .when(OpenJob::new(stream(), plan()))
        .then(opened_batch());

    assert_eq!(
        JobPlan::new(
            RequestId::new("bad").unwrap(),
            vec![
                StepDef {
                    id: StepId::new("a").unwrap(),
                    assignee: AgentId::new("remy").unwrap(),
                    depends_on: vec![Dependency::Step(StepId::new("b").unwrap())],
                },
                StepDef {
                    id: StepId::new("b").unwrap(),
                    assignee: AgentId::new("remy").unwrap(),
                    depends_on: vec![Dependency::Step(StepId::new("a").unwrap())],
                },
            ],
            vec![],
        ),
        Err(WorkflowError::CyclicPlan)
    );
    assert_eq!(
        JobPlan::new(
            RequestId::new("bad").unwrap(),
            vec![StepDef {
                id: StepId::new("a").unwrap(),
                assignee: AgentId::new("remy").unwrap(),
                depends_on: vec![Dependency::Step(StepId::new("missing").unwrap())],
            }],
            vec![],
        ),
        Err(WorkflowError::UnknownDependency)
    );

    for event in opened_batch() {
        assert_round_trips(event);
    }
}

#[test]
fn barriers_reviews_quorum_and_fenced_results() {
    let after_open = opened_batch();
    TestCase::<SubmitStepResult>::new()
        .given(after_open.clone())
        .when(SubmitStepResult::new(
            stream(),
            NonZeroU64::new(2).unwrap(),
            StepId::new("verify").unwrap(),
            AgentId::new("kit").unwrap(),
            ResultId::new("early").unwrap(),
            EvidenceRef::new("ev").unwrap(),
        ))
        .then_error(WorkflowError::PrerequisitesPending);

    TestCase::<SubmitStepResult>::new()
        .given(after_open.clone())
        .when(SubmitStepResult::new(
            stream(),
            NonZeroU64::new(2).unwrap(),
            StepId::new("fix").unwrap(),
            AgentId::new("ada").unwrap(),
            ResultId::new("fix-1").unwrap(),
            EvidenceRef::new("ev-fix").unwrap(),
        ))
        .then_error(WorkflowError::WrongAssignee);

    let after_fix = {
        let mut history = after_open.clone();
        history.push(WorkflowEvent::StepResultAccepted(StepResultAccepted {
            scope: stream().scope().clone(),
            revision: 3,
            step_id: StepId::new("fix").unwrap(),
            agent_id: AgentId::new("remy").unwrap(),
            result_id: ResultId::new("fix-1").unwrap(),
            evidence: EvidenceRef::new("ev-fix").unwrap(),
        }));
        history.push(WorkflowEvent::PanelActivated(PanelActivated {
            scope: stream().scope().clone(),
            revision: 4,
            panel_id: PanelId::new("reviews").unwrap(),
        }));
        history
    };

    TestCase::<SubmitStepResult>::new()
        .given(after_open)
        .when(SubmitStepResult::new(
            stream(),
            NonZeroU64::new(2).unwrap(),
            StepId::new("fix").unwrap(),
            AgentId::new("remy").unwrap(),
            ResultId::new("fix-1").unwrap(),
            EvidenceRef::new("ev-fix").unwrap(),
        ))
        .then([
            WorkflowEvent::StepResultAccepted(StepResultAccepted {
                scope: stream().scope().clone(),
                revision: 3,
                step_id: StepId::new("fix").unwrap(),
                agent_id: AgentId::new("remy").unwrap(),
                result_id: ResultId::new("fix-1").unwrap(),
                evidence: EvidenceRef::new("ev-fix").unwrap(),
            }),
            WorkflowEvent::PanelActivated(PanelActivated {
                scope: stream().scope().clone(),
                revision: 4,
                panel_id: PanelId::new("reviews").unwrap(),
            }),
        ]);

    TestCase::<SubmitReview>::new()
        .given(after_fix.clone())
        .when(SubmitReview::new(
            stream(),
            NonZeroU64::new(4).unwrap(),
            PanelId::new("reviews").unwrap(),
            AgentId::new("kit").unwrap(),
            ReviewId::new("r-kit").unwrap(),
            EvidenceRef::new("ev-kit").unwrap(),
        ))
        .then_error(WorkflowError::MismatchedReviewer);

    let after_ada = {
        let mut history = after_fix.clone();
        history.push(WorkflowEvent::ReviewRecorded(ReviewRecorded {
            scope: stream().scope().clone(),
            revision: 5,
            panel_id: PanelId::new("reviews").unwrap(),
            reviewer_id: AgentId::new("ada").unwrap(),
            review_id: ReviewId::new("r-ada").unwrap(),
            evidence: EvidenceRef::new("ev-ada").unwrap(),
        }));
        history
    };

    TestCase::<SubmitReview>::new()
        .given(after_fix)
        .when(SubmitReview::new(
            stream(),
            NonZeroU64::new(4).unwrap(),
            PanelId::new("reviews").unwrap(),
            AgentId::new("ada").unwrap(),
            ReviewId::new("r-ada").unwrap(),
            EvidenceRef::new("ev-ada").unwrap(),
        ))
        .then([WorkflowEvent::ReviewRecorded(ReviewRecorded {
            scope: stream().scope().clone(),
            revision: 5,
            panel_id: PanelId::new("reviews").unwrap(),
            reviewer_id: AgentId::new("ada").unwrap(),
            review_id: ReviewId::new("r-ada").unwrap(),
            evidence: EvidenceRef::new("ev-ada").unwrap(),
        })]);

    TestCase::<SubmitReview>::new()
        .given(after_ada.clone())
        .when(SubmitReview::new(
            stream(),
            NonZeroU64::new(5).unwrap(),
            PanelId::new("reviews").unwrap(),
            AgentId::new("ada").unwrap(),
            ReviewId::new("r-ada-2").unwrap(),
            EvidenceRef::new("ev-ada-2").unwrap(),
        ))
        .then_error(WorkflowError::Conflict);

    TestCase::<SubmitReview>::new()
        .given(after_ada.clone())
        .when(SubmitReview::new(
            stream(),
            NonZeroU64::new(5).unwrap(),
            PanelId::new("reviews").unwrap(),
            AgentId::new("sol").unwrap(),
            ReviewId::new("r-ada").unwrap(),
            EvidenceRef::new("ev-ada-2").unwrap(),
        ))
        .then_error(WorkflowError::Conflict);

    TestCase::<SubmitReview>::new()
        .given(after_ada.clone())
        .when(SubmitReview::new(
            stream(),
            NonZeroU64::new(5).unwrap(),
            PanelId::new("reviews").unwrap(),
            AgentId::new("sol").unwrap(),
            ReviewId::new("r-sol").unwrap(),
            EvidenceRef::new("ev-sol").unwrap(),
        ))
        .then([
            WorkflowEvent::ReviewRecorded(ReviewRecorded {
                scope: stream().scope().clone(),
                revision: 6,
                panel_id: PanelId::new("reviews").unwrap(),
                reviewer_id: AgentId::new("sol").unwrap(),
                review_id: ReviewId::new("r-sol").unwrap(),
                evidence: EvidenceRef::new("ev-sol").unwrap(),
            }),
            WorkflowEvent::PanelSatisfied(PanelSatisfied {
                scope: stream().scope().clone(),
                revision: 7,
                panel_id: PanelId::new("reviews").unwrap(),
            }),
            WorkflowEvent::StepActivated(StepActivated {
                scope: stream().scope().clone(),
                revision: 8,
                step_id: StepId::new("verify").unwrap(),
            }),
        ]);

    let ready = completed_history();

    TestCase::<SubmitStepResult>::new()
        .given(ready.clone())
        .when(SubmitStepResult::new(
            stream(),
            NonZeroU64::new(9).unwrap(),
            StepId::new("verify").unwrap(),
            AgentId::new("kit").unwrap(),
            ResultId::new("verify-1").unwrap(),
            EvidenceRef::new("ev-verify").unwrap(),
        ))
        .then_error(WorkflowError::Idempotent);

    TestCase::<SubmitStepResult>::new()
        .given(ready.clone())
        .when(SubmitStepResult::new(
            stream(),
            NonZeroU64::new(9).unwrap(),
            StepId::new("verify").unwrap(),
            AgentId::new("kit").unwrap(),
            ResultId::new("other").unwrap(),
            EvidenceRef::new("ev-other").unwrap(),
        ))
        .then_error(WorkflowError::DuplicateResult);

    let before_verify = {
        let mut history = ready.clone();
        history.pop();
        history
    };
    TestCase::<SubmitStepResult>::new()
        .given(before_verify.clone())
        .when(SubmitStepResult::new(
            stream(),
            NonZeroU64::new(7).unwrap(),
            StepId::new("verify").unwrap(),
            AgentId::new("kit").unwrap(),
            ResultId::new("late").unwrap(),
            EvidenceRef::new("ev-late").unwrap(),
        ))
        .then_error(WorkflowError::StaleRevision);

    TestCase::<CancelJob>::new()
        .given(before_verify)
        .when(CancelJob::new(stream(), NonZeroU64::new(8).unwrap()))
        .then([WorkflowEvent::Cancelled(trogon_team::JobCancelled {
            scope: stream().scope().clone(),
            revision: 9,
        })]);
}

#[test]
fn completed_open_plan_is_derived_and_blocks_cancel_without_rewriting_cancelled_history() {
    let completed = completed_history();
    let state = WorkflowState::replay(&stream(), &completed).unwrap();
    assert!(state.snapshot().is_completed());
    assert_eq!(state.revision(), Some(9));
    assert!(matches!(state.phase(), WorkflowPhase::Open { .. }));

    TestCase::<CancelJob>::new()
        .given(completed.clone())
        .when(CancelJob::new(stream(), NonZeroU64::new(9).unwrap()))
        .then_error(WorkflowError::Completed);
    TestCase::<CancelJob>::new()
        .given(completed.clone())
        .when(CancelJob::new(stream(), NonZeroU64::new(1).unwrap()))
        .then_error(WorkflowError::Completed);

    let mut cancelled_after_progress = completed[..4].to_vec();
    cancelled_after_progress.push(WorkflowEvent::Cancelled(trogon_team::JobCancelled {
        scope: stream().scope().clone(),
        revision: 5,
    }));

    let cancelled = WorkflowState::replay(&stream(), &cancelled_after_progress).unwrap();
    assert!(!cancelled.snapshot().is_completed());
    assert!(matches!(cancelled.phase(), WorkflowPhase::Cancelled { .. }));
    assert_eq!(cancelled.revision(), Some(5));
    TestCase::<CancelJob>::new()
        .given(cancelled_after_progress)
        .when(CancelJob::new(stream(), NonZeroU64::new(5).unwrap()))
        .then_error(WorkflowError::Idempotent);

    let mut completed_then_cancelled = completed;
    completed_then_cancelled.push(WorkflowEvent::Cancelled(trogon_team::JobCancelled {
        scope: stream().scope().clone(),
        revision: 10,
    }));
    let historical = WorkflowState::replay(&stream(), &completed_then_cancelled).unwrap();
    assert!(!historical.snapshot().is_completed());
    assert_eq!(historical.revision(), Some(10));
    assert!(matches!(historical.phase(), WorkflowPhase::Cancelled { .. }));

    assert!(!WorkflowSnapshot::default().is_completed());
    assert!(
        !WorkflowState::replay(&stream(), &opened_batch())
            .unwrap()
            .snapshot()
            .is_completed()
    );
}

#[test]
fn idempotent_open_and_replay_preserve_assignments() -> Result<(), Box<dyn std::error::Error>> {
    TestCase::<OpenJob>::new()
        .given(opened_batch())
        .when(OpenJob::new(stream(), plan()))
        .then_error(WorkflowError::Idempotent);

    let state = WorkflowState::replay(&stream(), &opened_batch()).unwrap();
    let WorkflowPhase::Open { steps, panels, plan } = state.phase() else {
        return Err("expected open job".into());
    };
    assert_eq!(plan.steps[0].assignee.as_str(), "remy");
    assert!(matches!(
        steps.get(&StepId::new("fix").unwrap()),
        Some(StepStatus::Active)
    ));
    assert!(matches!(
        steps.get(&StepId::new("verify").unwrap()),
        Some(StepStatus::Pending)
    ));
    assert!(matches!(
        panels.get(&PanelId::new("reviews").unwrap()),
        Some(PanelStatus::Pending)
    ));
    Ok(())
}

#[test]
fn untrusted_history_changed_retries_and_over_limit_writes_are_rejected() {
    let foreign = JobScope::new("elsewhere", "shop", "checkout", JobId::new("r17-verify").unwrap()).unwrap();
    let foreign_open = WorkflowEvent::Opened(JobOpened {
        scope: foreign.clone(),
        revision: 1,
        plan: plan(),
    });
    assert_eq!(
        WorkflowState::replay(&stream(), std::slice::from_ref(&foreign_open)),
        Err(WorkflowError::WrongStream)
    );
    TestCase::<CancelJob>::new()
        .given([foreign_open])
        .when(CancelJob::new(stream(), NonZeroU64::MIN))
        .then_error(WorkflowError::WrongStream);

    let mixed = [
        WorkflowEvent::Opened(JobOpened {
            scope: stream().scope().clone(),
            revision: 1,
            plan: plan(),
        }),
        WorkflowEvent::StepActivated(StepActivated {
            scope: foreign,
            revision: 2,
            step_id: StepId::new("build").unwrap(),
        }),
    ];
    assert_eq!(
        WorkflowState::replay(&stream(), &mixed),
        Err(WorkflowError::WrongStream)
    );

    let changed = JobPlan::new(
        RequestId::new("req-1").unwrap(),
        vec![StepDef {
            id: StepId::new("only").unwrap(),
            assignee: AgentId::new("remy").unwrap(),
            depends_on: vec![],
        }],
        vec![],
    )
    .unwrap();
    TestCase::<OpenJob>::new()
        .given(opened_batch())
        .when(OpenJob::new(stream(), changed))
        .then_error(WorkflowError::Conflict);

    let at_limit = WorkflowState::from_snapshot(WorkflowSnapshot {
        scope: Some(stream().scope().clone()),
        revision: Some(WORKFLOW_HISTORY_LIMIT.get()),
        phase: WorkflowPhase::Open {
            plan: plan(),
            steps: std::collections::BTreeMap::from([
                (StepId::new("build").unwrap(), StepStatus::Active),
                (StepId::new("verify").unwrap(), StepStatus::Pending),
            ]),
            panels: std::collections::BTreeMap::from([(PanelId::new("reviews").unwrap(), PanelStatus::Pending)]),
        },
    });
    assert_eq!(
        at_limit.evolve(&WorkflowEvent::StepResultAccepted(StepResultAccepted {
            scope: stream().scope().clone(),
            revision: WORKFLOW_HISTORY_LIMIT.get() + 1,
            step_id: StepId::new("build").unwrap(),
            agent_id: AgentId::new("remy").unwrap(),
            result_id: ResultId::new("build-1").unwrap(),
            evidence: EvidenceRef::new("ev-build").unwrap(),
        })),
        Err(WorkflowError::HistoryLimit)
    );
}
