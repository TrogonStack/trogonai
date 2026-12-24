#![allow(
    clippy::disallowed_methods,
    reason = "test support drives the daemon directly, outside the sandbox's deadlines"
)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::{QueryResult, decode, verify_bindings};
use crate::{Error, constants::MAX_BYTES};
use sqlx::{Connection, PgConnection, Row, postgres::types::Oid};
use std::process::Command;
use std::time::Duration;
use testcontainers_modules::testcontainers::bollard::errors::Error as DockerError;
use testcontainers_modules::{
    postgres::Postgres,
    testcontainers::{
        ContainerAsync, ImageExt, bollard::query_parameters::RemoveContainerOptionsBuilder,
        core::client::docker_client_instance,
    },
};
use tokio::time::timeout;
use trogon_nats::test_support::{published_port, start_tied};
use trogon_std::env::{ReadEnv as _, SystemEnv};

const ABORTING_CHILD: &str = "MCP_POSTGRES_ABORTING_CHILD";
const ABORTING_CHILD_ID: &str = "aborting-child-container=";
/// How long one engine call gets before the test stops waiting for its reply.
const ENGINE_CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// A PostgreSQL server that goes with the test process however it ends, an abort or SIGKILL included.
async fn start_postgres() -> ContainerAsync<Postgres> {
    start_tied(|| Postgres::default().with_tag("18.3-alpine"))
        .await
        .unwrap()
}

#[test]
fn final_result_budget_includes_column_labels_and_json_escaping() {
    let valid = QueryResult {
        columns: vec!["content".into()],
        rows: vec![vec![serde_json::Value::String("small".into())]],
    };
    assert!(valid.check_size().is_ok());
    let oversized_label = QueryResult {
        columns: vec!["x".repeat(MAX_BYTES)],
        rows: Vec::new(),
    };
    assert!(matches!(oversized_label.check_size(), Err(Error::Limit)));
    let escaped = QueryResult {
        columns: vec!["content".into()],
        rows: vec![vec![serde_json::Value::String("\u{1}".repeat(MAX_BYTES / 4))]],
    };
    assert!(matches!(escaped.check_size(), Err(Error::Limit)));
}

#[tokio::test]
async fn cursor_metadata_and_decoder_reject_incompatible_server_shapes() {
    let container = start_postgres().await;
    let host = container.get_host().await.unwrap();
    let port = published_port(&container, 5432).await;
    let mut db = PgConnection::connect(&format!("postgres://postgres:postgres@{host}:{port}/postgres"))
        .await
        .unwrap();
    let row = sqlx::query("SELECT false AS overflow, 1::float8 AS unexpected")
        .fetch_one(&mut db)
        .await
        .unwrap();
    assert!(matches!(decode(&row, 1), Err(Error::UnsupportedObject)));
    assert!(matches!(
        verify_bindings(row.columns(), 1, &[Oid(123)]),
        Err(Error::UnsupportedObject)
    ));
    let row = sqlx::query("SELECT false AS overflow, 1 AS visible, 123::oid AS spoofed_relation")
        .fetch_one(&mut db)
        .await
        .unwrap();
    assert!(matches!(
        verify_bindings(row.columns(), 1, &[Oid(123)]),
        Err(Error::UnsupportedObject)
    ));
}

#[test]
fn container_goes_when_its_test_process_aborts() {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "postgres::tests::aborting_child", "--nocapture"])
        .env(ABORTING_CHILD, "1")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    let id = stderr
        .lines()
        .find_map(|line| line.strip_prefix(ABORTING_CHILD_ID))
        .unwrap_or_else(|| panic!("the child never started its server: {stderr}"))
        .to_owned();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let docker = docker_client_instance().await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            // bollard waits two minutes for a reply, and for its body without end.
            match timeout(ENGINE_CALL_TIMEOUT, docker.inspect_container(&id, None)).await {
                // Only a 404 says the container is gone. While Podman removes it, an inspect can also answer with
                // `stopped`, which bollard cannot decode, or with a 500.
                Ok(Err(DockerError::DockerResponseServerError { status_code: 404, .. })) => break,
                answer if tokio::time::Instant::now() >= deadline => {
                    let options = RemoveContainerOptionsBuilder::new().force(true).v(true).build();
                    let _ = timeout(ENGINE_CALL_TIMEOUT, docker.remove_container(&id, Some(options))).await;
                    panic!("the container {id} outlived its aborted test process; last inspect: {answer:?}");
                }
                _ => tokio::time::sleep(Duration::from_millis(200)).await,
            }
        }
    });
}

/// Starts a server and aborts, so neither its drop nor the signal watchdog runs.
#[tokio::test]
async fn aborting_child() {
    if SystemEnv.var_os(ABORTING_CHILD).is_none() {
        return;
    }
    let container = start_postgres().await;
    eprintln!("{ABORTING_CHILD_ID}{}", container.id());
    std::process::abort();
}
