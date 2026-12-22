use super::{Gateway, Store, TestAuthority, api, common};
use anyhow::Result;
use connectrpc::{ErrorCode, Protocol};
use std::sync::Arc;
use ulid::Ulid;

fn github_binding(board: &str) -> api::BindGatewayLocationRequest {
    api::BindGatewayLocationRequest {
        board_id: board.into(),
        integration: buffa::MessageField::some(api::GatewayIntegration {
            source: "github".into(),
            integration_id: "app".into(),
            ..Default::default()
        }),
        location: buffa::MessageField::some(api::GatewayLocation {
            location: Some(api::gateway_location::Location::GithubRepository(Box::new(
                api::GatewayGitHubRepository {
                    repository_id: 42,
                    ..Default::default()
                },
            ))),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn rule() -> api::GitHubAutomationRule {
    let target = |status: api::IssueStatus, step_id: &str| api::GitHubWorkflowTarget {
        base_status: status.into(),
        step_id: Some(step_id.into()),
        ..Default::default()
    };
    api::GitHubAutomationRule {
        id: "github-default".into(),
        enabled: true,
        integration_id: "app".into(),
        repository_id: 42,
        allowed_base_branch: "main".into(),
        required_approvals: 1,
        draft_target: buffa::MessageField::some(target(api::IssueStatus::InProgress, "wfs_draft-step")),
        review_target: buffa::MessageField::some(target(api::IssueStatus::InReview, "wfs_review-step")),
        merge_target: buffa::MessageField::some(target(api::IssueStatus::Done, "wfs_done-step")),
        ..Default::default()
    }
}

async fn create_step(
    owner: &board_client::BoardClient,
    board: &str,
    step_id: &str,
    name: &str,
    base_status: api::IssueStatus,
    position: u32,
    if_revision: u64,
) -> Result<api::BoardWorkflow> {
    Ok(owner
        .create_board_workflow_step(api::CreateBoardWorkflowStepRequest {
            board_id: board.into(),
            if_revision,
            step_id: step_id.into(),
            name: name.into(),
            base_status: base_status.into(),
            position: Some(position),
            make_default: false,
            ..Default::default()
        })
        .await?
        .into_owned())
}

#[tokio::test]
async fn github_automation_api_requires_maintainers_and_round_trips_rule_links_and_references() -> Result<()> {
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
    let observer = board_client::connect(&endpoint, Protocol::Grpc, Some(&auth.observer), None)?;
    let board = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
    owner
        .mutate_board(serde_json::from_value(
            serde_json::json!({"boardId":board,"createName":"Automation"}),
        )?)
        .await?;
    owner.bind_gateway_location(github_binding(&board)).await?;
    let mut workflow_revision = 0;
    for (step_id, name, base_status, position) in [
        ("wfs_draft-step", "Draft", api::IssueStatus::InProgress, 3),
        ("wfs_review-step", "Review", api::IssueStatus::InReview, 4),
        ("wfs_done-step", "Done custom", api::IssueStatus::Done, 5),
    ] {
        let workflow = create_step(&owner, &board, step_id, name, base_status, position, workflow_revision).await?;
        workflow_revision = workflow.revision;
    }
    let issue = owner
        .create_issue(serde_json::from_value(serde_json::json!({
            "boardId": board,
            "channel": "eng",
            "title": "Verified merge",
            "status": "ISSUE_STATUS_IN_PROGRESS"
        }))?)
        .await?
        .into_owned();

    let saved = owner
        .save_git_hub_automation_rule(api::SaveGitHubAutomationRuleRequest {
            board_id: board.clone(),
            if_revision: 0,
            rule: buffa::MessageField::some(rule()),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(saved.revision, 1);
    assert!(saved.enabled);

    let workflow = owner
        .get_board_workflow(api::GetBoardWorkflowRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(
        workflow
            .steps
            .iter()
            .find(|step| step.id == "wfs_review-step")
            .unwrap()
            .rule_count,
        1
    );

    let mut invalid_rule = rule();
    invalid_rule.review_target = buffa::MessageField::some(api::GitHubWorkflowTarget {
        base_status: api::IssueStatus::InReview.into(),
        step_id: Some("wfs_missing-step".into()),
        ..Default::default()
    });
    let invalid = owner
        .save_git_hub_automation_rule(api::SaveGitHubAutomationRuleRequest {
            board_id: board.clone(),
            if_revision: saved.revision,
            rule: buffa::MessageField::some(invalid_rule),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(invalid.code, ErrorCode::InvalidArgument);

    let cleared = owner
        .clear_board_workflow_reference(api::ClearBoardWorkflowReferenceRequest {
            board_id: board.clone(),
            if_revision: workflow.revision,
            reference_id: "github-automation:github-default:draft".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(cleared.code, ErrorCode::InvalidArgument);
    let replaced = owner
        .set_board_workflow_reference(api::SetBoardWorkflowReferenceRequest {
            board_id: board.clone(),
            if_revision: workflow.revision,
            reference_id: "github-automation:github-default:manual".into(),
            kind: "github_automation".into(),
            step_id: "wfs_draft-step".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(replaced.code, ErrorCode::InvalidArgument);

    let mismatch = owner
        .retire_board_workflow_step(api::RetireBoardWorkflowStepRequest {
            board_id: board.clone(),
            if_revision: workflow.revision,
            step_id: "wfs_review-step".into(),
            replacement_step_id: None,
            confirmed_issue_count: 0,
            confirmed_rule_count: 0,
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(mismatch.code, ErrorCode::Aborted);
    let required = owner
        .retire_board_workflow_step(api::RetireBoardWorkflowStepRequest {
            board_id: board.clone(),
            if_revision: workflow.revision,
            step_id: "wfs_review-step".into(),
            replacement_step_id: None,
            confirmed_issue_count: 0,
            confirmed_rule_count: 1,
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(required.code, ErrorCode::FailedPrecondition);
    let workflow = create_step(
        &owner,
        &board,
        "wfs_review-step-2",
        "Review replacement",
        api::IssueStatus::InReview,
        6,
        workflow.revision,
    )
    .await?;
    let retired = owner
        .retire_board_workflow_step(api::RetireBoardWorkflowStepRequest {
            board_id: board.clone(),
            if_revision: workflow.revision,
            step_id: "wfs_review-step".into(),
            replacement_step_id: Some("wfs_review-step-2".into()),
            confirmed_issue_count: 0,
            confirmed_rule_count: 1,
            ..Default::default()
        })
        .await?
        .into_owned();
    assert!(
        retired
            .steps
            .iter()
            .any(|step| step.id == "wfs_review-step" && step.retired)
    );
    assert_eq!(
        retired
            .steps
            .iter()
            .find(|step| step.id == "wfs_review-step-2")
            .unwrap()
            .rule_count,
        1
    );

    let link = owner
        .save_git_hub_issue_link(api::SaveGitHubIssueLinkRequest {
            board_id: board.clone(),
            issue_id: issue.id.clone(),
            repository_id: 42,
            pull_number: 7,
            if_revision: 0,
            role: "closing".into(),
            confirmed: true,
            ..Default::default()
        })
        .await?
        .into_owned();
    assert!(link.confirmed);
    assert_eq!(link.confirmed_by, "owner");

    let snapshot = owner
        .get_git_hub_automation(api::GetGitHubAutomationRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(snapshot.links.len(), 1);
    assert_eq!(snapshot.links[0].pull_number, 7);
    assert_eq!(snapshot.target_references.len(), 3);
    let expected = [
        ("draft", "wfs_draft-step"),
        ("ready_for_review", "wfs_review-step"),
        ("merged", "wfs_done-step"),
    ];
    for (transition, step_id) in expected {
        assert!(
            snapshot.target_references.iter().any(|reference| {
                reference.transition == transition && reference.step_id.as_deref() == Some(step_id)
            })
        );
    }

    let denied = observer
        .get_git_hub_automation(api::GetGitHubAutomationRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(denied.code, ErrorCode::PermissionDenied);
    let denied = observer
        .save_git_hub_issue_link(api::SaveGitHubIssueLinkRequest {
            board_id: board.clone(),
            issue_id: issue.id.clone(),
            repository_id: 42,
            pull_number: 8,
            if_revision: 0,
            role: "closing".into(),
            confirmed: true,
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(denied.code, ErrorCode::NotFound);

    let revoked = owner
        .revoke_git_hub_issue_link(api::RevokeGitHubIssueLinkRequest {
            board_id: board.clone(),
            issue_id: issue.id,
            repository_id: 42,
            pull_number: 7,
            if_revision: link.revision,
            ..Default::default()
        })
        .await;
    assert!(revoked.is_ok());
    let snapshot = owner
        .get_git_hub_automation(api::GetGitHubAutomationRequest {
            board_id: board,
            ..Default::default()
        })
        .await?
        .into_owned();
    assert!(snapshot.links.is_empty());
    server.abort();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node, Playwright and Chromium"]
async fn github_automation_in_chromium() -> Result<()> {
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
    let server = tokio::spawn(async move { axum::serve(listener, super::with_dashboard(gateway.router())).await });
    let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let board = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
    owner
        .mutate_board(serde_json::from_value(
            serde_json::json!({"boardId":board,"createName":"Automation"}),
        )?)
        .await?;
    owner.bind_gateway_location(github_binding(&board)).await?;
    let issue = owner
        .create_issue(serde_json::from_value(serde_json::json!({
            "boardId": board,
            "channel": "eng",
            "title": "Browser verified merge",
            "status": "ISSUE_STATUS_IN_PROGRESS"
        }))?)
        .await?
        .into_owned();
    let mut workflow_revision = 0;
    for (step_id, name, base_status, position) in [
        ("wfs_implementing-step", "Implementing", api::IssueStatus::InProgress, 3),
        ("wfs_review-step", "Review", api::IssueStatus::InReview, 4),
        ("wfs_done-step", "Done custom", api::IssueStatus::Done, 5),
    ] {
        let workflow = create_step(&owner, &board, step_id, name, base_status, position, workflow_revision).await?;
        workflow_revision = workflow.revision;
    }
    owner
        .mutate_board(serde_json::from_value(serde_json::json!({
            "boardId": board,
            "grant": {
                "id": "observer-read",
                "pattern": "eng",
                "grantee": {"person": "observer"},
                "permissions": ["PERMISSION_READ", "PERMISSION_POST"]
            }
        }))?)
        .await?;
    owner
        .mutate_board(serde_json::from_value(serde_json::json!({
            "boardId": board,
            "grant": {
                "id": "owner-eng",
                "pattern": "eng",
                "grantee": {"person": "owner"},
                "permissions": [
                    "PERMISSION_READ",
                    "PERMISSION_POST",
                    "PERMISSION_LABEL",
                    "PERMISSION_MANAGE",
                    "PERMISSION_REACT"
                ]
            }
        }))?)
        .await?;
    let status = std::process::Command::new("node")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/sdk/github-automation.mjs"))
        .env("BOARD_ENDPOINT", &endpoint)
        .env("BOARD_ID", &board)
        .env("BOARD_TOKEN", &auth.owner)
        .env("BOARD_TEST_READER", &auth.observer)
        .env("BOARD_ISSUE_ID", &issue.id)
        .status()?;
    anyhow::ensure!(status.success(), "GitHub automation browser workflow failed");

    let snapshot = owner
        .get_git_hub_automation(api::GetGitHubAutomationRequest {
            board_id: board,
            ..Default::default()
        })
        .await?
        .into_owned();
    let rule = snapshot.rule.as_option().unwrap();
    assert!(rule.enabled);
    assert_eq!(rule.required_approvals, 1);
    assert_eq!(
        rule.review_target.as_option().unwrap().step_id.as_deref(),
        Some("wfs_review-step")
    );
    assert_eq!(snapshot.links.len(), 1);
    assert!(snapshot.links[0].confirmed);
    assert_eq!(snapshot.links[0].pull_number, 7);
    assert_eq!(snapshot.target_references.len(), 3);
    assert_eq!(snapshot.pending_verifications.len(), 1);
    server.abort();
    Ok(())
}
