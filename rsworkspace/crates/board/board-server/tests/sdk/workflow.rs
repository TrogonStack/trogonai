use super::{Gateway, Store, TestAuthority, api, common};
use connectrpc::{ErrorCode, Protocol};
use std::sync::Arc;
use ulid::Ulid;

#[tokio::test]
async fn workflow_api_is_authenticated_configurable_and_compatible() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let gateway = Gateway {
        store: Store::open(broker.jetstream().await).await?,
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
    let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let reader = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.observer), None)?;
    let board = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
    owner
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Workflow".into())),
            ..Default::default()
        })
        .await?;

    let initial = owner
        .get_board_workflow(api::GetBoardWorkflowRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(initial.revision, 0);
    assert_eq!(initial.steps.len(), 7);
    assert!(initial.can_edit);
    assert_eq!(
        reader
            .get_board_workflow(api::GetBoardWorkflowRequest {
                board_id: board.clone(),
                ..Default::default()
            })
            .await
            .unwrap_err()
            .code,
        ErrorCode::PermissionDenied
    );

    for invalid in ["investigating", "wfs_", " "] {
        let error = owner
            .create_board_workflow_step(api::CreateBoardWorkflowStepRequest {
                board_id: board.clone(),
                step_id: invalid.into(),
                name: "Investigating".into(),
                base_status: api::IssueStatus::InProgress.into(),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
    }

    let workflow = owner
        .create_board_workflow_step(api::CreateBoardWorkflowStepRequest {
            board_id: board.clone(),
            if_revision: 0,
            step_id: "wfs_api-investigating".into(),
            name: "Investigating".into(),
            base_status: api::IssueStatus::InProgress.into(),
            position: Some(3),
            make_default: false,
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(workflow.revision, 1);
    let workflow = owner
        .create_board_workflow_step(api::CreateBoardWorkflowStepRequest {
            board_id: board.clone(),
            if_revision: 1,
            name: "Implementing".into(),
            base_status: api::IssueStatus::InProgress.into(),
            position: Some(4),
            make_default: false,
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(workflow.revision, 2);
    let generated = &workflow
        .steps
        .iter()
        .find(|step| step.name == "Implementing")
        .unwrap()
        .id;
    assert!(generated.starts_with("wfs_"));
    assert_eq!(
        owner
            .create_board_workflow_step(api::CreateBoardWorkflowStepRequest {
                board_id: board.clone(),
                if_revision: 2,
                step_id: "wfs_api-duplicate".into(),
                name: "Investigating".into(),
                base_status: api::IssueStatus::InProgress.into(),
                position: Some(5),
                make_default: false,
                ..Default::default()
            })
            .await
            .unwrap_err()
            .code,
        ErrorCode::AlreadyExists
    );
    let stale = owner
        .update_board_workflow_step(api::UpdateBoardWorkflowStepRequest {
            board_id: board.clone(),
            step_id: "wfs_api-investigating".into(),
            if_revision: 0,
            name: Some("Research".into()),
            position: None,
            make_default: false,
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(stale.code, ErrorCode::Aborted);
    let latest = owner
        .get_board_workflow(api::GetBoardWorkflowRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(latest.revision, 2);
    assert_eq!(
        latest
            .steps
            .iter()
            .find(|step| step.id == "wfs_api-investigating")
            .unwrap()
            .name,
        "Investigating"
    );
    assert_eq!(
        reader
            .update_board_workflow_step(api::UpdateBoardWorkflowStepRequest {
                board_id: board.clone(),
                step_id: "wfs_api-investigating".into(),
                if_revision: latest.revision,
                name: Some("Reader".into()),
                position: None,
                make_default: false,
                ..Default::default()
            })
            .await
            .unwrap_err()
            .code,
        ErrorCode::PermissionDenied
    );

    let issue = owner
        .create_issue(api::CreateIssueRequest {
            board_id: board.clone(),
            channel: "eng".into(),
            title: "Move me".into(),
            status: api::IssueStatus::InProgress.into(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(issue.status.as_known(), Some(api::IssueStatus::InProgress));
    assert_eq!(issue.workflow_step_id.as_deref(), Some("wfs_in-progress"));
    let started_at = issue.started_at_ms;
    assert!(started_at.is_some());
    let moved = owner
        .update_issue(api::UpdateIssueRequest {
            board_id: board.clone(),
            issue_id: issue.id.clone(),
            if_revision: Some(issue.revision),
            patch: Some(api::IssuePatch {
                workflow_step_id: Some("wfs_api-investigating".into()),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(moved.status.as_known(), Some(api::IssueStatus::InProgress));
    assert_eq!(moved.workflow_step_id.as_deref(), Some("wfs_api-investigating"));
    assert_eq!(moved.started_at_ms, started_at);

    let filtered = owner
        .get_repository_board(api::GetRepositoryBoardRequest {
            board_id: board.clone(),
            filter: Some(api::IssueFilter {
                workflow_step_ids: vec!["wfs_api-investigating".into()],
                ..Default::default()
            })
            .into(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert!(filtered.workflow_columns.iter().any(|column| {
        column
            .step
            .as_option()
            .is_some_and(|step| step.id == "wfs_api-investigating")
            && column.issues.iter().any(|issue| issue.id == moved.id)
    }));
    assert!(filtered.workflow_columns.iter().any(|column| {
        column.step.as_option().is_some_and(|step| &step.id == generated) && column.issues.is_empty()
    }));
    server.abort();
    Ok(())
}
