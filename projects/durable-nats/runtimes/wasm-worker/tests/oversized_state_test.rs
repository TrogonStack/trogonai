mod common;

use std::time::Duration;

use common::{LiveServer, Path};
use durable_nats_sdk::durable::ParamHeaders;
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_wasm_worker::JOURNAL_HEADER;

const STEP_LIMIT: Duration = Duration::from_secs(8);
const OVER_LIMIT: usize = 1_048_000;

async fn create(promises: &PromiseClient, id: &str, header_bytes: usize) -> Result<(), String> {
    let header = ParamHeaders::new().with(JOURNAL_HEADER, "x".repeat(header_bytes));
    let options = CreateOptions::new(id, i64::MAX).param(header.apply(Default::default()));
    tokio::time::timeout(STEP_LIMIT, promises.create(options))
        .await
        .map_err(|_| "timeout on create".to_owned())?
        .map(|_| ())
        .map_err(|e| e.to_string())
}

async fn rejects_oversized_create_and_keeps_serving(path: Path) {
    let server = LiveServer::start().await;
    let origin = format!("oversized-{path:?}").to_lowercase();
    let transport = server.transport(path, &origin).await;
    let promises = PromiseClient::new(transport);

    create(&promises, "before", 16)
        .await
        .expect("normal create");

    let err = create(&promises, "poison", OVER_LIMIT)
        .await
        .expect_err("oversized create must be rejected");
    assert!(
        err.contains("payload limit"),
        "expected a clear payload limit error, got: {err}"
    );

    create(&promises, "after", 16)
        .await
        .expect("a normal create right after must still succeed");
    let stored = tokio::time::timeout(STEP_LIMIT, promises.get("poison")).await;
    assert!(
        !matches!(stored, Ok(Ok(_))),
        "the rejected create must leave no promise behind"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn oversized_create_is_rejected_over_nats() {
    rejects_oversized_create_and_keeps_serving(Path::Nats).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn oversized_create_is_rejected_over_connect_rpc() {
    rejects_oversized_create_and_keeps_serving(Path::Connect).await;
}
