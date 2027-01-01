#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use async_nats::jetstream::kv;
use trogon_connector_control::authorization_attempts::callback_gateway::{
    AttemptDirectoryError, AttemptProjectDirectory as _, KvAttemptProjectDirectory, StaticAttemptProjectDirectory,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

const TENANT: &str = "tenant";

fn parent(project: &str) -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: project.to_owned(),
        }
        .into(),
    }
}

#[tokio::test]
async fn kv_directory_registers_and_reads_the_attempt_project() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: "CALLBACK_ATTEMPT_DIRECTORY".to_owned(),
            history: 1,
            ..Default::default()
        })
        .await
        .expect("bucket");
    let directory = KvAttemptProjectDirectory::new(bucket);
    let project_a = parent("project-a");

    directory
        .register(TENANT, "attempt-1", &project_a)
        .await
        .expect("register");
    assert_eq!(
        directory.lookup(TENANT, "attempt-1").await.expect("lookup"),
        Some(project_a.clone())
    );
    assert_eq!(directory.lookup(TENANT, "attempt-2").await.expect("lookup"), None);

    directory
        .register(TENANT, "attempt-1", &project_a)
        .await
        .expect("idempotent registration");
    assert_eq!(
        directory.register(TENANT, "attempt-1", &parent("project-b")).await,
        Err(AttemptDirectoryError::Conflict)
    );

    directory.forget(TENANT, "attempt-1").await.expect("forget");
    assert_eq!(directory.lookup(TENANT, "attempt-1").await.expect("lookup"), None);
}

#[tokio::test]
async fn static_directory_is_closed_over_its_registered_attempts() {
    let mut directory = StaticAttemptProjectDirectory::new();
    directory
        .insert(TENANT, "attempt-1", parent("project-a"))
        .expect("insert");

    assert_eq!(
        directory.lookup(TENANT, "attempt-1").await.expect("lookup"),
        Some(parent("project-a"))
    );
    assert_eq!(directory.lookup(TENANT, "attempt-2").await.expect("lookup"), None);
    assert_eq!(
        directory.lookup(TENANT, "").await,
        Err(AttemptDirectoryError::InvalidAttempt)
    );
    assert_eq!(
        directory.lookup("other", "attempt-1").await.expect("lookup"),
        None,
        "another tenant cannot read the attempt route"
    );
}
