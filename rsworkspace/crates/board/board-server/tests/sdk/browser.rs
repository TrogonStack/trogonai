use super::{Gateway, Store, TestAuthority, api, common};
use anyhow::Context;
use connectrpc::Protocol;
use std::sync::Arc;
use ulid::Ulid;

const DEFECT_ID: &str = "def_00000000000000000000000001";
const PLATFORMS_ID: &str = "def_00000000000000000000000002";
const URGENCY_ID: &str = "def_00000000000000000000000003";
const LINUX_ID: &str = "opt_00000000000000000000000001";
const MAC_ID: &str = "opt_00000000000000000000000002";
const URGENT_ID: &str = "opt_00000000000000000000000003";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node, Playwright and Chromium"]
async fn repository_board_in_chromium() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let store = Store::open(broker.jetstream().await).await?;
    store.provision_starter_definitions().await?;
    let gateway = Gateway {
        store,
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, super::with_dashboard(gateway.router())).await });
    let client = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let board = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
    client
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Engineering".into())),
            ..Default::default()
        })
        .await?;
    for (id, definition) in [
        (
            DEFECT_ID,
            serde_json::json!({"name":"Defect","issueType":{"color":"e00000"}}),
        ),
        (
            PLATFORMS_ID,
            serde_json::json!({"name":"Platforms","field":{"pinnedTypeIds":[DEFECT_ID],"multiSelect":{"options":[
            {"id":LINUX_ID,"name":"Linux","color":"112233"},{"id":MAC_ID,"name":"macOS","color":"223344"}]}}}),
        ),
        (
            URGENCY_ID,
            serde_json::json!({"name":"Urgency","field":{"pinnedTypeIds":[DEFECT_ID],
            "singleSelect":{"options":[{"id":URGENT_ID,"name":"High","description":"Act today","color":"aa0000"}]}}}),
        ),
    ] {
        client
            .save_tenant_issue_definition(serde_json::from_value(
                serde_json::json!({"id":id,"definition":definition}),
            )?)
            .await?;
    }
    let status = std::process::Command::new("node")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/sdk/browser.mjs"))
        .env("BOARD_ENDPOINT", &endpoint)
        .env("BOARD_ID", &board)
        .env("BOARD_TOKEN", &auth.owner)
        .env("BOARD_TEST_READER", &auth.observer)
        .status()?;
    anyhow::ensure!(status.success(), "browser workflow failed");
    let issue = client
        .get_issue(api::GetIssueRequest {
            board_id: board.clone(),
            issue_id: "1".into(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(issue.status.as_known(), Some(api::IssueStatus::InReview));
    assert_eq!(issue.tenant_type_name.as_deref(), Some("Defect"));
    assert_eq!(issue.tenant_option_names[URGENCY_ID], "High");
    let enqueue = api::EnqueueIssueRequest {
        board_id: board.clone(),
        issue_id: "1".into(),
        idempotency_key: Some("queue-issue".into()),
        ..Default::default()
    };
    let receipt = client
        .enqueue_issue(enqueue.clone())
        .await
        .context("enqueue browser issue")?
        .into_owned();
    assert_eq!(
        receipt,
        client
            .enqueue_issue(enqueue)
            .await
            .context("replay issue enqueue")?
            .into_owned()
    );
    let claimed = client
        .claim_next(api::ClaimNextRequest {
            board_id: board.clone(),
            channel: "engineering".into(),
            lease_ms: 30000,
            ..Default::default()
        })
        .await
        .context("claim browser issue from queue")?
        .into_owned();
    assert_eq!(receipt.thread_id, issue.thread_id);
    assert!(receipt.task_id.as_deref().unwrap().starts_with("tsk_"));
    let claim = claimed.claimed.as_option().unwrap();
    assert_eq!(claim.thread_id, issue.thread_id);
    assert_eq!(claim.task_id, receipt.task_id);
    assert!(claimed.lease.as_option().unwrap().epoch > 0);
    assert_eq!(
        client
            .get_issue(api::GetIssueRequest {
                board_id: board,
                issue_id: "1".into(),
                ..Default::default()
            })
            .await?
            .into_owned()
            .status,
        issue.status
    );
    server.abort();
    Ok(())
}
