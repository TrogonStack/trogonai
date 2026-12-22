use super::{Gateway, Store, TestAuthority, api, common};
use connectrpc::Protocol;
use serde_json::Value;
use std::sync::Arc;
use ulid::Ulid;

struct Fixture {
    _broker: common::Server,
    endpoint: String,
    board: String,
    auth: Arc<TestAuthority>,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Fixture {
    async fn start() -> anyhow::Result<Self> {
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
        let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
        let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
        owner
            .mutate_board(api::MutateBoardRequest {
                board_id: board.clone(),
                action: Some(api::mutate_board_request::Action::CreateName("Insights".into())),
                ..Default::default()
            })
            .await?;
        for (person, pattern, permissions) in [
            (
                "owner",
                "secret",
                vec![
                    "PERMISSION_READ",
                    "PERMISSION_POST",
                    "PERMISSION_LABEL",
                    "PERMISSION_MANAGE",
                ],
            ),
            ("observer", "*", vec!["PERMISSION_READ"]),
        ] {
            owner
                .mutate_board(serde_json::from_value(serde_json::json!({
                    "boardId": board,
                    "grant": {
                        "id": format!("{person}-scope"),
                        "pattern": pattern,
                        "grantee": {"person": person},
                        "permissions": permissions
                    }
                }))?)
                .await?;
        }
        Ok(Self {
            _broker: broker,
            endpoint,
            board,
            auth,
            server,
        })
    }

    fn client(&self, token: &str, protocol: Protocol) -> anyhow::Result<board_client::BoardClient> {
        board_client::connect(&self.endpoint, protocol, Some(token), None)
    }

    async fn completed_issue(
        &self,
        client: &board_client::BoardClient,
        channel: &str,
        title: &str,
        initial: api::IssueStatus,
    ) -> anyhow::Result<api::Issue> {
        let issue = client
            .create_issue(api::CreateIssueRequest {
                board_id: self.board.clone(),
                channel: channel.into(),
                title: title.into(),
                status: initial.into(),
                ..Default::default()
            })
            .await?
            .into_owned();
        Ok(client
            .update_issue(api::UpdateIssueRequest {
                board_id: self.board.clone(),
                issue_id: issue.id.clone(),
                patch: Some(api::IssuePatch {
                    status: Some(api::IssueStatus::Done.into()),
                    ..Default::default()
                })
                .into(),
                if_revision: Some(issue.revision),
                ..Default::default()
            })
            .await?
            .into_owned())
    }

    fn request(&self) -> api::GetBoardInsightsRequest {
        api::GetBoardInsightsRequest {
            board_id: self.board.clone(),
            start_date: "2020-01-01".into(),
            end_date: "2999-01-01".into(),
            ..Default::default()
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[tokio::test]
async fn insights_are_available_through_sdk_and_rest_with_permission_filtering() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let owner = fixture.client(&fixture.auth.owner, Protocol::Connect)?;
    let reader = fixture.client(&fixture.auth.observer, Protocol::Grpc)?;
    let public = fixture
        .completed_issue(&owner, "public", "Public completion", api::IssueStatus::InProgress)
        .await?;
    let private = fixture
        .completed_issue(&owner, "secret", "Private completion", api::IssueStatus::InProgress)
        .await?;

    let report = owner.get_board_insights(fixture.request()).await?.into_owned();
    assert_eq!(report.board_id, fixture.board);
    assert_eq!(report.start_date, "2020-01-01");
    assert_eq!(report.end_date, "2999-01-01");
    assert_eq!(report.throughput, 2);
    assert_eq!(report.eligible_sample_size, 2);
    assert!(report.complete);
    assert!(report.last_processed_event_at_ms.is_some());
    assert!(report.issues.iter().any(|issue| issue.id == public.id));
    assert!(report.issues.iter().any(|issue| issue.id == private.id));

    let visible = reader.get_board_insights(fixture.request()).await?.into_owned();
    assert_eq!(visible.throughput, 1);
    assert_eq!(visible.issues.len(), 1);
    assert_eq!(visible.issues[0].id, public.id);
    assert!(visible.issues.iter().all(|issue| issue.title != "Private completion"));

    let rest: Value = reqwest::Client::new()
        .get(format!(
            "{}/v1alpha1/boards/{}/insights",
            fixture.endpoint, fixture.board
        ))
        .query(&[("startDate", "2020-01-01"), ("endDate", "2999-01-01")])
        .bearer_auth(&fixture.auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(rest["throughput"], "2");
    assert_eq!(rest["eligibleSampleSize"], "2");
    assert_eq!(rest["issues"].as_array().unwrap().len(), 2);
    assert!(rest["complete"].as_bool().unwrap());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node, Playwright and Chromium"]
async fn insights_in_chromium() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let owner = fixture.client(&fixture.auth.owner, Protocol::Connect)?;
    fixture
        .completed_issue(&owner, "secret", "Browser completion", api::IssueStatus::InProgress)
        .await?;
    let status = std::process::Command::new("node")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/sdk/insights-browser.mjs"))
        .env("BOARD_ENDPOINT", &fixture.endpoint)
        .env("BOARD_ID", &fixture.board)
        .env("BOARD_TOKEN", &fixture.auth.owner)
        .env("BOARD_TEST_READER", &fixture.auth.observer)
        .status()?;
    anyhow::ensure!(status.success(), "insights browser workflow failed");
    Ok(())
}
