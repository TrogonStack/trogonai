use super::Engine;
use anyhow::{Result, ensure};
use async_nats::jetstream::consumer::pull;
use hmac::{Hmac, KeyInit, Mac};
use rand_core::{OsRng, RngCore};
use sha2::Sha256;
use std::{fs, net::TcpListener, process::Stdio, time::Duration};
use tokio::{process::Command, time::timeout};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_workflows::stream;

/// Exercise the gateway binary, including signature rejection, on an isolated test stream.
pub(super) async fn deliver(binary: &str, engine: &Engine, body: &[u8]) -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let config = engine.catalog.home.join("gateway.toml");
    fs::write(
        &config,
        "[sources.github.integrations.fixture.webhook]\nwebhook_secret = { env = \"FIXTURE_SIGNING_KEY\" }\n",
    )?;
    let mut random = [0; 32];
    OsRng.fill_bytes(&mut random);
    let key = hex::encode(random);
    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let mut gateway = Command::new(binary)
        .env_clear()
        .env("NATS_URL", server.address())
        // The isolated JetStreamTestServer fixture uses a plaintext listener.
        .env("NATS_TLS_DISABLED", "true")
        .env("TROGON_GATEWAY_PORT", port.to_string())
        .env("FIXTURE_SIGNING_KEY", &key)
        .args(["serve", "--config"])
        .arg(config)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let base = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()?;
    timeout(Duration::from_secs(20), async {
        loop {
            ensure!(gateway.try_wait()?.is_none(), "fixture gateway stopped");
            if http
                .get(format!("{base}/-/readiness"))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await??;

    let subject = "github-fixture.pull_request";
    let stream = js.get_stream("GITHUB_FIXTURE").await?;
    let mut consumer = stream
        .create_consumer(pull::Config {
            durable_name: Some("reviews".into()),
            filter_subject: subject.into(),
            ..Default::default()
        })
        .await?;
    let post = |signed: &[u8]| {
        let mut signature = Hmac::<Sha256>::new_from_slice(key.as_bytes()).unwrap();
        signature.update(signed);
        http.post(format!("{base}/sources/github/fixture/webhook"))
            .header("X-GitHub-Event", "pull_request")
            .header("X-GitHub-Delivery", "fork")
            .header(
                "X-Hub-Signature-256",
                format!("sha256={}", hex::encode(signature.finalize().into_bytes())),
            )
            .header("Content-Type", "application/json")
            .body(body.to_vec())
            .send()
    };
    ensure!(
        post(b"changed").await?.status().is_client_error(),
        "accepted a mismatched signature"
    );
    ensure!(post(body).await?.status().is_success(), "rejected the signed fixture");
    gateway.kill().await?;
    timeout(
        Duration::from_secs(15),
        stream::consume(
            &js,
            stream::Subscription {
                stream: "GITHUB_FIXTURE",
                consumer: "reviews",
                subject,
                claim_bucket: None,
            },
            engine.connector.as_ref(),
            |event| engine.deliver(event),
            true,
        ),
    )
    .await??;
    let info = consumer.info().await?;
    assert_eq!(info.num_ack_pending, 0);
    assert_eq!(info.num_pending, 0);
    Ok(())
}
