//! Exercise the shipped binary with independent TLS history and relay peers.
use super::*;
use async_nats::jetstream;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature, SigningKey};
use rand_core::{OsRng, RngCore as _};
use sha2::{Digest as _, Sha256};
use std::os::unix::fs::OpenOptionsExt as _;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer},
};
use trogon_model_access::provider_connection::validation::session::oauth::PersonalProtocol;
use trogon_nats::{NatsConfig, test_support::TlsTestServer};
use trogon_secrets_client::TenantAccount;
use trogon_std::env::InMemoryEnv;
use zeroize::Zeroizing;

#[path = "standalone_telemetry.rs"]
mod telemetry;
#[path = "../../src/test_gateway_history.rs"]
mod test_gateway_history;
const RESPONSE_REQUEST: &str = r#" {"model":"gpt-6.3-astra","input":[{"role":"user","content":[{"type":"input_text","text":"Recommend whether to refund order 42"}]}],"store":false,"stream":true,"future":1.00} "#;
const RESPONSE_STREAM: &str =
    "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n";
const DECISION_STREAM: &str = concat!(
    "event: response.completed\n",
    r#"data: {"type":"response.completed","response":{"id":"resp_fixture","model":"gpt-6.3-astra","status":"completed","output":[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"approve"}]}]}}"#,
    "\n\n",
);
const MESSAGE: &str =
    r#"{"model":"claude-sonnet-4-6","max_tokens":10,"messages":[{"role":"user","content":"Hello"}],"stream":true}"#;
const COUNT: &str = r#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"Hello"}]}"#;
const TOKENS: &str = r#"{ "input_tokens": 9 }"#;
const STREAM: &str = "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

fn exchanges(protocol: PersonalProtocol) -> &'static [(&'static str, &'static str, &'static str, &'static str)] {
    match protocol {
        PersonalProtocol::Responses => &[("/v1/responses", RESPONSE_REQUEST, "text/event-stream", RESPONSE_STREAM)],
        PersonalProtocol::Messages => &[
            ("/v1/messages", MESSAGE, "text/event-stream", STREAM),
            ("/v1/messages/count_tokens", COUNT, "application/json", TOKENS),
        ],
    }
}

async fn relay(listener: TcpListener, tls: TlsAcceptor, protocol: PersonalProtocol) {
    let calls = exchanges(protocol).iter().cycle().take(match protocol {
        PersonalProtocol::Responses => 4,
        PersonalProtocol::Messages => 2,
    });
    for (index, &(path, payload, mime, response)) in calls.enumerate() {
        let mut socket = BufReader::new(tls.accept(listener.accept().await.unwrap().0).await.unwrap());
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert!(headers.len() < 16384 && socket.read_line(&mut headers).await.unwrap() > 0);
        }
        let headers = headers.to_lowercase();
        assert!(headers.starts_with(&format!("post /v1/connection-proxy{path} http/1.1\r\n")));
        assert!(headers.contains("\r\nsignature:"));
        assert!(!headers.contains("authorization:") && !headers.contains("x-api-key:"));
        assert!(!headers.contains("x-trogonai-connection-sha256"));
        assert!(!headers.contains("x-trogonai-decision-receipt"));
        if protocol == PersonalProtocol::Responses {
            assert!(!headers.contains("anthropic-"));
            assert!(headers.contains("\r\naccept: text/event-stream\r\n"));
        }
        let mut body = vec![0; payload.len()];
        socket.read_exact(&mut body).await.unwrap();
        assert_eq!(body, payload.as_bytes());
        let response = if protocol == PersonalProtocol::Responses && matches!(index, 1 | 2) {
            DECISION_STREAM
        } else {
            response
        };
        // A completed event followed by a broken transfer must never yield a receipt.
        let eof = if index == 2 { "" } else { "0\r\n\r\n" };
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nTrogon-Connection-Response: upstream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{response}\r\n{eof}",response.len()).as_bytes()).await.unwrap();
        socket.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn standalone_binary_replays_grant_signs_native_requests_and_exits_on_disconnect() {
    timeout(
        Duration::from_secs(60),
        smoke(
            env!("CARGO_BIN_EXE_trogonai-llm-gateway"),
            "serve",
            PersonalProtocol::Messages,
        ),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn standalone_binary_compatibility_command_serves_the_same_gateway() {
    timeout(
        Duration::from_secs(60),
        smoke(
            env!("CARGO_BIN_EXE_trogon-provider-gateway"),
            "serve-llm",
            PersonalProtocol::Messages,
        ),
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

#[tokio::test]
async fn standalone_binary_replays_responses_grant_and_pins_the_console_connection() {
    timeout(
        Duration::from_secs(60),
        smoke(
            env!("CARGO_BIN_EXE_trogonai-llm-gateway"),
            "serve",
            PersonalProtocol::Responses,
        ),
    )
    .await
    .unwrap();
}

fn fixture_seed(path: &Path) -> Zeroizing<[u8; 32]> {
    let mut seed = Zeroizing::new([0; 32]);
    OsRng.fill_bytes(seed.as_mut());
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    std::io::Write::write_all(&mut file, seed.as_slice()).unwrap();
    seed
}

async fn smoke(binary: &str, subcommand: &str, protocol: PersonalProtocol) {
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
    let seed_file = dir.path().join("fixture.key");
    let seed = fixture_seed(&seed_file);
    let decision_path = dir.path().join("decision.key");
    let decision = fixture_seed(&decision_path);
    let decision_setting = if protocol == PersonalProtocol::Responses {
        format!(r#"decision_seed_file = "{}""#, decision_path.display())
    } else {
        String::new()
    };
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
    let peer = tokio::spawn(relay(listener, TlsAcceptor::from(Arc::new(tls)), protocol));
    let (connection, grant) = trogon_model_access::test_gateway::test_histories(&tenant, *seed, protocol);
    let disconnect = test_gateway_history::persist(&js, connection, grant, &origin).await;
    let address = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let policy = dir.path().join("gateway.toml");
    let expires = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + 90;
    let port = address.port();
    let seed_path = seed_file.display();
    let root = cert.cert.pem();
    let (model, protocol_setting) = match protocol {
        PersonalProtocol::Messages => ("claude-sonnet-4-6", ""),
        PersonalProtocol::Responses => ("gpt-6.3-astra", r#"protocol = "responses""#),
    };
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
{decision_setting}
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
model = "{model}"
{protocol_setting}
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
    if protocol == PersonalProtocol::Responses {
        let invalid = dir.path().join("reused-key.toml");
        let config = std::fs::read_to_string(&policy).unwrap();
        std::fs::write(
            &invalid,
            config.replace(&decision_path.display().to_string(), &seed_path.to_string()),
        )
        .unwrap();
        let output = gateway_command(binary, dir.path())
            .args(["decision-info", "--settings"])
            .arg(&invalid)
            .stdout(Stdio::piped())
            .output()
            .await
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    }
    let collector = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", collector.local_addr().unwrap());
    let (telemetry, captured) = telemetry::collect(collector);
    let launch = || async {
        let mut child = gateway_command(binary, dir.path())
            .env("OTEL_EXPORTER_OTLP_ENDPOINT", &endpoint)
            .env("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", format!("{endpoint}/v1/traces"))
            .env("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT", format!("{endpoint}/v1/logs"))
            .env("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", format!("{endpoint}/v1/metrics"))
            .envs(vars.iter().map(|(name, value)| (*name, value)))
            .args([subcommand, "--settings"])
            .arg(&policy)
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
        tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
        child
    };
    let mut child = launch().await;
    let http = reqwest::Client::builder().no_proxy().timeout(DEADLINE).build().unwrap();
    let foreign_path = match protocol {
        PersonalProtocol::Messages => "/v1/responses",
        PersonalProtocol::Responses => "/v1/messages",
    };
    assert_eq!(
        http.post(format!("http://{address}{foreign_path}"))
            .bearer_auth(bearer.as_str())
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    for &(path, payload, _, expected) in exchanges(protocol) {
        let request = || {
            let client = http
                .post(format!("http://{address}{path}"))
                .header("content-type", "application/json")
                .body(payload);
            match protocol {
                PersonalProtocol::Messages => client.header("anthropic-version", "2023-06-01"),
                PersonalProtocol::Responses => client.header("accept", "text/event-stream"),
            }
        };
        assert_eq!(request().send().await.unwrap().status(), 401);
        let authed = || request().bearer_auth(bearer.as_str());
        let result = if protocol == PersonalProtocol::Responses {
            let mut hash = Sha256::new();
            for field in [
                tenant.to_string().as_str(),
                "fixture",
                "project",
                "personal",
                "2",
                model,
            ] {
                hash.update((field.len() as u32).to_be_bytes());
                hash.update(field.as_bytes());
            }
            let pin = hex::encode(hash.finalize());
            let header = "x-trogonai-connection-sha256";
            for invalid in [
                authed().header(header, "0".repeat(64)),
                authed().header(header, &pin).header(header, &pin),
                authed().body(payload.replace(model, "other-model")),
                authed()
                    .header("x-trogon-project", "project")
                    .header("x-trogon-connection", "personal")
                    .header("x-trogon-revision", "3"),
            ] {
                assert_eq!(invalid.send().await.unwrap().status(), 403);
            }
            let before = authed().header(header, &pin).send().await.unwrap();
            assert_eq!(before.status(), 200);
            assert_eq!(before.bytes().await.unwrap().as_ref(), expected.as_bytes());
            let info = gateway_command(binary, dir.path())
                .args(["decision-info", "--settings"])
                .arg(&policy)
                .stdout(Stdio::piped())
                .output()
                .await
                .unwrap();
            assert!(info.status.success());
            let info: Value = serde_json::from_slice(&info.stdout).unwrap();
            let key = SigningKey::from_bytes(&decision).verifying_key();
            assert_eq!(info["publicKey"], URL_SAFE_NO_PAD.encode(key.as_bytes()));
            assert_eq!(info["connectionSha256"], pin);
            let witnessed = |id: uuid::Uuid| {
                authed()
                    .header(header, &pin)
                    .header("idempotency-key", id.to_string())
                    .header("x-trogonai-decision-receipt", "v1")
            };
            let id = uuid::Uuid::new_v4();
            let signed = witnessed(id).send().await.unwrap();
            assert_eq!(signed.status(), 200);
            assert_eq!(signed.headers()["cache-control"], "no-store");
            let evidence: Value = serde_json::from_slice(&signed.bytes().await.unwrap()).unwrap();
            assert_eq!(evidence["bundle"]["request"], payload);
            assert_eq!(evidence["bundle"]["output"], "approve");
            let statement = evidence["receipt"]["statement"].as_str().unwrap();
            let signature = URL_SAFE_NO_PAD
                .decode(evidence["receipt"]["signature"].as_str().unwrap())
                .unwrap();
            key.verify_strict(statement.as_bytes(), &Signature::from_slice(&signature).unwrap())
                .unwrap();
            let claims: Value = serde_json::from_str(statement).unwrap();
            assert_eq!(claims["type"], "trogonai.decision.gateway.v1");
            assert_eq!(claims["tenant"], tenant.to_string());
            assert_eq!(claims["person"], "fixture");
            assert_eq!(claims["requestId"], id.to_string());
            assert_eq!(claims["connectionSha256"], pin);
            assert_eq!(claims["model"], model);
            assert_eq!(claims["responseModel"], model);
            assert_eq!(claims["responseId"], "resp_fixture");
            assert_eq!(claims["requestSha256"], hex::encode(Sha256::digest(payload)));
            assert_eq!(claims["outputSha256"], hex::encode(Sha256::digest("approve")));
            let interrupted = witnessed(uuid::Uuid::new_v4()).send().await.unwrap();
            assert_eq!(interrupted.status(), 502);
            assert!(interrupted.bytes().await.unwrap().is_empty());
            assert!(
                Command::new("/bin/kill")
                    .args(["-TERM", &child.id().unwrap().to_string()])
                    .status()
                    .await
                    .unwrap()
                    .success()
            );
            let status = timeout(DEADLINE, child.wait()).await.unwrap().unwrap();
            assert!(status.success(), "{status}");
            child = launch().await;
            authed().header(header, pin).send().await.unwrap()
        } else {
            authed().send().await.unwrap()
        };
        assert_eq!(result.status(), 200);
        assert_eq!(result.bytes().await.unwrap().as_ref(), expected.as_bytes());
    }
    peer.await.unwrap();
    disconnect(&js).await;
    assert!(!timeout(DEADLINE, child.wait()).await.unwrap().unwrap().success());
    assert!(TcpStream::connect(address).await.is_err());
    telemetry.abort();
    if protocol == PersonalProtocol::Responses {
        captured.assert_responses();
    }
}
