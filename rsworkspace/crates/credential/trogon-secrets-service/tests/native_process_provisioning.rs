#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/process_acceptance/mod.rs"]
mod process_acceptance;

use std::net::{SocketAddr, TcpListener};
#[cfg(unix)]
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;

#[cfg(unix)]
use process_acceptance::KeyCustodyProcess;
use process_acceptance::{NativeProcessProvisioning, OAuthProviderLaunch, OAuthProviderProcess};
use trogon_std::env::{ReadEnv as _, SystemEnv};
use url::Url;

#[tokio::test]
async fn native_process_provisioning_preflight() {
    tokio::time::timeout(Duration::from_secs(240), async {
        let callback = loopback_url("/oauth/callback");
        let provisioning = NativeProcessProvisioning::start_current_test_oauth(callback)
            .await
            .unwrap();
        let receipt = provisioning.verify().await.unwrap();
        assert_ne!(receipt.nats.history_address, receipt.nats.restore_address);
        for address in [&receipt.nats.history_address, &receipt.nats.restore_address] {
            let address: SocketAddr = address.parse().expect("NATS fixture socket address");
            assert!(address.ip().is_loopback(), "NATS fixture must be loopback");
        }
        assert!(receipt.nats.broker_restore_epoch > 0);
        assert!(receipt.nats.relay_restore_epoch > 0);
        assert_ne!(receipt.openbao.broker_role, receipt.openbao.kms_validation_role);
        assert_ne!(receipt.openbao.kms_validation_role, receipt.openbao.kms_data_plane_role);
        assert!(receipt.oauth_token_endpoint.starts_with("http://127.0.0.1:"));
        let runtime_pid = receipt.oauth_process_id.expect("OAuth fixture process id");
        assert_secret_file_permissions(&provisioning);

        let protocol = OAuthProviderProcess::start(
            OAuthProviderLaunch::current_test_process(loopback_socket(), loopback_url("/oauth/callback")).unwrap(),
            &provisioning.workspace,
        )
        .await
        .unwrap();
        protocol.verify_protocol().await.unwrap();
        let protocol_pid = protocol.process_id().expect("protocol fixture process id");
        drop(protocol);
        assert_process_stopped(protocol_pid);

        let workspace = provisioning.workspace.path().to_owned();
        drop(provisioning);
        assert_process_stopped(runtime_pid);
        assert!(!workspace.exists(), "the fixture workspace must be removed");
    })
    .await
    .expect("native process preflight timed out");
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires the built native Key Custody binary"]
async fn native_key_custody_uses_the_shared_docker_authorities() {
    let binary = PathBuf::from(
        SystemEnv
            .var_os("TROGON_NATIVE_KEY_CUSTODY_BINARY")
            .expect("native Key Custody binary path"),
    );
    tokio::time::timeout(Duration::from_secs(240), async {
        let provisioning = NativeProcessProvisioning::start_current_test_oauth(loopback_url("/oauth/callback"))
            .await
            .unwrap();
        let key_custody = KeyCustodyProcess::start(&binary, &provisioning).await.unwrap();
        let pid = key_custody.id().expect("Key Custody fixture PID");
        assert_secret_file_permissions(&provisioning);
        provisioning.verify().await.unwrap();
        key_custody.shutdown().await.unwrap();
        assert_process_stopped(pid);
    })
    .await
    .expect("native Key Custody acceptance timed out");
}

fn loopback_url(path: &str) -> Url {
    let address = loopback_socket();
    Url::parse(&format!("http://{address}{path}")).expect("loopback URL")
}

fn loopback_socket() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("reserve loopback port");
    listener.local_addr().expect("loopback address")
}

#[cfg(unix)]
fn assert_process_stopped(pid: u32) {
    let running = std::process::Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    assert!(!running, "fixture process {pid} is still running");
}

#[cfg(unix)]
fn assert_secret_file_permissions(provisioning: &NativeProcessProvisioning) {
    let workspace = std::fs::metadata(provisioning.workspace.path()).expect("fixture workspace metadata");
    assert_eq!(workspace.permissions().mode() & 0o777, 0o700);
    for path in [
        &provisioning.nats.key_custody_password_file,
        &provisioning.openbao.broker.secret_id_file,
        &provisioning.openbao.kms.validation.secret_id_file,
        &provisioning.openbao.kms.data_plane_jwt_file,
    ] {
        let metadata = std::fs::metadata(path).expect("credential fixture file metadata");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert!(metadata.len() > 0, "the credential fixture file is empty");
    }
}

#[cfg(not(unix))]
fn assert_secret_file_permissions(_provisioning: &NativeProcessProvisioning) {}

#[cfg(not(unix))]
fn assert_process_stopped(_pid: u32) {}
