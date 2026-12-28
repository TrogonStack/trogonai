#![allow(clippy::unwrap_used)]

use std::num::NonZeroU32;

use buffa::Message;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_nats::{WorkflowApi, WorkflowJetStreamStore, WorkflowStoreConfig};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams as wire;

use super::plan::{map_plan, participants};
use super::{Context, dispatch};

const TENANT: &str = "tenant";
const TEAM: &str = "checkout";
const JOB: &str = "r17-verify";

fn project() -> wire::ProjectId {
    wire::ProjectId { value: "shop".into() }
}

fn members() -> Vec<String> {
    vec!["remy".into(), "kit".into(), "ada".into(), "sol".into()]
}

fn wire_plan() -> wire::JobPlan {
    wire::JobPlan {
        request_id: Some("req-1".into()),
        steps: vec![
            wire::JobStepDef {
                step_id: Some("fix".into()),
                assignee_agent_id: Some("remy".into()),
                depends_on: vec![],
            },
            wire::JobStepDef {
                step_id: Some("verify".into()),
                assignee_agent_id: Some("kit".into()),
                depends_on: vec![
                    wire::JobDependency {
                        target: Some(wire::JobDependencyTarget::StepId("fix".into())),
                    },
                    wire::JobDependency {
                        target: Some(wire::JobDependencyTarget::PanelId("reviews".into())),
                    },
                ],
            },
        ],
        panels: vec![wire::JobPanelDef {
            panel_id: Some("reviews".into()),
            required_reviewer_ids: vec!["ada".into(), "sol".into()],
            quorum: Some(2),
            depends_on: vec![wire::JobDependency {
                target: Some(wire::JobDependencyTarget::StepId("fix".into())),
            }],
        }],
    }
}

fn open_body() -> Vec<u8> {
    wire::OpenJobRequest {
        project_id: project().into(),
        team_id: wire::TeamId {
            value: Some(TEAM.into()),
        }
        .into(),
        job_id: Some(JOB.into()),
        plan: wire_plan().into(),
    }
    .encode_to_vec()
}

fn get_body() -> Vec<u8> {
    wire::GetJobRequest {
        project_id: project().into(),
        team_id: wire::TeamId {
            value: Some(TEAM.into()),
        }
        .into(),
        job_id: Some(JOB.into()),
    }
    .encode_to_vec()
}

fn submit_result_body(revision: u64) -> Vec<u8> {
    wire::SubmitStepResultRequest {
        project_id: project().into(),
        team_id: wire::TeamId {
            value: Some(TEAM.into()),
        }
        .into(),
        job_id: Some(JOB.into()),
        expected_revision: Some(revision),
        step_id: Some("fix".into()),
        result_id: Some("fix-1".into()),
        evidence_ref: Some("ev-fix".into()),
    }
    .encode_to_vec()
}

fn cancel_body(revision: u64) -> Vec<u8> {
    wire::CancelJobRequest {
        project_id: project().into(),
        team_id: wire::TeamId {
            value: Some(TEAM.into()),
        }
        .into(),
        job_id: Some(JOB.into()),
        expected_revision: Some(revision),
    }
    .encode_to_vec()
}

async fn api() -> (JetStreamTestServer, WorkflowApi<WorkflowJetStreamStore>) {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = WorkflowStoreConfig::new(
        wire::TenantId { value: TENANT.into() },
        NonZeroU32::new(1_048_576).unwrap(),
    )
    .unwrap();
    let store = WorkflowJetStreamStore::open(broker.jetstream().await, &config)
        .await
        .unwrap();
    (broker, WorkflowApi::new(store))
}

#[test]
fn plan_requires_current_members_and_preserves_dependencies() {
    let plan = map_plan(wire_plan()).unwrap();
    assert_eq!(
        participants(&plan).into_iter().collect::<Vec<_>>(),
        vec!["ada", "kit", "remy", "sol"]
    );
    assert_eq!(plan.steps[1].depends_on.len(), 2);
    assert_eq!(plan.panels[0].quorum.get(), 2);
}

#[tokio::test]
async fn admin_opens_gets_and_cancels_while_agents_are_fenced() {
    let (_broker, api) = api().await;
    let project = project();
    let members = members();

    let opened = dispatch(
        &api,
        Context {
            project: &project,
            team: TEAM,
            tenant: TENANT,
            agent: None,
            members: &members,
        },
        "OpenJob",
        &open_body(),
    )
    .await
    .unwrap();
    let opened = wire::OpenJobResponse::decode_from_slice(&opened).unwrap();
    let job = opened.job.as_option().unwrap();
    assert_eq!(job.status.as_deref(), Some("open"));
    assert_eq!(job.job_id.as_deref(), Some(JOB));
    assert!(job.revision.unwrap() >= 2);
    assert_eq!(job.steps.len(), 2);
    assert_eq!(job.steps[0].status.as_deref(), Some("active"));
    assert_eq!(job.panels[0].status.as_deref(), Some("pending"));

    assert_eq!(
        dispatch(
            &api,
            Context {
                project: &project,
                team: TEAM,
                tenant: TENANT,
                agent: Some("remy"),
                members: &members
            },
            "OpenJob",
            &open_body(),
        )
        .await,
        Err(Error::Denied)
    );
    assert_eq!(
        dispatch(
            &api,
            Context {
                project: &project,
                team: TEAM,
                tenant: TENANT,
                agent: None,
                members: &members
            },
            "SubmitStepResult",
            &submit_result_body(job.revision.unwrap()),
        )
        .await,
        Err(Error::Denied)
    );
    assert_eq!(
        dispatch(
            &api,
            Context {
                project: &project,
                team: TEAM,
                tenant: TENANT,
                agent: Some("outsider"),
                members: &members
            },
            "GetJob",
            &get_body(),
        )
        .await,
        Err(Error::Denied)
    );
    assert_eq!(
        dispatch(
            &api,
            Context {
                project: &project,
                team: TEAM,
                tenant: TENANT,
                agent: Some("ghost"),
                members: &["ghost".into()]
            },
            "GetJob",
            &get_body(),
        )
        .await,
        Err(Error::Denied)
    );

    let for_remy = dispatch(
        &api,
        Context {
            project: &project,
            team: TEAM,
            tenant: TENANT,
            agent: Some("remy"),
            members: &members,
        },
        "GetJob",
        &get_body(),
    )
    .await
    .unwrap();
    let for_remy = wire::GetJobResponse::decode_from_slice(&for_remy).unwrap();
    assert_eq!(for_remy.job.as_option().unwrap().status.as_deref(), Some("open"));

    let submitted = dispatch(
        &api,
        Context {
            project: &project,
            team: TEAM,
            tenant: TENANT,
            agent: Some("remy"),
            members: &members,
        },
        "SubmitStepResult",
        &submit_result_body(job.revision.unwrap()),
    )
    .await
    .unwrap();
    let submitted = wire::SubmitStepResultResponse::decode_from_slice(&submitted).unwrap();
    let after = submitted.job.as_option().unwrap();
    assert_eq!(after.steps[0].status.as_deref(), Some("completed"));
    assert_eq!(after.steps[0].result_id.as_deref(), Some("fix-1"));
    assert_eq!(after.steps[0].evidence_ref.as_deref(), Some("ev-fix"));
    assert_eq!(after.panels[0].status.as_deref(), Some("active"));

    assert_eq!(
        dispatch(
            &api,
            Context {
                project: &project,
                team: TEAM,
                tenant: TENANT,
                agent: Some("kit"),
                members: &members
            },
            "SubmitStepResult",
            &submit_result_body(after.revision.unwrap()),
        )
        .await,
        Err(Error::Denied)
    );

    let cancelled = dispatch(
        &api,
        Context {
            project: &project,
            team: TEAM,
            tenant: TENANT,
            agent: None,
            members: &members,
        },
        "CancelJob",
        &cancel_body(after.revision.unwrap()),
    )
    .await
    .unwrap();
    let cancelled = wire::CancelJobResponse::decode_from_slice(&cancelled).unwrap();
    assert_eq!(cancelled.job.as_option().unwrap().status.as_deref(), Some("cancelled"));
}

#[tokio::test]
async fn open_rejects_foreign_scope_and_unknown_participants() {
    let (_broker, api) = api().await;
    let project = project();
    let members = members();

    let mut body = wire::OpenJobRequest {
        project_id: wire::ProjectId { value: "other".into() }.into(),
        team_id: wire::TeamId {
            value: Some(TEAM.into()),
        }
        .into(),
        job_id: Some(JOB.into()),
        plan: wire_plan().into(),
    }
    .encode_to_vec();
    assert_eq!(
        dispatch(
            &api,
            Context {
                project: &project,
                team: TEAM,
                tenant: TENANT,
                agent: None,
                members: &members
            },
            "OpenJob",
            &body
        )
        .await,
        Err(Error::Denied)
    );

    body = open_body();
    assert_eq!(
        dispatch(
            &api,
            Context {
                project: &project,
                team: TEAM,
                tenant: TENANT,
                agent: None,
                members: &["remy".into(), "kit".into()]
            },
            "OpenJob",
            &body,
        )
        .await,
        Err(Error::Denied)
    );

    assert_eq!(
        dispatch(
            &api,
            Context {
                project: &project,
                team: TEAM,
                tenant: TENANT,
                agent: None,
                members: &members
            },
            "NoSuchMethod",
            &body
        )
        .await,
        Err(Error::NotFound)
    );
}

#[test]
fn job_plan_limits_apply_before_an_activation_batch_is_written() {
    let mut plan = wire_plan();
    plan.steps[0].step_id = Some("x".repeat(129));
    assert_eq!(map_plan(plan), Err(Error::InvalidInput));

    let mut plan = wire_plan();
    plan.panels[0].required_reviewer_ids = (0..129).map(|i| format!("reviewer-{i}")).collect();
    assert_eq!(map_plan(plan), Err(Error::InvalidInput));

    let mut plan = wire_plan();
    plan.steps.extend((0..62).map(|i| wire::JobStepDef {
        step_id: Some(format!("extra-{i}")),
        assignee_agent_id: Some("kit".into()),
        depends_on: Vec::new(),
    }));
    assert_eq!(map_plan(plan), Err(Error::InvalidInput));
}
