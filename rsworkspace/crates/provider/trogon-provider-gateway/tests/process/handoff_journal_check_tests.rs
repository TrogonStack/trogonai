//! Packaged `handoff-journal-check` against nine restricted mTLS journal identities.
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use async_nats::jetstream::{self, kv};
use nkeys::{KeyPair, XKey};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::timeout;
use trogon_key_custody::SEALING_KEY_INVALIDATIONS_BUCKET;
use trogon_model_access::provider_connection::validation::session::{
    PRIMARY_COMPLETIONS_STREAM, SENDER_RECOVERY_STREAM,
};
use trogon_nats::{
    ClientCertificate, Location, NatsConfig, NatsTls, NatsToken, connect_once, test_support::TlsJetStreamCluster,
};
use trogon_secrets_client::TenantAccount;
use trogon_std::env::{ReadEnv, SystemEnv};

const DEADLINE: Duration = Duration::from_secs(120);
const ADMIN: &str = "fixture-admin";
const SENDER: &str = "sender";
const RECIPIENT: &str = "recipient";
const HOLDERS: [&str; 3] = ["sender", "recipient", "recovery"];
const ROLES: [&str; 3] = ["monitor", "lease", "storage"];

fn identity(holder: &str, role: &str) -> NatsToken {
    NatsToken::new(format!("{holder}-{role}")).expect("fixture identity")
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

async fn export(tenant: &TenantAccount, args: &[&str]) -> Value {
    let mut command = gateway_command();
    command
        .args(["handoff-journal-config", "--tenant", tenant.as_str()])
        .args(args);
    let result = timeout(DEADLINE, command.output()).await.unwrap().unwrap();
    assert!(result.status.success() && result.stderr.is_empty());
    serde_json::from_slice(&result.stdout).unwrap()
}

async fn journal_stream(tenant: &TenantAccount, store: &str) -> jetstream::stream::Config {
    serde_json::from_value(export(tenant, &["stream", "--store", store]).await).unwrap()
}

fn gateway_command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-provider-gateway"));
    command
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(profile) = SystemEnv.var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    command
}

async fn stream_messages(js: &jetstream::Context, name: &str) -> u64 {
    js.get_stream(name)
        .await
        .expect("journal stream")
        .get_info()
        .await
        .expect("journal stream info")
        .state
        .messages
}

fn write_journals_toml(cluster: &TlsJetStreamCluster, path: &Path) {
    let mut document = String::new();
    for holder in HOLDERS {
        for role in ROLES {
            let settings = cluster
                .config(&identity(holder, role))
                .unwrap_or_else(|| panic!("{holder}-{role} certificate"));
            let (ca, cert, key) = tls_paths(&settings);
            document.push_str(&format!(
                r#"[{holder}.{role}]
url = "{}"
ca = "{}"
client_cert = "{}"
client_key = "{}"
"#,
                nats_url(&settings),
                ca.display(),
                cert.display(),
                key.display()
            ));
        }
    }
    std::fs::write(path, document).expect("write journals.toml");
}

#[tokio::test]
async fn handoff_journal_check_opens_both_streams_without_writing() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let primary = XKey::new().public_key();
    let recovery = XKey::new().public_key();
    let mut users = Vec::new();
    for holder in HOLDERS {
        for role in ROLES {
            let permissions = if role == "lease" {
                // No issuer or lease request permission is needed for this check.
                json!({"publish": [], "subscribe": []})
            } else {
                let grants = export(&tenant, &["grants", "--holder", holder, "--role", role]).await;
                json!({"publish": grants["publish_allow"], "subscribe": grants["subscribe_allow"]})
            };
            users.push((identity(holder, role), permissions));
        }
    }

    let cluster = TlsJetStreamCluster::start(&users).await;
    let admin = NatsToken::new(ADMIN).expect("admin identity");
    let admin_config = cluster.config(&admin).expect("admin certificate");
    let admin_client = connect_once(&admin_config, admin_config.auth.clone(), Duration::from_secs(5))
        .await
        .expect("admin connect");
    let js = jetstream::new(admin_client);
    js.create_key_value(kv::Config {
        bucket: SEALING_KEY_INVALIDATIONS_BUCKET.into(),
        history: 1,
        max_age: Duration::from_secs(3600),
        storage: jetstream::stream::StorageType::File,
        num_replicas: 3,
        ..Default::default()
    })
    .await
    .expect("provision SEALING_KEY_INVALIDATIONS");
    js.create_stream(journal_stream(&tenant, "primary").await)
        .await
        .expect("provision primary completions");
    assert_eq!(stream_messages(&js, PRIMARY_COMPLETIONS_STREAM).await, 0);

    let directory = tempfile::tempdir().expect("journals directory");
    let journals = directory.path().join("journals.toml");
    write_journals_toml(&cluster, &journals);

    let check = async |account: &str| {
        let mut command = gateway_command();
        command
            .arg("handoff-journal-check")
            .arg("--journals")
            .arg(&journals)
            .args([
                "--tenant",
                account,
                "--sender",
                SENDER,
                "--recipient",
                RECIPIENT,
                "--primary-xkey",
                &primary,
                "--recovery-xkey",
                &recovery,
            ]);
        timeout(DEADLINE, command.output()).await.unwrap().unwrap()
    };
    let missing = check(tenant.as_str()).await;
    assert!(!missing.status.success());
    assert!(missing.stdout.is_empty());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("handoff journal holders could not open"));
    assert!(!String::from_utf8_lossy(&missing.stderr).contains(&*directory.path().to_string_lossy()));
    assert_eq!(stream_messages(&js, PRIMARY_COMPLETIONS_STREAM).await, 0);
    assert!(js.get_stream(SENDER_RECOVERY_STREAM).await.is_err());

    js.create_stream(journal_stream(&tenant, "recovery").await)
        .await
        .expect("provision sender recoveries");
    assert_eq!(stream_messages(&js, SENDER_RECOVERY_STREAM).await, 0);

    let other = KeyPair::new_account().public_key();
    let refused = check(&other).await;
    assert!(!refused.status.success() && refused.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&refused.stderr).contains(&other));

    let ready = check(tenant.as_str()).await;
    assert!(ready.status.success(), "both journals must open");
    assert!(ready.stderr.is_empty());
    assert!(ready.stdout == b"{\"journals\":\"ready\"}\n");
    assert_eq!(stream_messages(&js, PRIMARY_COMPLETIONS_STREAM).await, 0);
    assert_eq!(stream_messages(&js, SENDER_RECOVERY_STREAM).await, 0);
}
