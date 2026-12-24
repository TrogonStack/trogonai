//! Creates and cancels real Modal sandboxes. Run them with
//! `cargo test -p trogon-sandbox-modal-worker --test live_modal -- --ignored` after exporting `MODAL_TOKEN_ID`
//! and `MODAL_TOKEN_SECRET`. `TROGON_SANDBOX_MODAL_PYTHON` names an interpreter with the `modal` package
//! (default `python3`), and `TROGON_SANDBOX_MODAL_APP_NAME` and `TROGON_SANDBOX_MODAL_ENVIRONMENT` are honored.

mod support;

use std::sync::Arc;

use support::*;
use trogon_sandbox_contract::{DispatchAttemptId, SandboxId, WorkerId};
use trogon_sandbox_modal_worker::{
    ATTEMPT_TAG, AttemptLabel, ModalAppName, ModalProvider, ModalSandboxApi, ModalSandboxSpec, PythonBridgeModalClient,
};
use trogon_sandbox_protocol::Provider;
use trogon_std::env::{ReadEnv, SystemEnv};

fn variable(name: &str) -> Option<String> {
    SystemEnv.var(name).ok().filter(|value| !value.is_empty())
}

#[tokio::test]
#[ignore = "requires MODAL_TOKEN_ID, MODAL_TOKEN_SECRET and a python3 with the modal package; creates a live Modal sandbox"]
async fn a_live_modal_lease_is_created_and_cancelled() -> TestResult {
    variable("MODAL_TOKEN_ID").ok_or("MODAL_TOKEN_ID is not set")?;
    variable("MODAL_TOKEN_SECRET").ok_or("MODAL_TOKEN_SECRET is not set")?;
    let python = variable("TROGON_SANDBOX_MODAL_PYTHON").unwrap_or_else(|| "python3".to_owned());
    let mut settings = config()?;
    settings.app_name =
        ModalAppName::new(variable("TROGON_SANDBOX_MODAL_APP_NAME").unwrap_or_else(|| "trogon-sandboxes".to_owned()))?;
    settings.environment = variable("TROGON_SANDBOX_MODAL_ENVIRONMENT");
    let request = request_with(|wire| {
        wire["spec"]["image"]["reference"] =
            serde_json::json!({"registry": "docker.io", "repository": "library/python", "tag": "3.12-slim"});
        wire["ttl_seconds"] = serde_json::json!(300);
    })?;

    let api = Arc::new(PythonBridgeModalClient::new(python)?);
    let provider = ModalProvider::new(api, Arc::new(Stores::new()), settings);
    let id = lease_id("live-smoke");
    let granted = provider.lease(&request, &id).await?;
    let created = SandboxId::new(granted.sandbox_id.as_str())?;
    assert!(!created.as_str().is_empty());
    provider.cancel(&id).await?;
    Ok(())
}

/// What targeted cleanup relies on, against Modal itself: a sandbox created tagged and named for its attempt is found
/// by its tag while it runs, a terminate returns once it finished, and a finished sandbox is no longer found.
#[tokio::test]
#[ignore = "requires MODAL_TOKEN_ID, MODAL_TOKEN_SECRET and a python3 with the modal package; creates a live Modal sandbox"]
async fn a_live_attempt_sandbox_is_found_by_its_tag_until_it_is_terminated() -> TestResult {
    variable("MODAL_TOKEN_ID").ok_or("MODAL_TOKEN_ID is not set")?;
    variable("MODAL_TOKEN_SECRET").ok_or("MODAL_TOKEN_SECRET is not set")?;
    let python = variable("TROGON_SANDBOX_MODAL_PYTHON").unwrap_or_else(|| "python3".to_owned());
    let app_name =
        ModalAppName::new(variable("TROGON_SANDBOX_MODAL_APP_NAME").unwrap_or_else(|| "trogon-sandboxes".to_owned()))?;
    let environment = variable("TROGON_SANDBOX_MODAL_ENVIRONMENT");
    let attempt = DispatchAttemptId::new(uuid::Uuid::new_v4().simple().to_string())?;
    let label = AttemptLabel::new(&WorkerId::new("live-smoke-worker")?, &attempt);
    let api = PythonBridgeModalClient::new(python)?;
    let spec = ModalSandboxSpec {
        app_name: app_name.clone(),
        image: "docker.io/library/python:3.12-slim".to_owned(),
        image_id: None,
        environment: environment.clone(),
        workdir: "/mnt/workspace".to_owned(),
        timeout_seconds: 300,
        cpu_cores: None,
        memory_mib: Some(512),
        region: None,
        env: Vec::new(),
        tags: vec![(ATTEMPT_TAG.to_owned(), label.tag().to_owned())],
        name: Some(label.sandbox_name()),
        block_network: true,
        outbound_cidr_allowlist: Vec::new(),
        encrypted_ports: Vec::new(),
    };

    let created = api.create_sandbox(&spec).await?;
    let found = api
        .find_tagged(&app_name, environment.as_deref(), ATTEMPT_TAG, label.tag())
        .await;
    let ended = api.terminate(&created.id).await;
    let after = api
        .find_tagged(&app_name, environment.as_deref(), ATTEMPT_TAG, label.tag())
        .await?;

    assert_eq!(found?, vec![created.id.clone()]);
    ended?;
    assert!(after.is_empty(), "a terminated sandbox is still listed: {after:?}");
    Ok(())
}
