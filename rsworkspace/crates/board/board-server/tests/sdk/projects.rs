use super::{Gateway, Store, TestAuthority, api, common};
use board_client::BoardClient;
use connectrpc::{ErrorCode, Protocol};
use serde_json::{Value, from_value, json};
use std::sync::Arc;
use ulid::Ulid;

struct Fixture {
    broker: common::Server,
    endpoint: String,
    home: String,
    other: String,
    auth: Arc<TestAuthority>,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

async fn serve(
    broker: &common::Server,
    auth: Arc<TestAuthority>,
) -> anyhow::Result<(String, tokio::task::JoinHandle<std::io::Result<()>>)> {
    let gateway = Gateway {
        store: Store::open(broker.jetstream().await).await?,
        auth,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    Ok((
        endpoint,
        tokio::spawn(async move { axum::serve(listener, gateway.router()).await }),
    ))
}

impl Fixture {
    async fn start() -> anyhow::Result<Self> {
        let broker = common::Server::start_dedicated().await;
        let auth = Arc::new(TestAuthority {
            owner: Ulid::generate().to_string(),
            observer: Ulid::generate().to_string(),
        });
        let (endpoint, server) = serve(&broker, auth.clone()).await?;
        let board_id = || format!("brd-{}", Ulid::generate().to_string().to_ascii_lowercase());
        let fixture = Self {
            broker,
            endpoint,
            home: board_id(),
            other: board_id(),
            auth,
            server,
        };
        let owner = fixture.owner()?;
        for board in [&fixture.home, &fixture.other] {
            owner
                .mutate_board(from_value(json!({"boardId":board,"createName":"Operations"}))?)
                .await?;
        }
        owner
            .mutate_board(from_value(json!({
                "boardId":fixture.home,
                "grant":{"id":"reader","pattern":"*","grantee":{"person":"observer"},"permissions":["PERMISSION_READ"]}
            }))?)
            .await?;
        for (board, title) in [
            (&fixture.home, "Fix billing"),
            (&fixture.home, "Repeat report"),
            (&fixture.other, "Private follow-up"),
        ] {
            owner
                .create_issue(api::CreateIssueRequest {
                    board_id: board.clone(),
                    channel: "public".into(),
                    title: title.into(),
                    status: api::IssueStatus::InProgress.into(),
                    ..Default::default()
                })
                .await?;
        }
        owner
            .close_issue(from_value(json!({
                "boardId":fixture.home,"issueId":"2","reason":"ISSUE_CLOSE_REASON_DUPLICATE","duplicateOf":"1"
            }))?)
            .await?;
        owner
            .update_issue(from_value(json!({
                "boardId":fixture.home,"issueId":"1","patch":{"status":"ISSUE_STATUS_DONE"}
            }))?)
            .await?;
        Ok(fixture)
    }

    fn owner(&self) -> anyhow::Result<BoardClient> {
        Ok(board_client::connect(
            &self.endpoint,
            Protocol::Connect,
            Some(&self.auth.owner),
            None,
        )?)
    }

    async fn restart(&mut self) -> anyhow::Result<()> {
        self.server.abort();
        let _ = (&mut self.server).await;
        (self.endpoint, self.server) = serve(&self.broker, self.auth.clone()).await?;
        Ok(())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn change(
    board: &str,
    project: &api::BoardProject,
    mut action: Value,
) -> anyhow::Result<api::ChangeBoardProjectRequest> {
    action["boardId"] = json!(board);
    action["projectId"] = json!(project.id);
    action["ifRevision"] = json!(project.revision.to_string());
    Ok(from_value(action)?)
}

#[tokio::test]
async fn board_project_sdk_filters_cross_board_progress_after_restart() -> anyhow::Result<()> {
    let mut fixture = Fixture::start().await?;
    let owner = fixture.owner()?;
    let home = fixture.home.clone();
    let create: api::CreateBoardProjectRequest = from_value(json!({
        "boardId":home,"projectId":format!("bpr-{}",Ulid::generate().to_string().to_lowercase()),
        "name":"Billing reliability","leadId":"owner","outcome":"No missed invoices",
        "startDate":"2026-01-01","targetDate":"2026-04-01"
    }))?;
    let empty = owner.create_board_project(create.clone()).await?.into_owned();
    assert_eq!(empty.progress.as_option().unwrap().percent_completed, None);
    assert_eq!(owner.create_board_project(create).await?.into_owned().id, empty.id);
    let request = change(
        &home,
        &empty,
        json!({"link":{"issues":[
            {"boardId":home,"issueId":"1"},{"boardId":home,"issueId":"1"},
            {"boardId":home,"issueId":"2"},{"boardId":fixture.other,"issueId":"1"}
        ]}}),
    )?;
    let linked = owner.change_board_project(request).await?.into_owned();
    assert_eq!(linked.members.len(), 3);
    let progress = linked.progress.as_option().unwrap();
    assert_eq!(progress.percent_completed, Some(50));
    assert_eq!((progress.completed_members, progress.eligible_members), (1, 2));
    let request = change(
        &home,
        &linked,
        json!({"healthUpdate":{
            "id":"risk","health":"at_risk","explanation":"Review pending","occurredOn":"2026-02-01"
        }}),
    )?;
    let posted = owner.change_board_project(request.clone()).await?.into_owned();
    fixture.restart().await?;
    let owner = fixture.owner()?;
    let replayed = owner.change_board_project(request).await?.into_owned();
    assert_eq!(replayed.revision, posted.revision);
    assert_eq!(replayed.health_updates.len(), 1);
    assert_eq!(replayed.health_updates[0].author, "owner");
    assert_eq!(replayed.progress, posted.progress);
    let reader = board_client::connect(&fixture.endpoint, Protocol::Grpc, Some(&fixture.auth.observer), None)?;
    let visible = reader
        .get_board_project(from_value(json!({"boardId":home,"projectId":linked.id}))?)
        .await?
        .into_owned();
    assert!(!visible.can_edit);
    assert_eq!(visible.members.len(), 2);
    assert!(visible.members.iter().all(|member| member.board_id == home));
    let scoped = visible.progress.as_option().unwrap();
    assert_eq!(scoped.calculation_scope, progress.calculation_scope);
    assert_eq!(scoped.percent_completed, Some(100));
    assert_eq!(scoped.visible_members, 2);
    let complete = change(&home, &visible, json!({"lifecycle":"completed"}))?;
    assert_eq!(
        reader.change_board_project(complete.clone()).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    owner.change_board_project(complete).await?;
    owner
        .reopen_issue(from_value(
            json!({"boardId":home,"issueId":"1","status":"ISSUE_STATUS_IN_PROGRESS"}),
        )?)
        .await?;
    let list = reader
        .list_board_projects(from_value(json!({"boardId":home}))?)
        .await?
        .into_owned();
    assert_eq!(list.projects.len(), 1);
    let reopened = &list.projects[0];
    assert_eq!(reopened.progress.as_option().unwrap().percent_completed, Some(0));
    assert_eq!(reopened.lifecycle, "completed");
    assert_eq!(reopened.latest_health_update_id.as_deref(), Some("risk"));
    Ok(())
}

#[tokio::test]
async fn board_project_rest_archives_one_plan_without_changing_another() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let owner = fixture.owner()?;
    let http = reqwest::Client::new();
    let path = format!("{}/v1/boards/{}/projects", fixture.endpoint, fixture.home);
    let mut projects = Vec::new();
    for name in ["Billing reliability", "Quarterly delivery"] {
        let project = owner
            .create_board_project(from_value(json!({
                "boardId":fixture.home, "name":name, "leadId":"owner", "outcome":"No missed invoices"
            }))?)
            .await?
            .into_owned();
        let linked: Value = http
            .post(format!("{path}/{}", project.id))
            .bearer_auth(&fixture.auth.owner)
            .json(&json!({
                "ifRevision":project.revision.to_string(),
                "link":{"issues":[{"boardId":fixture.home,"issueId":"1"}]}
            }))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(linked["progress"]["percentCompleted"], 100);
        assert_eq!(linked["members"].as_array().unwrap().len(), 1);
        projects.push(linked);
    }
    let url = |index: usize| format!("{path}/{}", projects[index]["id"].as_str().unwrap());
    let archived: Value = http
        .post(url(0))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"ifRevision":projects[0]["revision"],"lifecycle":"archived"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(archived["lifecycle"], "archived");
    assert_eq!(archived["members"], projects[0]["members"]);
    let other: Value = http
        .get(url(1))
        .bearer_auth(&fixture.auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(other, projects[1]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node, Playwright and Chromium"]
async fn board_project_in_chromium() -> anyhow::Result<()> {
    let mut fixture = Fixture::start().await?;
    for phase in ["create", "verify"] {
        if phase == "verify" {
            fixture.restart().await?;
        }
        let status = std::process::Command::new("node")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/sdk/projects-browser.cjs"))
            .arg(phase)
            .env("BOARD_ENDPOINT", &fixture.endpoint)
            .env("BOARD_ID", &fixture.home)
            .env("BOARD_OTHER", &fixture.other)
            .env("BOARD_TOKEN", &fixture.auth.owner)
            .env("BOARD_TEST_READER", &fixture.auth.observer)
            .status()?;
        anyhow::ensure!(status.success(), "project browser workflow failed during {phase}");
    }
    Ok(())
}
