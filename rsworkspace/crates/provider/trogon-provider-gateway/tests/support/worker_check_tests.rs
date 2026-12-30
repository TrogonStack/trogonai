//! Worker checks use a dedicated reader alongside two independent owners.
//! Assignment checks reuse the same mTLS fixture with a separate source owner.

#[path = "assignment_check_tests.rs"]
mod assignment_check_tests;

use ed25519_dalek::SigningKey;
use rand_core::OsRng;

use super::*;

const LAUNCH: &str = "launch-owner";
const PRIMARY: &str = "primary-owner";
const READER: &str = "approval-reader";
const ATTEMPT: &str = "attempt";
const MISMATCHED_ATTEMPT: &str = "mismatched-worker-attempt";

fn hex32(byte: u8) -> String {
    hex::encode([byte; 32])
}

fn distinct_public_keys() -> (String, String) {
    let supervisor = SigningKey::generate(&mut OsRng).verifying_key();
    let confirmation = SigningKey::generate(&mut OsRng).verifying_key();
    assert_ne!(supervisor.as_bytes(), confirmation.as_bytes());
    (hex::encode(supervisor.as_bytes()), hex::encode(confirmation.as_bytes()))
}

fn launch_body(supervisor_key: &str, confirmation_key: &str) -> Value {
    json!({
        "attempt": ATTEMPT,
        "execution_subject": "supervisor",
        "start_digest": hex32(1),
        "host_artifact_digest": hex32(2),
        "supervisor_artifact_digest": hex32(3),
        "product_artifact_digest": hex32(4),
        "adapter_artifact_digest": hex32(5),
        "supervisor_key": supervisor_key,
        "confirmation_key": confirmation_key
    })
}

fn primary_body() -> Value {
    json!({
        "attempt": ATTEMPT,
        "reader": {"kind": "person", "id": "reader"},
        "audience": "model-access",
        "plan_digest": PLAN_DIGEST,
        "model": "gpt-test",
        "driver": {
            "driver_id": "responses",
            "version": "1",
            "definition_digest": hex32(0x11),
            "translation_contract": {
                "message_type": "fixture.Translation",
                "version": "1",
                "definition_digest": hex32(0x12)
            }
        }
    })
}

fn decision_stdin(tenant: &str, decision: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "tenant": tenant,
        "namespace": "workspace",
        "session_id": "session",
        "decision": decision
    }))
    .expect("encode decision stdin")
}

fn worker_check_stdin(tenant: &str, launch: &Value, primary: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "tenant": tenant,
        "namespace": "workspace",
        "session_id": "session",
        "launch": launch,
        "primary": primary
    }))
    .expect("encode worker-check stdin")
}

fn session_worker_check(config: &NatsConfig, tenant: &str) -> Command {
    let mut command = gateway_command();
    command.arg("session-worker-check");
    command.args(tls_identity_args(config, tenant));
    command
}

async fn worker_reader_fixture() -> (
    TlsJetStreamCluster,
    TenantAccount,
    NatsConfig,
    NatsConfig,
    NatsConfig,
    NatsConfig,
    NatsConfig,
) {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant account");
    let launch = NatsToken::new(LAUNCH).expect("launch identity");
    let primary = NatsToken::new(PRIMARY).expect("primary identity");
    let reader = NatsToken::new(READER).expect("reader identity");
    let source = NatsToken::new(SOURCE).expect("source identity");
    let (cluster, admin_config) = provisioned_cluster(
        &[
            (launch.clone(), role_permissions(&tenant, ApprovalRole::Launch)),
            (primary.clone(), role_permissions(&tenant, ApprovalRole::Primary)),
            (reader.clone(), role_permissions(&tenant, ApprovalRole::ReadOnly)),
            (source.clone(), role_permissions(&tenant, ApprovalRole::Source)),
        ],
        &tenant,
    )
    .await;
    let launch_config = cluster.config(&launch).expect("launch certificate");
    let primary_config = cluster.config(&primary).expect("primary certificate");
    let reader_config = cluster.config(&reader).expect("reader certificate");
    let source_config = cluster.config(&source).expect("source certificate");
    (
        cluster,
        tenant,
        admin_config,
        launch_config,
        primary_config,
        reader_config,
        source_config,
    )
}

#[tokio::test]
async fn packaged_session_worker_check_requires_live_paired_grants_without_writes() {
    let (_cluster, tenant, admin_config, launch_config, primary_config, reader_config, _source_config) =
        worker_reader_fixture().await;
    let account = tenant.as_str();
    let expires = expiry_ms().to_string();
    let (supervisor_key, confirmation_key) = distinct_public_keys();
    let launch = launch_body(&supervisor_key, &confirmation_key);
    let primary = primary_body();
    let launch_publish = decision_stdin(account, json!({ "launch": launch.clone() }));
    let primary_publish = decision_stdin(account, json!({ "primary": primary.clone() }));
    let paired = worker_check_stdin(account, &launch, &primary);
    let mut mismatched_primary = primary.clone();
    mismatched_primary["attempt"] = json!(MISMATCHED_ATTEMPT);
    let mismatched = worker_check_stdin(account, &launch, &mismatched_primary);
    let forbidden = [
        PLAN_DIGEST,
        account,
        &supervisor_key,
        &confirmation_key,
        MISMATCHED_ATTEMPT,
    ];
    let admin = connect_once(&admin_config, admin_config.auth.clone(), Duration::from_secs(5))
        .await
        .expect("admin reconnect");
    let js = async_nats::jetstream::new(admin);

    let missing = run(&mut session_worker_check(&reader_config, account), &paired).await;
    assert_failed_without_echo(&missing, &forbidden);
    assert_eq!(stream_messages(&js).await, 0);

    let approved_launch = run(
        session_approval(&launch_config, account, "launch").args(["approve", "--expires-at-ms", &expires]),
        &launch_publish,
    )
    .await;
    assert!(approved_launch.status.success(), "launch owner must approve");
    let launch_receipt: Value = serde_json::from_slice(&approved_launch.stdout).expect("launch approve JSON");
    assert_eq!(launch_receipt["action"], "approved");
    let launch_revision = launch_receipt["revision"].as_u64().expect("launch revision");
    assert_eq!(stream_messages(&js).await, 1);

    let approved_primary = run(
        session_approval(&primary_config, account, "primary").args(["approve", "--expires-at-ms", &expires]),
        &primary_publish,
    )
    .await;
    assert!(approved_primary.status.success(), "primary owner must approve");
    assert_eq!(stream_messages(&js).await, 2);

    let refused = run(&mut session_worker_check(&reader_config, account), &mismatched).await;
    assert_failed_without_echo(&refused, &forbidden);
    assert_eq!(stream_messages(&js).await, 2);

    let live = run(&mut session_worker_check(&reader_config, account), &paired).await;
    assert!(live.status.success(), "exact live pair must succeed");
    assert!(live.stderr.is_empty(), "successful check writes JSON only on stdout");
    assert_json_only(&live.stdout, json!({"approvals": "live"}));
    assert_eq!(stream_messages(&js).await, 2);

    let revision = launch_revision.to_string();
    let revoked = run(
        session_approval(&launch_config, account, "launch").args(["revoke", "--revision", &revision]),
        &launch_publish,
    )
    .await;
    assert!(revoked.status.success(), "matching launch revoke must succeed");
    assert_eq!(stream_messages(&js).await, 3);

    let withdrawn = run(&mut session_worker_check(&reader_config, account), &paired).await;
    assert_failed_without_echo(&withdrawn, &forbidden);
    assert_eq!(stream_messages(&js).await, 3);
}
