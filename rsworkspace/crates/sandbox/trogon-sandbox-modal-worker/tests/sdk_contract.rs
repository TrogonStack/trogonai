//! The embedded bridge against the real Modal SDK, with its network calls replaced by checks against the SDK's own
//! signatures and validators (`tests/fixtures/sdk_contract.py`). An argument, sandbox name or tag the installed SDK
//! would refuse fails here without reaching Modal.
//!
//! Point `TROGON_SANDBOX_MODAL_SDK_PYTHON` at an interpreter with the pinned `modal` release installed to run it, for
//! example a venv made with `pip install modal==1.5.5`. Without it the tests return early, since CI has no Modal SDK.

mod support;

use support::*;
use trogon_sandbox_contract::{DispatchAttemptId, WorkerId};
use trogon_sandbox_modal_worker::{
    ATTEMPT_TAG, AttemptLabel, ModalApiError, ModalAppName, ModalSandboxApi, ModalSandboxSpec, PythonBridgeModalClient,
};
use trogon_std::env::{ReadEnv, SystemEnv};

const SDK_PYTHON: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/sdk_python.sh");

/// The bridge over the real SDK, when an interpreter that has it is configured.
fn sdk_bridge() -> Boxed<Option<PythonBridgeModalClient>> {
    if SystemEnv.var("TROGON_SANDBOX_MODAL_SDK_PYTHON").is_err() {
        return Ok(None);
    }
    Ok(Some(PythonBridgeModalClient::new(SDK_PYTHON)?))
}

/// The longest attempt the contract allows, so the label stays inside Modal's limits at the extreme.
fn label() -> Boxed<AttemptLabel> {
    Ok(AttemptLabel::new(
        &WorkerId::new("w".repeat(128))?,
        &DispatchAttemptId::new("a".repeat(128))?,
    ))
}

fn spec() -> Boxed<ModalSandboxSpec> {
    let label = label()?;
    Ok(ModalSandboxSpec {
        app_name: ModalAppName::new("trogon-sandboxes")?,
        image: "docker.io/library/ubuntu:24.04".to_owned(),
        image_id: None,
        environment: Some("main".to_owned()),
        workdir: "/mnt/workspace".to_owned(),
        timeout_seconds: 60,
        cpu_cores: None,
        memory_mib: Some(512),
        region: Some("us-east".to_owned()),
        env: vec![("KEY".to_owned(), "value".to_owned())],
        tags: vec![
            ("trogon.lease_id".to_owned(), "lease-1".to_owned()),
            ("trogon.tenant".to_owned(), "tenant-1".to_owned()),
            (ATTEMPT_TAG.to_owned(), label.tag().to_owned()),
        ],
        name: Some(label.sandbox_name()),
        block_network: true,
        outbound_cidr_allowlist: Vec::new(),
        encrypted_ports: vec![8080],
    })
}

#[tokio::test]
async fn a_targeted_create_passes_the_sdks_own_signature_and_name_and_tag_checks() -> TestResult {
    let Some(bridge) = sdk_bridge()? else {
        return Ok(());
    };

    let created = bridge.create_sandbox(&spec()?).await?;

    assert_eq!(created.id.as_str(), "sb-contract");
    Ok(())
}

#[tokio::test]
async fn a_name_the_sdk_would_refuse_is_refused() -> TestResult {
    let Some(bridge) = sdk_bridge()? else {
        return Ok(());
    };
    let mut refused = spec()?;
    refused.name = Some("not a valid name".to_owned());

    let error = bridge
        .create_sandbox(&refused)
        .await
        .err()
        .ok_or("the SDK took a bad name")?;

    // check_object_name raises modal.exception.InvalidError, which the bridge reports as its kind.
    assert!(
        matches!(&error, ModalApiError::Modal { kind, .. } if kind == "InvalidError"),
        "{error}"
    );
    Ok(())
}

#[tokio::test]
async fn terminate_and_find_tagged_use_only_what_the_sdk_offers() -> TestResult {
    let Some(bridge) = sdk_bridge()? else {
        return Ok(());
    };
    let label = label()?;

    bridge.terminate(&sandbox_id("sb-1")?).await?;
    let found = bridge
        .find_tagged(
            &ModalAppName::new("trogon-sandboxes")?,
            Some("main"),
            ATTEMPT_TAG,
            label.tag(),
        )
        .await?;

    assert_eq!(found, vec![sandbox_id("sb-listed")?]);
    Ok(())
}
