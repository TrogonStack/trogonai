//! Exercise the shipped binary with independent TLS history and relay peers.
use super::*;
use async_nats::jetstream::{self, kv};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand_core::{OsRng, RngCore as _};
use sha2::{Digest as _, Sha256};
use std::os::unix::fs::OpenOptionsExt as _;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer},
};
use trogon_connector_control::{connection_grants::ConnectionGrantEvent, connections::ConnectionEvent};
use trogon_decider::{EventEncode as _, EventType as _};
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{Event, EventId, Headers};
use trogon_nats::{NatsConfig, test_support::TlsTestServer};
use trogon_secrets_client::TenantAccount;
use trogon_std::env::InMemoryEnv;
use trogonai_proto::connections::{connections::v1alpha1 as connections, grants::v1alpha1 as grants};
use zeroize::Zeroizing;

const CONNECTION: &str = "connections.project.personal";
const GRANT: &str = "grants.project.grant";
const MESSAGE: &str =
    r#"{"model":"claude-sonnet-4-6","max_tokens":10,"messages":[{"role":"user","content":"Hello"}],"stream":true}"#;
const COUNT: &str = r#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"Hello"}]}"#;
const TOKENS: &str = r#"{ "input_tokens": 9 }"#;
const STREAM: &str = "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

async fn append(js: &jetstream::Context, subject: &str, name: &str, content: Vec<u8>) {
    let event = Event {
        id: EventId::new(uuid::Uuid::new_v4()),
        r#type: name.to_owned(),
        content,
        headers: Headers::new(),
    };
    append_stream(js, StreamSubject::new(subject).unwrap(), None, &[event])
        .await
        .unwrap();
}

async fn histories(js: &jetstream::Context, tenant: &TenantAccount, seed: [u8; 32], origin: &str) -> ConnectionEvent {
    for (name, prefixes) in [
        ("ACCOUNTS", vec!["connections.>", "apps.>", "catalog.>"]),
        ("GRANTS", vec!["grants.>"]),
    ] {
        js.create_stream(jetstream::stream::Config {
            name: name.into(),
            subjects: prefixes.into_iter().map(String::from).collect(),
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .unwrap();
    }
    for bucket in ["ACCOUNTS_SNAPSHOTS", "PROJECTIONS", "GRANT_SNAPSHOTS"] {
        js.create_key_value(kv::Config {
            bucket: bucket.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    }
    let (connection, mut grant) = trogon_model_access::test_gateway::test_histories(tenant, seed);
    grant
        .terms
        .get_or_insert_default()
        .proxy_binding
        .get_or_insert_default()
        .relay_origin = origin.to_owned();
    let reserved = connections::ConnectionReserved {
        connection_id: connection.id.clone(),
        resource_parent: connection.resource_parent.clone(),
        owner: connection.owner,
        connector_release_ref: connection.connector_release_ref,
        provider_app_ref: connection.provider_app_ref,
    };
    let active = connections::ConnectionActivated {
        connection_id: connection.id.clone(),
        resource_parent: connection.resource_parent.clone(),
        configuration: connection.configuration,
        authorization: connection.authorization,
        ..Default::default()
    };
    for event in [
        connections::connection_event::Event::Reserved(Box::new(reserved)),
        connections::connection_event::Event::Activated(Box::new(active)),
    ] {
        let wire = ConnectionEvent(connections::ConnectionEvent { event: Some(event) });
        append(js, CONNECTION, wire.event_type().unwrap(), wire.encode().unwrap()).await;
    }
    let prepared = grants::ConnectionGrantPrepared {
        grant_id: grant.grant_id.clone(),
        resource_parent: grant.resource_parent.clone(),
        terms: grant.terms,
    };
    let activated = grants::ConnectionGrantActivated {
        grant_id: grant.grant_id,
        resource_parent: grant.resource_parent,
    };
    for event in [
        grants::connection_grant_event::Event::Prepared(Box::new(prepared)),
        grants::connection_grant_event::Event::Activated(Box::new(activated)),
    ] {
        let wire = ConnectionGrantEvent(grants::ConnectionGrantEvent { event: Some(event) });
        append(js, GRANT, wire.event_type().unwrap(), wire.encode().unwrap()).await;
    }
    let revoked = connections::ConnectionRevoked {
        connection_id: connection.id,
        resource_parent: connection.resource_parent,
        trigger: connections::RevocationTrigger::Disconnect.into(),
    };
    ConnectionEvent(connections::ConnectionEvent {
        event: Some(connections::connection_event::Event::Revoked(Box::new(revoked))),
    })
}

async fn relay(listener: TcpListener, tls: TlsAcceptor) {
    for (suffix, payload, mime, response) in [
        ("", MESSAGE, "text/event-stream", STREAM),
        ("/count_tokens", COUNT, "application/json", TOKENS),
    ] {
        let mut socket = BufReader::new(tls.accept(listener.accept().await.unwrap().0).await.unwrap());
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert!(headers.len() < 16384 && socket.read_line(&mut headers).await.unwrap() > 0);
        }
        let headers = headers.to_lowercase();
        assert!(headers.starts_with(&format!("post /v1/connection-proxy/v1/messages{suffix} http/1.1\r\n")));
        assert!(headers.contains("\r\nsignature:"));
        assert!(!headers.contains("authorization:") && !headers.contains("x-api-key:"));
        let mut body = vec![0; payload.len()];
        socket.read_exact(&mut body).await.unwrap();
        assert_eq!(body, payload.as_bytes());
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nTrogon-Connection-Response: upstream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{response}\r\n0\r\n\r\n",response.len()).as_bytes()).await.unwrap();
        socket.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn standalone_binary_replays_grant_signs_native_requests_and_exits_on_disconnect() {
    timeout(
        Duration::from_secs(60),
        smoke(env!("CARGO_BIN_EXE_trogonai-llm-gateway"), "serve"),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn standalone_binary_compatibility_command_serves_the_same_gateway() {
    timeout(
        Duration::from_secs(60),
        smoke(env!("CARGO_BIN_EXE_trogon-provider-gateway"), "serve-llm"),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn standalone_binary_requires_serve_and_settings_and_excludes_operator_commands() {
    let dir = tempfile::tempdir().unwrap();
    let binary = env!("CARGO_BIN_EXE_trogonai-llm-gateway");
    for args in [
        &[][..],
        &["serve"],
        &["--settings", "missing.toml"],
        &["serve-provider-console", "--help"],
    ] {
        let status = timeout(DEADLINE, gateway_command(binary, dir.path()).args(args).status())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.code(), Some(2));
    }
    let output = gateway_command(binary, dir.path())
        .args(["serve", "--help"])
        .stdout(Stdio::piped())
        .output()
        .await
        .unwrap();
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("trogonai-llm-gateway serve --settings")
    );
}

async fn smoke(binary: &str, subcommand: &str) {
    trogon_std::tls::install_default_crypto_provider();
    let broker = TlsTestServer::start_jetstream_verifying_clients().await;
    let env = InMemoryEnv::new();
    let vars = [
        ("NATS_URL", format!("nats://{}", broker.address())),
        ("NATS_CA", broker.ca().to_string_lossy().into_owned()),
        ("NATS_CERT", broker.client_cert().to_string_lossy().into_owned()),
        ("NATS_KEY", broker.client_key().to_string_lossy().into_owned()),
    ];
    for (name, value) in &vars {
        env.set(*name, value);
    }
    let client = trogon_nats::connect(&NatsConfig::from_env(&env), DEADLINE)
        .await
        .unwrap();
    let js = jetstream::new(client);
    let tenant = TenantAccount::parse(&nkeys::KeyPair::new_account().public_key()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut seed = Zeroizing::new([0; 32]);
    OsRng.fill_bytes(seed.as_mut());
    let seed_file = dir.path().join("fixture.key");
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&seed_file)
        .unwrap();
    std::io::Write::write_all(&mut file, seed.as_slice()).unwrap();
    let mut token = Zeroizing::new([0; 32]);
    OsRng.fill_bytes(token.as_mut());
    let bearer = Zeroizing::new(URL_SAFE_NO_PAD.encode(token.as_slice()));
    let digest = hex::encode(Sha256::digest(bearer.as_bytes()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("https://{}", listener.local_addr().unwrap());
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
    let tls = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.cert.der().clone()],
            PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        )
        .unwrap();
    let peer = tokio::spawn(relay(listener, TlsAcceptor::from(Arc::new(tls))));
    let disconnect = histories(&js, &tenant, *seed, &origin).await;
    let address = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let policy = dir.path().join("gateway.toml");
    let expires = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + 90;
    let port = address.port();
    let seed_path = seed_file.display();
    let root = cert.cert.pem();
    std::fs::write(
        &policy,
        format!(
            r#"
port = {port}
tenant_account = "{tenant}"
person = "fixture"
bearer_sha256 = "{digest}"
expires_unix_seconds = {expires}
confirmation_seed_file = "{seed_path}"
[account]
tenant_node = "tenant"
spiffe_id = "spiffe://example.test/gateway/one"
project = "project"
connection = "personal"
revision = 2
provider_app = "app"
grant = "grant"
relay_origin = "{origin}"
relay_ca_pem = """{root}"""
upstream_host = "api.example.invalid"
model = "claude-sonnet-4-6"
[history]
grants_stream = "GRANTS"
grants_snapshots = "GRANT_SNAPSHOTS"
grants_prefix = "grants"
connections_stream = "ACCOUNTS"
connections_snapshots = "ACCOUNTS_SNAPSHOTS"
projections = "PROJECTIONS"
catalog_prefix = "catalog"
app_prefix = "apps"
connection_prefix = "connections"
"#
        ),
    )
    .unwrap();
    let mut child = gateway_command(binary, dir.path())
        .envs(vars)
        .args([subcommand, "--settings"])
        .arg(policy)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    loop {
        let line = lines
            .next_line()
            .await
            .unwrap()
            .expect("standalone gateway exited before readiness");
        if line.contains("managed LLM gateway listening on loopback") {
            break;
        }
    }
    let http = reqwest::Client::builder().no_proxy().timeout(DEADLINE).build().unwrap();
    for (suffix, payload, expected) in [("", MESSAGE, STREAM), ("/count_tokens", COUNT, TOKENS)] {
        let request = || {
            http.post(format!("http://{address}/v1/messages{suffix}"))
                .header("content-type", "application/json")
                .header("anthropic-version", "2023-06-01")
                .body(payload)
        };
        assert_eq!(request().send().await.unwrap().status(), 401);
        let result = request().bearer_auth(bearer.as_str()).send().await.unwrap();
        assert_eq!(result.status(), 200);
        assert_eq!(result.bytes().await.unwrap().as_ref(), expected.as_bytes());
    }
    peer.await.unwrap();
    append(
        &js,
        CONNECTION,
        disconnect.event_type().unwrap(),
        disconnect.encode().unwrap(),
    )
    .await;
    assert!(!timeout(DEADLINE, child.wait()).await.unwrap().unwrap().success());
    assert!(TcpStream::connect(address).await.is_err());
}
