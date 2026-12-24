#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tempfile::TempDir;
use tokio::time::Instant;
use trogon_key_custody::test_support::tenant_configuration;
use trogon_key_custody::{
    KEY_CUSTODY_BINDING_RECORDS_BUCKET, KEY_CUSTODY_DEFAULT_KEY_SNAPSHOT_BUCKET, KEY_CUSTODY_EVENT_SUBJECT_PREFIX,
    KEY_CUSTODY_KEY_REF_CLAIMS_BUCKET, KEY_CUSTODY_KEY_STATE_OBSERVATIONS_BUCKET, KEY_CUSTODY_PROJECTION_BUCKET,
    KEY_CUSTODY_SNAPSHOT_BUCKET, KEY_CUSTODY_STREAM, KeyCustodyProjection, KeyCustodyRead, KeyCustodyStoreConfig,
    KeyCustodyStores, RegisterKeyBackendCommand,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_nats::{CredentialValue, NatsAuth};
use trogon_std::SecretString;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ADMIN_PASSWORD: &str = "fixture-admin-password";
const KMS_PASSWORD: &str = "fixture-kms-password";

struct ChildGuard(Child);

impl ChildGuard {
    fn child(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn process_attaches_to_real_jetstream_and_shuts_down_cleanly() {
    tokio::time::timeout(Duration::from_secs(180), async {
        let nats = start_authenticated_nats().await;
        let openbao = start_openbao_authority(true).await;
        let workspace = tempfile::tempdir().expect("workspace");
        let store_config = KeyCustodyStoreConfig::default();
        let admin_js = nats.jetstream().await;
        let (config, ready) = write_process_config(&workspace, nats.address(), &openbao.uri(), "openbao-secret");

        let mut first = spawn_process(&workspace, &config, &ready);
        let first_receipt = wait_for_ready(first.child(), &ready, &workspace).await;
        assert_eq!(first_receipt["schema"], "trogon-key-custody-ready-v1");
        assert_protected_storage(&admin_js).await;
        terminate(first.child());
        assert!(wait_for_exit(first.child(), Duration::from_secs(15)).await.success());
        assert!(!ready.exists(), "graceful shutdown removes readiness");

        let stores = KeyCustodyStores::open(admin_js.clone(), store_config.clone())
            .await
            .expect("open custody stores after first process");
        let register =
            RegisterKeyBackendCommand::new("backend-1", tenant_configuration("tenant-a")).expect("register command");
        stores
            .registration
            .register(&register)
            .await
            .expect("commit registration without projection");
        drop(stores);

        let mut child = spawn_process(&workspace, &config, &ready);
        let receipt = wait_for_ready(child.child(), &ready, &workspace).await;
        assert_eq!(receipt["schema"], "trogon-key-custody-ready-v1");
        assert_eq!(receipt["registration_stream"], KEY_CUSTODY_STREAM);
        assert_eq!(receipt["pid"].as_u64(), Some(u64::from(child.child().id())));

        let read = KeyCustodyRead::open(admin_js.clone(), store_config.clone())
            .await
            .expect("attach read-only view");
        assert!(
            read.projection()
                .registration("backend-1")
                .await
                .expect("projection read")
                .is_some(),
            "the process must catch the projection up from authoritative history"
        );
        assert!(
            read.registration()
                .load("backend-1")
                .await
                .expect("authoritative read")
                .state
                .registration()
                .is_some()
        );

        terminate(child.child());
        let status = wait_for_exit(child.child(), Duration::from_secs(15)).await;
        assert!(status.success(), "process exited with {status}");
        assert!(!ready.exists(), "graceful shutdown removes readiness");

        let rejected_openbao = start_openbao_authority(false).await;
        let (rejected_config, rejected_ready) = write_process_config(
            &workspace,
            nats.address(),
            &rejected_openbao.uri(),
            "rejected-openbao-secret",
        );
        let mut rejected = spawn_process(&workspace, &rejected_config, &rejected_ready);
        let status = wait_for_exit(rejected.child(), Duration::from_secs(15)).await;
        assert!(!status.success(), "invalid authority must fail closed");
        assert!(!rejected_ready.exists());
    })
    .await
    .expect("process acceptance timed out");
}

async fn assert_protected_storage(js: &async_nats::jetstream::Context) {
    let registration_stream = js.get_stream(KEY_CUSTODY_STREAM).await.expect("registration stream");
    assert!(registration_stream.cached_info().config.deny_delete);
    assert!(registration_stream.cached_info().config.deny_purge);
    assert!(registration_stream.cached_info().config.allow_atomic_publish);
    for bucket in [
        KEY_CUSTODY_SNAPSHOT_BUCKET,
        KEY_CUSTODY_DEFAULT_KEY_SNAPSHOT_BUCKET,
        KEY_CUSTODY_PROJECTION_BUCKET,
        KEY_CUSTODY_KEY_STATE_OBSERVATIONS_BUCKET,
        KEY_CUSTODY_KEY_REF_CLAIMS_BUCKET,
        KEY_CUSTODY_BINDING_RECORDS_BUCKET,
    ] {
        let store = js
            .get_key_value(bucket)
            .await
            .unwrap_or_else(|_| panic!("durable bucket {bucket} must exist"));
        assert_eq!(
            store.stream.cached_info().config.storage,
            async_nats::jetstream::stream::StorageType::File
        );
        assert!(store.stream.cached_info().config.max_age.is_zero());
    }
}

async fn start_authenticated_nats() -> JetStreamTestServer {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let fixture = format!("nats-role-fixture-{:016x}{:016x}", std::process::id(), nanos as u64);
    let configuration = serde_json::json!({
        "listen": "0.0.0.0:4222",
        "jetstream": {"store_dir": "/data"},
        "authorization": {
            "users": [
                {"user": "admin", "password": ADMIN_PASSWORD},
                {"user": "kms", "password": KMS_PASSWORD},
            ]
        }
    })
    .to_string();
    let admin = NatsAuth::UserPassword {
        user: "admin".to_owned(),
        password: CredentialValue::Literal(SecretString::new(ADMIN_PASSWORD).expect("admin password")),
    };
    JetStreamTestServer::start_configured(&configuration, Vec::new(), admin, &fixture)
        .await
        .expect("authenticated JetStream fixture")
}

async fn start_openbao_authority(allow: bool) -> MockServer {
    let server = MockServer::start().await;
    let login_status = if allow { 200 } else { 403 };
    Mock::given(method("POST"))
        .and(path("/v1/auth/approle/login"))
        .respond_with(ResponseTemplate::new(login_status).set_body_json(serde_json::json!({
            "auth": {"client_token": "fixture-login-token", "lease_duration": 300}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/auth/token/create/kms-validation"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "auth": {"client_token": "fixture-validation-token", "lease_duration": 300}
        })))
        .mount(&server)
        .await;
    server
}

fn write_process_config(
    workspace: &TempDir,
    nats_address: &str,
    openbao_address: &str,
    label: &str,
) -> (PathBuf, PathBuf) {
    let directory = workspace.path().join(label);
    std::fs::create_dir(&directory).expect("config directory");
    std::fs::write(directory.join("nats-password"), KMS_PASSWORD).expect("NATS password");
    std::fs::write(directory.join("approle-secret"), "fixture-secret-id").expect("AppRole secret");
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"ES256","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"fixture-kms"}"#);
    let signature = URL_SAFE_NO_PAD.encode(b"fixture-signature");
    std::fs::write(
        directory.join("workload.jwt"),
        format!("{header}.{payload}.{signature}\n"),
    )
    .expect("workload JWT");
    let config = serde_json::json!({
        "version": 1,
        "nats": {
            "servers": [format!("nats://{nats_address}")],
            "authentication": {
                "type": "user_password",
                "username": "kms",
                "password_file": "nats-password"
            },
            "transport": {"type": "plaintext_loopback"},
            "connect_timeout_ms": 3000
        },
        "openbao": {
            "address": openbao_address,
            "allow_plaintext_loopback": true,
            "validation": {
                "role_id": "fixture-kms-role",
                "secret_id_file": "approle-secret",
                "token_role": "kms-validation",
                "token_policy": "kms-validation-policy"
            },
            "data_plane": {"workload_jwt_file": "workload.jwt"},
            "timeout_ms": 3000,
            "max_lease_seconds": 60
        },
        "projection_interval_ms": null,
        "shutdown_timeout_ms": 3000
    });
    let config_path = directory.join("key-custody.json");
    std::fs::write(&config_path, serde_json::to_vec_pretty(&config).expect("encode config")).expect("write config");
    let ready = directory.join("ready.json");
    (config_path, ready)
}

fn spawn_process(workspace: &TempDir, config: &Path, ready: &Path) -> ChildGuard {
    let directory = config.parent().expect("config directory");
    let stdout = std::fs::File::create(directory.join("stdout.log")).expect("stdout log");
    let stderr = std::fs::File::create(directory.join("stderr.log")).expect("stderr log");
    let child =
        Command::new(std::path::absolute(env!("CARGO_BIN_EXE_trogon-key-custody")).expect("key custody binary path"))
            .arg("--config")
            .arg(config)
            .arg("--ready-file")
            .arg(ready)
            .current_dir(workspace.path())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .spawn()
            .expect("spawn key custody process");
    ChildGuard(child)
}

async fn wait_for_ready(child: &mut Child, ready: &Path, workspace: &TempDir) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if ready.exists() {
            let contents = std::fs::read(ready).expect("read readiness receipt");
            return serde_json::from_slice(&contents).expect("decode readiness receipt");
        }
        if let Some(status) = child.try_wait().expect("inspect child") {
            let directory = ready.parent().expect("ready parent");
            let stderr = std::fs::read_to_string(directory.join("stderr.log")).unwrap_or_default();
            panic!(
                "key custody process exited before readiness with {status}: {stderr}\nworkspace: {}",
                workspace.path().display()
            );
        }
        assert!(Instant::now() < deadline, "readiness timed out");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn terminate(child: &mut Child) {
    #[cfg(unix)]
    {
        let status = Command::new("kill")
            .arg("-TERM")
            .arg(child.id().to_string())
            .status()
            .expect("send SIGTERM");
        assert!(status.success(), "SIGTERM delivery failed");
    }
    #[cfg(not(unix))]
    {
        child.kill().expect("stop process");
    }
}

async fn wait_for_exit(child: &mut Child, timeout: Duration) -> ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().expect("wait for child") {
            return status;
        }
        assert!(Instant::now() < deadline, "process exit timed out");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[test]
fn process_configuration_has_an_explicit_authority_contract() {
    let workspace = tempfile::tempdir().expect("workspace");
    let config = br#"{
        "version": 1,
        "nats": {
            "servers": ["nats://127.0.0.1:4222"],
            "authentication": {"type": "credentials_file", "path": "nats.creds"},
            "transport": {"type": "tls"}
        },
        "openbao": {
            "address": "https://openbao.example",
            "validation": {
                "role_id": "kms",
                "secret_id_file": "secret-id",
                "token_role": "kms-validation",
                "token_policy": "kms-validation"
            },
            "data_plane": {"workload_jwt_file": "workload.jwt"}
        }
    }"#;
    assert!(
        trogon_key_custody::KeyCustodyProcessConfig::from_json(config, workspace.path()).is_ok(),
        "explicit authority configuration"
    );
}

#[test]
fn process_configuration_rejects_plaintext_openbao_and_duplicate_buckets() {
    let workspace = tempfile::tempdir().expect("workspace");
    let base = serde_json::json!({
        "version": 1,
        "nats": {
            "servers": ["nats://127.0.0.1:4222"],
            "authentication": {"type": "credentials_file", "path": "nats.creds"},
            "transport": {"type": "plaintext_loopback"}
        },
        "openbao": {
            "address": "http://openbao.example",
            "validation": {
                "role_id": "kms",
                "secret_id_file": "secret-id",
                "token_role": "kms-validation",
                "token_policy": "kms-validation"
            },
            "data_plane": {"workload_jwt_file": "workload.jwt"}
        }
    });
    let bytes = serde_json::to_vec(&base).expect("config bytes");
    assert!(trogon_key_custody::KeyCustodyProcessConfig::from_json(&bytes, workspace.path()).is_err());

    let mut duplicate = base;
    duplicate["openbao"]["address"] = "https://openbao.example".into();
    duplicate["storage"] = serde_json::json!({"projection_bucket": KEY_CUSTODY_SNAPSHOT_BUCKET});
    let bytes = serde_json::to_vec(&duplicate).expect("config bytes");
    assert!(matches!(
        trogon_key_custody::KeyCustodyProcessConfig::from_json(&bytes, workspace.path()),
        Err(trogon_key_custody::KeyCustodyProcessConfigError::DuplicateStoreBucket(
            _
        ))
    ));
}

#[test]
fn registration_subject_prefix_remains_the_authoritative_namespace() {
    assert_eq!(KEY_CUSTODY_EVENT_SUBJECT_PREFIX, "trogon.key_custody.registration");
}
