//! Packaged Session approval publisher and worker-check CLIs against restricted mTLS JetStream identities.

#[path = "worker_check_tests.rs"]
mod worker_check_tests;

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nkeys::KeyPair;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::timeout;
use trogon_model_access::provider_connection::validation::session::{
    APPROVAL_STREAM, ApprovalPermissions, ApprovalRole, approval_stream_config,
};
use trogon_nats::{
    ClientCertificate, Location, NatsConfig, NatsTls, NatsToken, connect_once, test_support::TlsJetStreamCluster,
};
use trogon_secrets_client::TenantAccount;
use trogon_std::env::{ReadEnv, SystemEnv};

const DEADLINE: Duration = Duration::from_secs(30);
const ADMIN: &str = "fixture-admin";
const SOURCE: &str = "source-owner";
const TURN: &str = "turn-owner";
const PLAN_DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const SENTINEL: &str = "malformed-session-approval-sentinel";

fn expiry_ms() -> u64 {
    u64::try_from(
        (SystemTime::now() + Duration::from_secs(3_600))
            .duration_since(UNIX_EPOCH)
            .expect("system clock after unix epoch")
            .as_millis(),
    )
    .expect("expiry fits u64")
}

fn role_permissions(tenant: &TenantAccount, role: ApprovalRole) -> Value {
    let grants = ApprovalPermissions::for_role(tenant, role).expect("fixture approval grants");
    json!({
        "publish": grants.publish_allow(),
        "subscribe": grants.subscribe_allow(),
    })
}

fn tls_paths(config: &NatsConfig) -> (&Path, &Path, &Path) {
    let NatsTls::Enabled {
        ca: Some(Location::Path(ca)),
        client_cert:
            Some(ClientCertificate {
                cert: Location::Path(cert),
                key: Location::Path(key),
            }),
    } = config.tls.as_ref().expect("tls enabled")
    else {
        panic!("cluster identity must carry verified client certificate paths");
    };
    (ca.as_path(), cert.as_path(), key.as_path())
}

fn nats_url(config: &NatsConfig) -> String {
    let server = config.servers.first().expect("cluster advertises one reachable server");
    if server.starts_with("tls://") {
        server.clone()
    } else {
        format!("tls://{server}")
    }
}

fn approval_stdin(tenant: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "tenant": tenant,
        "namespace": "workspace",
        "session_id": "session",
        "decision": {
            "source": {
                "grant_id": "grant",
                "caller": {"kind": "person", "id": "reader"},
                "plan_digest": PLAN_DIGEST,
            }
        }
    }))
    .expect("encode approval stdin")
}

fn gateway_command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-provider-gateway"));
    command
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(profile) = SystemEnv.var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    command
}

fn tls_identity_args(config: &NatsConfig, tenant: &str) -> [String; 10] {
    let (ca, cert, key) = tls_paths(config);
    let url = nats_url(config);
    [
        "--tenant".into(),
        tenant.into(),
        "--nats-url".into(),
        url,
        "--ca".into(),
        ca.to_str().expect("utf-8 ca path").into(),
        "--client-cert".into(),
        cert.to_str().expect("utf-8 client cert path").into(),
        "--client-key".into(),
        key.to_str().expect("utf-8 client key path").into(),
    ]
}

fn session_approval(config: &NatsConfig, tenant: &str, role: &str) -> Command {
    let mut command = gateway_command();
    command.arg("session-approval");
    command.args(tls_identity_args(config, tenant));
    command.args(["--role", role]);
    command
}

async fn run(command: &mut Command, stdin: &[u8]) -> std::process::Output {
    let mut child = command.spawn().expect("spawn gateway command");
    {
        let mut input = child.stdin.take().expect("gateway command stdin");
        input.write_all(stdin).await.expect("write gateway command stdin");
    }
    timeout(DEADLINE, child.wait_with_output())
        .await
        .expect("gateway command finished before deadline")
        .expect("gateway command wait")
}

fn assert_json_only(stdout: &[u8], expected: Value) {
    let mut cursor = std::io::Cursor::new(stdout);
    let printed: Value = serde_json::from_reader(&mut cursor).expect("stdout must be one JSON value");
    assert_eq!(printed, expected);
    assert_eq!(
        cursor.position() as usize,
        stdout.len(),
        "stdout must contain only the JSON result"
    );
}

fn assert_failed_without_echo(output: &std::process::Output, forbidden: &[&str]) {
    assert!(!output.status.success(), "command must fail closed");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stdout.contains("\"action\":\"approved\"")
            && !stdout.contains("\"action\":\"revoked\"")
            && !stdout.contains("\"approvals\":\"live\""),
        "failed run must not report a successful approval outcome"
    );
    for value in forbidden {
        assert!(!stdout.contains(value), "stdout must not echo rejected input");
        assert!(!stderr.contains(value), "stderr must not echo rejected input");
    }
}

async fn stream_messages(js: &async_nats::jetstream::Context) -> u64 {
    js.get_stream(APPROVAL_STREAM)
        .await
        .expect("approval stream")
        .get_info()
        .await
        .expect("approval stream info")
        .state
        .messages
}

async fn provisioned_cluster(
    users: &[(NatsToken, Value)],
    tenant: &TenantAccount,
) -> (TlsJetStreamCluster, NatsConfig) {
    let cluster = TlsJetStreamCluster::start(users).await;
    let admin = NatsToken::new(ADMIN).expect("admin identity");
    let admin_config = cluster.config(&admin).expect("admin certificate");
    let admin_client = connect_once(&admin_config, admin_config.auth.clone(), Duration::from_secs(5))
        .await
        .expect("admin connect");
    let js = async_nats::jetstream::new(admin_client);
    js.create_stream(approval_stream_config(tenant))
        .await
        .expect("provision approval stream via admin only");
    assert_eq!(stream_messages(&js).await, 0);
    (cluster, admin_config)
}

async fn fixture() -> (TlsJetStreamCluster, TenantAccount, NatsConfig, NatsConfig, NatsConfig) {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant account");
    let source = NatsToken::new(SOURCE).expect("source identity");
    let turn = NatsToken::new(TURN).expect("turn identity");
    let (cluster, admin_config) = provisioned_cluster(
        &[
            (source.clone(), role_permissions(&tenant, ApprovalRole::Source)),
            (turn.clone(), role_permissions(&tenant, ApprovalRole::Turn)),
        ],
        &tenant,
    )
    .await;
    let source_config = cluster.config(&source).expect("source certificate");
    let turn_config = cluster.config(&turn).expect("turn certificate");
    (cluster, tenant, admin_config, source_config, turn_config)
}

#[tokio::test]
async fn packaged_session_approval_cli_enforces_role_cert_retry_and_revoke() {
    let (_cluster, tenant, admin_config, source_config, turn_config) = fixture().await;
    let account = tenant.as_str();
    let body = approval_stdin(account);
    let expires = expiry_ms().to_string();
    let admin = connect_once(&admin_config, admin_config.auth.clone(), Duration::from_secs(5))
        .await
        .expect("admin reconnect");
    let js = async_nats::jetstream::new(admin);

    let denied = run(
        session_approval(&turn_config, account, "source").args(["approve", "--expires-at-ms", &expires]),
        &body,
    )
    .await;
    assert_failed_without_echo(&denied, &[PLAN_DIGEST]);
    assert_eq!(stream_messages(&js).await, 0);

    let turn = serde_json::to_vec(&json!({
        "tenant": account, "namespace": "workspace", "session_id": "session",
        "decision": {"turn": {
            "caller": {"kind": "person", "id": "reader"},
            "outcome_writer": {"kind": "service", "id": "writer"},
            "execution_attempt_id": "attempt", "turn_id": "turn",
            "user_message_id": "request", "assistant_message_id": "reply",
            "plan_digest": PLAN_DIGEST, "started_digest": "ab".repeat(32),
            "prompt_text_digest": "cd".repeat(32)
        }}
    }))
    .unwrap();
    let denied = run(
        session_approval(&source_config, account, "turn").args(["approve", "--expires-at-ms", &expires]),
        &turn,
    )
    .await;
    assert_failed_without_echo(&denied, &[PLAN_DIGEST, account]);
    assert_eq!(stream_messages(&js).await, 0);

    let approved = run(
        session_approval(&source_config, account, "source").args(["approve", "--expires-at-ms", &expires]),
        &body,
    )
    .await;
    assert!(approved.status.success(), "source owner must approve");
    assert!(
        approved.stderr.is_empty(),
        "successful approve writes JSON only on stdout"
    );
    let first: Value = serde_json::from_slice(&approved.stdout).expect("approve JSON");
    assert_eq!(first["action"], "approved");
    let revision = first["revision"].as_u64().expect("revision");
    assert!(revision > 0);
    assert_json_only(&approved.stdout, json!({"action": "approved", "revision": revision}));
    assert_eq!(stream_messages(&js).await, 1);

    let retry = run(
        session_approval(&source_config, account, "source").args(["approve", "--expires-at-ms", &expires]),
        &body,
    )
    .await;
    assert!(retry.status.success(), "exact retry must succeed");
    assert_json_only(&retry.stdout, json!({"action": "approved", "revision": revision}));
    assert_eq!(stream_messages(&js).await, 1);

    let stale = revision.saturating_add(1).to_string();
    let stale_revoke = run(
        session_approval(&source_config, account, "source").args(["revoke", "--revision", &stale]),
        &body,
    )
    .await;
    assert_failed_without_echo(&stale_revoke, &[PLAN_DIGEST]);
    assert_eq!(stream_messages(&js).await, 1);

    let revision_text = revision.to_string();
    let revoked = run(
        session_approval(&source_config, account, "source").args(["revoke", "--revision", &revision_text]),
        &body,
    )
    .await;
    assert!(revoked.status.success(), "matching revoke must succeed");
    assert!(
        revoked.stderr.is_empty(),
        "successful revoke writes JSON only on stdout"
    );
    assert_json_only(&revoked.stdout, json!({"action": "revoked", "revision": revision}));
    assert_eq!(stream_messages(&js).await, 2);

    let reapprove = run(
        session_approval(&source_config, account, "source").args(["approve", "--expires-at-ms", &expires]),
        &body,
    )
    .await;
    assert_failed_without_echo(&reapprove, &[PLAN_DIGEST]);
    assert_eq!(stream_messages(&js).await, 2);

    let accepted = run(
        session_approval(&turn_config, account, "turn").args(["approve", "--expires-at-ms", &expires]),
        &turn,
    )
    .await;
    assert!(accepted.status.success(), "turn owner must approve the same input");
    assert!(accepted.stderr.is_empty());
    assert_eq!(stream_messages(&js).await, 3);
}

#[tokio::test]
async fn packaged_session_approval_cli_rejects_malformed_stdin_without_echo() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let account = tenant.as_str();
    let malformed = format!(r#"{{"tenant":"{account}","sentinel":"{SENTINEL}"}}"#);
    let output = run(
        Command::new(env!("CARGO_BIN_EXE_trogon-provider-gateway"))
            .env_clear()
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .args([
                "session-approval",
                "--tenant",
                account,
                "--role",
                "source",
                "--nats-url",
                "tls://localhost:4222",
                "--creds",
                "/absent.creds",
                "approve",
                "--expires-at-ms",
                &expiry_ms().to_string(),
            ]),
        malformed.as_bytes(),
    )
    .await;
    assert_failed_without_echo(&output, &[SENTINEL, account]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("expected one matching Session decision"));
    assert!(output.stdout.is_empty());
}
