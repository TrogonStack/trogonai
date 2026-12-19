#![cfg(feature = "scheduler-target")]

use std::{
    net::{Ipv4Addr, TcpListener},
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use prost::Message;
use reqwest::{Client, StatusCode, header};
use serde_json::{Value, json};
use tokio::process::{Child, Command};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_verification::{
    Journal, Principal, Service,
    jetstream::JetStreamJournal,
    wire::{Command as Request, CommandReply, command_reply},
};

struct Dashboard {
    process: Child,
    http: Client,
    url: String,
}

impl Dashboard {
    async fn start(
        server: &JetStreamTestServer,
        store: &JetStreamJournal,
        archive: &Path,
        operate: bool,
    ) -> Result<Self> {
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port();
        let url = format!("http://127.0.0.1:{port}");
        let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-verification"));
        command
            .kill_on_drop(true)
            .env_clear()
            .env("NATS_URL", server.address())
            .env("NATS_TLS_DISABLED", "true")
            .args([
                "--project",
                "demo",
                "--incarnation",
                &store.incarnation(),
                "dashboard",
                "--port",
                &port.to_string(),
                "--report-archive",
            ])
            .arg(archive)
            .arg("--report-receipt")
            .arg(archive);
        if operate {
            command.args([
                "operate",
                "--reviewer",
                "observer",
                "--root",
                ".",
                "--release-dir",
                "missing",
                "--design",
                "missing",
                "--checkout",
                "missing",
                "--products",
                "missing",
            ]);
        }
        let mut process = command.spawn()?;
        let http = Client::builder().no_proxy().timeout(Duration::from_secs(5)).build()?;
        tokio::time::timeout(Duration::from_secs(12), async {
            loop {
                ensure!(process.try_wait()?.is_none(), "dashboard exited");
                if let Ok(response) = http.get(&url).send().await {
                    ensure!(response.status() == StatusCode::OK, "dashboard unavailable");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            Ok::<(), anyhow::Error>(())
        })
        .await??;
        Ok(Self { process, http, url })
    }
    async fn snapshot(&self) -> Result<Value> {
        Ok(self
            .http
            .get(format!("{}/api/project", self.url))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
    fn action(&self, input: Value) -> reqwest::RequestBuilder {
        self.http
            .post(format!("{}/api/action", self.url))
            .header("x-verification-action", "review")
            .json(&input)
    }
}

#[tokio::test]
async fn dashboard_accepts_only_signed_workflow_inputs() -> Result<()> {
    let help = Command::new(env!("CARGO_BIN_EXE_trogon-verification"))
        .env_clear()
        .args(["--project", "demo", "dashboard", "operate", "--help"])
        .output()
        .await?;
    assert!(help.status.success());
    let help = String::from_utf8(help.stdout)?;
    for option in ["--release-dir", "--checkout", "--products", "--reviewer"] {
        assert!(help.contains(option), "missing {option}");
    }
    for option in ["--rehearsal", "--incident", "--approve", "--source", "--component"] {
        assert!(!help.contains(option), "unexpected {option}");
    }
    Ok(())
}

#[tokio::test]
async fn dashboard_refuses_fixture_journals_even_for_observation() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let store = JetStreamJournal::open(server.client().await, 1).await?;
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port();
    let output = tokio::time::timeout(
        Duration::from_secs(12),
        Command::new(env!("CARGO_BIN_EXE_trogon-verification"))
            .kill_on_drop(true)
            .env_clear()
            .env("NATS_URL", server.address())
            .env("NATS_TLS_DISABLED", "true")
            .args([
                "--project",
                "rehearsal-demo",
                "--incarnation",
                &store.incarnation(),
                "dashboard",
                "--port",
                &port.to_string(),
            ])
            .output(),
    )
    .await??;
    assert!(!output.status.success());
    assert!(String::from_utf8(output.stderr)?.contains("fixture projects cannot be opened"));
    Ok(())
}

#[tokio::test]
async fn dashboard_observes_new_decisions_and_exposes_only_public_report_fields() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let store = JetStreamJournal::open(server.client().await, 1).await?;
    let root = tempfile::tempdir()?;
    let archive = root.path().join("report.json");
    std::fs::write(
        &archive,
        serde_json::to_vec(&json!({
            "report_incarnation":"different-account","schedule_id":"demo-report","occurrence_sequence":4,
            "comparison":{"schedule_id":"demo-report","position":1,"generation":1,
                "artifact":"a".repeat(64),"deployment":"b".repeat(64),
                "command_digest":"c".repeat(64),"event_digest":"d".repeat(64)},
            "view":{"state":"completed","due_at":"2026-01-01","spec":{"provider":"kubernetes"},
                "result_ref":"private-result","cleanup_receipt":"private-cleanup","diagnostic":"private-error"}
        }))?,
    )?;
    let mut app = Dashboard::start(&server, &store, &archive, false).await?;
    let first = app.snapshot().await?;
    assert_eq!(first["position"], 0);
    assert_eq!(first["incarnation"], store.incarnation());
    assert_eq!(first["mode"], "observe");
    assert_eq!(first["reports"][0]["archived"], true);
    assert!(first["reports"][0]["comparison"].is_null());
    assert_eq!(first["reports"][0]["cleaned"], true);
    assert_eq!(first["missing_reports"], 1);
    assert!(!first.to_string().contains("private-"));
    let service = Service::new(store.clone());
    let cmd: Request = serde_json::from_str(include_str!(
        "../../../../../projects/verification-platform/examples/register.json"
    ))?;
    let owner = Principal {
        actor: "operator",
        role: "owner",
        project: "demo",
    };
    service.submit(owner, &cmd).await?;
    let state = app.snapshot().await?;
    assert_eq!(state["position"], 1);
    assert_eq!(state["events"][0]["actor"], "operator");
    assert_eq!(state["receipts"][0]["event"], "ProjectRegistered");
    assert_eq!(state["events"].as_array().context("events")?.len(), 1);
    for path in ["/", "/app.js", "/style.css", "/mark.png", "/api/project"] {
        let res = app.http.get(format!("{}{path}", app.url)).send().await?;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
        assert!(
            res.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()?
                .contains("frame-ancestors 'none'")
        );
        assert!(!res.bytes().await?.is_empty());
    }
    let request = json!({
        "intent":"resume","stage":"","position":1,
        "project":first["project"],"incarnation":first["incarnation"]
    });
    assert_eq!(
        app.action(request.clone())
            .header(header::ORIGIN, &app.url)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    let route = json!({
        "project":"demo", "incarnation":store.incarnation(), "position":1,
        "artifact":"a".repeat(64), "deployment":"b".repeat(64), "generation":1, "expires_at":1
    });
    let pin_route = |app: &Dashboard| {
        app.http
            .post(format!("{}/api/scheduler/route", app.url))
            .header(header::ORIGIN, &app.url)
            .header("x-verification-action", "review")
            .json(&route)
    };
    assert_eq!(pin_route(&app).send().await?.status(), StatusCode::CONFLICT);
    app.process.kill().await?;
    let mut operator = Dashboard::start(&server, &store, &archive, true).await?;
    let state = operator.snapshot().await?;
    assert_eq!(state["mode"], "operator");
    assert_eq!(state["product_mode"], "Atlas · Board · local Harness · signed reviews");
    assert_eq!(
        operator
            .http
            .post(format!("{}/api/rehearsal/decide", operator.url))
            .header(header::ORIGIN, &operator.url)
            .header("x-verification-action", "review")
            .json(&json!({}))
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(pin_route(&operator).send().await?.status(), StatusCode::CONFLICT);
    assert_eq!(
        operator
            .http
            .get(format!("{}/api/scheduler/route", operator.url))
            .send()
            .await?
            .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        operator
            .http
            .post(format!("{}/api/scheduler/route", operator.url))
            .json(&route)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    let foreign = operator
        .http
        .get(&operator.url)
        .header(header::HOST, "example.invalid")
        .send()
        .await?;
    assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
    for origin in ["null", "http://example.invalid", "http://127.0.0.1:1"] {
        assert_eq!(
            operator
                .action(request.clone())
                .header(header::ORIGIN, origin)
                .send()
                .await?
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    let missing_header = operator
        .http
        .post(format!("{}/api/action", operator.url))
        .header(header::ORIGIN, &operator.url)
        .json(&request)
        .send()
        .await?;
    assert_eq!(missing_header.status(), StatusCode::FORBIDDEN);
    for (mut input, expected) in [
        (
            json!({"intent":"resume","stage":"","position":1,"incarnation":"other"}),
            StatusCode::CONFLICT,
        ),
        (
            json!({"intent":"resume","stage":"","position":1,"project":"other"}),
            StatusCode::CONFLICT,
        ),
        (json!({"intent":"resume","stage":"","position":0}), StatusCode::CONFLICT),
        (
            json!({"intent":"resume","stage":"old","position":1}),
            StatusCode::CONFLICT,
        ),
        (
            json!({"intent":"approve","stage":"","position":1}),
            StatusCode::FORBIDDEN,
        ),
        (
            json!({"intent":"incident","stage":"","position":1}),
            StatusCode::FORBIDDEN,
        ),
        (
            json!({"intent":"resume","stage":"","position":1,"reviewer":"other"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        for field in ["project", "incarnation"] {
            if input[field].is_null() {
                input[field] = first[field].clone();
            }
        }
        let result = operator
            .action(input)
            .header(header::ORIGIN, &operator.url)
            .send()
            .await?;
        assert_eq!(result.status(), expected);
    }
    assert_eq!(service.load("demo").await?.position, 1);
    operator.process.kill().await?;
    Ok(())
}

#[tokio::test]
async fn review_writer_rejects_unsigned_broker_requests() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let store = JetStreamJournal::open(client.clone(), 1).await?;
    let root = tempfile::tempdir()?;
    let file = root.path().join("review.pub");
    let key = ssh_key::private::Ed25519Keypair::from_seed(&[5; 32]);
    let public = ssh_key::PublicKey::new(key.public.into(), "");
    std::fs::write(&file, public.to_openssh()?)?;
    let mut writer = Command::new(env!("CARGO_BIN_EXE_trogon-verification"))
        .kill_on_drop(true)
        .env_clear()
        .env("NATS_URL", server.address())
        .env("NATS_TLS_DISABLED", "true")
        .args([
            "--project",
            "demo",
            "--incarnation",
            &store.incarnation(),
            "serve-review",
            "design",
            "independent",
            "design-reviewer",
        ])
        .arg(file)
        .spawn()?;
    let reply = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            ensure!(
                writer.try_wait()?.is_none(),
                "review writer exited before serving its grant"
            );
            if let Ok(response) = client
                .request("trogonai.verification.v1.command.demo.design", "{}".into())
                .await
            {
                break Ok::<_, anyhow::Error>(CommandReply::decode(response.payload)?);
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await??;
    assert!(matches!(reply.result, Some(command_reply::Result::Error(_))));
    assert!(store.read("demo").await?.is_empty());
    writer.kill().await?;
    Ok(())
}
