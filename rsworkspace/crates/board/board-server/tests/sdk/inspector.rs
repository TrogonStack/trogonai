use super::{Gateway, Store, TestAuthority, api, common};
use connectrpc::Protocol;
use std::sync::Arc;
use ulid::Ulid;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node, Playwright and Chromium"]
async fn channel_inspector_in_chromium() -> anyhow::Result<()> {
    run_inspector_browser("inspector.mjs").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node, Playwright and Chromium"]
async fn inspector_deletes_messages_with_revision_and_authority() -> anyhow::Result<()> {
    run_inspector_browser("inspector-delete.mjs").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node, Playwright and Chromium"]
async fn inspector_task_lifecycle_in_chromium() -> anyhow::Result<()> {
    run_inspector_browser("inspector-task-lifecycle.mjs").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node, Playwright and Chromium"]
async fn inspector_files_in_chromium() -> anyhow::Result<()> {
    run_inspector_browser("inspector-files.mjs").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node, Playwright and Chromium"]
async fn inspector_schedules_in_chromium() -> anyhow::Result<()> {
    run_inspector_browser("inspector-schedules.mjs").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node, Playwright and Chromium"]
async fn inspector_external_delivery_in_chromium() -> anyhow::Result<()> {
    run_inspector_browser("inspector-external.mjs").await
}

async fn run_inspector_browser(script: &str) -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let gateway = Gateway {
        store: Store::open(broker.jetstream().await)
            .await?
            .with_supervision_writes(true)
            .with_live_run_details(true),
        auth: auth.clone(),
    };
    let worker_store = gateway.store.clone();
    let worker = tokio::spawn(async move {
        let queue = board_runtime::tasks::TaskQueue::open(&worker_store)
            .await
            .expect("open inspector task queue");
        let mut clock = tokio::time::interval(std::time::Duration::from_secs(1));
        loop {
            clock.tick().await;
            queue.tick_tenant().await.expect("reconcile inspector tasks");
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let board = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
    let mount = format!("{endpoint}/compat/vercel");
    let router = if script == "inspector-external.mjs" {
        gateway.router_with_vercel_reads(&board, mount.parse()?, "test-audience")?
    } else {
        gateway.router()
    };
    let server = tokio::spawn(async move { axum::serve(listener, super::with_dashboard(router)).await });
    let client = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    client
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Studio".into())),
            ..Default::default()
        })
        .await?;

    reqwest::Client::new()
        .post(format!("{endpoint}/v1alpha1/boards/{board}:mutate"))
        .bearer_auth(&auth.owner)
        .json(&serde_json::json!({"grant": {
            "id": "inspector-reactor",
            "pattern": "*",
            "grantee": {"person": "observer"},
            "permissions": ["PERMISSION_READ", "PERMISSION_REACT"]
        }}))
        .send()
        .await?
        .error_for_status()?;

    let result = std::process::Command::new("node")
        .arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/sdk")
                .join(script),
        )
        .env("BOARD_ENDPOINT", &endpoint)
        .env("BOARD_ID", &board)
        .env("BOARD_TOKEN", &auth.owner)
        .env("BOARD_OBSERVER_TOKEN", &auth.observer)
        .env("BOARD_MACHINE_TOKEN", auth.machine_credential())
        .env("BOARD_VERCEL_MOUNT", mount)
        .status()?;
    server.abort();
    worker.abort();
    anyhow::ensure!(result.success(), "inspector browser workflow failed");
    Ok(())
}
