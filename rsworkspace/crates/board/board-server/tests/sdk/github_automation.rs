use super::{Gateway, Store, TestAuthority, api, common};
use anyhow::Result;
use board_server::auth::Authority;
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
    let target = |status| api::GitHubWorkflowTarget {
        base_status: status.into(),
        step_id: Some("custom-step".into()),
        ..Default::default()
    };
    api::GitHubAutomationRule {
        id: "github-default".into(),
        enabled: true,
        integration_id: "app".into(),
        repository_id: 42,
        allowed_base_branch: "main".into(),
        required_approvals: 1,
        draft_target: buffa::MessageField::some(target(api::IssueStatus::InProgress)),
        review_target: buffa::MessageField::some(target(api::IssueStatus::InReview)),
        merge_target: buffa::MessageField::some(target(api::IssueStatus::Done)),
        ..Default::default()
    }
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
    let board = format!("brd-{}", Ulid::generate().to_string().to_lowercase());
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
            "title": "Verified merge",
            "status": "ISSUE_STATUS_IN_PROGRESS"
        }))?)
        .await?
        .into_owned();

    let saved = owner
        .save_github_automation_rule(api::SaveGitHubAutomationRuleRequest {
            board_id: board.clone(),
            if_revision: 0,
            rule: buffa::MessageField::some(rule()),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(saved.revision, 1);
    assert!(saved.enabled);

    let link = owner
        .save_github_issue_link(api::SaveGitHubIssueLinkRequest {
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
    assert_eq!(link.confirmed_by, auth.owner);

    let snapshot = owner
        .get_github_automation(api::GetGitHubAutomationRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(snapshot.links.len(), 1);
    assert_eq!(snapshot.links[0].pull_number, 7);
    assert_eq!(snapshot.target_references.len(), 3);
    assert!(
        snapshot
            .target_references
            .iter()
            .all(|reference| reference.step_id.as_deref() == Some("custom-step"))
    );

    let denied = observer
        .get_github_automation(api::GetGitHubAutomationRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(denied.code, ErrorCode::PermissionDenied);
    let denied = observer
        .save_github_issue_link(api::SaveGitHubIssueLinkRequest {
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
    assert_eq!(denied.code, ErrorCode::PermissionDenied);

    let revoked = owner
        .revoke_github_issue_link(api::RevokeGitHubIssueLinkRequest {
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
        .get_github_automation(api::GetGitHubAutomationRequest {
            board_id: board,
            ..Default::default()
        })
        .await?
        .into_owned();
    assert!(snapshot.links.is_empty());
    server.abort();
    Ok(())
}
