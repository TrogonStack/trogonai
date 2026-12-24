use anyhow::{Context as _, Result, bail, ensure};
use serde_json::Value;
use std::{process::Command as Process, time::Duration};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_verification::{
    Principal, Service, edge,
    jetstream::JetStreamJournal,
    wire::{Command, WithdrawEvidence, command::Action},
};

const REGISTER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../projects/verification-platform/examples/register.json"
);

fn cli(server: &JetStreamTestServer, args: &[&str]) -> Process {
    let mut command = Process::new(env!("CARGO_BIN_EXE_trogon-verification"));
    command
        .env_clear()
        .env("NATS_URL", server.address())
        .env("NATS_TLS_DISABLED", "true")
        .args(["--project", "demo"])
        .args(args);
    command
}

async fn run(mut command: Process) -> Result<Value> {
    let output = tokio::task::spawn_blocking(move || command.output()).await??;
    ensure!(
        output.status.success(),
        "verification CLI exited with {}",
        output.status
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[tokio::test]
async fn operator_reopens_the_journal_and_rejects_a_wrong_incarnation() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let init = run(cli(&server, &["init"])).await?;
    let pin = init["incarnation"].as_str().context("missing incarnation")?;
    let file = run(cli(&server, &["--incarnation", pin, "stage", REGISTER])).await?;
    assert_eq!(file["length"], std::fs::metadata(REGISTER)?.len());
    assert!(run(cli(&server, &["--incarnation", "other", "inspect"])).await.is_err());
    let state = run(cli(&server, &["--incarnation", pin, "inspect"])).await?;
    assert_eq!(state["position"], 0);
    assert_eq!(
        run(cli(&server, &["--incarnation", pin, "process"])).await?,
        serde_json::json!([])
    );
    Ok(())
}

#[tokio::test]
async fn grants_bind_principals_outside_the_command_payload() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let service = Service::new(JetStreamJournal::open(server.client().await, 1).await?);
    let cmd: Command = serde_json::from_slice(&std::fs::read(REGISTER)?)?;
    assert!(serde_json::from_str::<Command>(r#"{"actor":"intruder","role":"owner"}"#).is_err());
    let principal = Principal {
        project: "demo",
        role: "owner",
        actor: "maintainer",
    };
    let writer = server.client().await;
    let reader = server.client().await;
    let verifier = Principal {
        role: "verifier",
        actor: "checker",
        ..principal
    };
    let run = async {
        let first = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(receipt) = edge::request(&client, "manage", &cmd).await {
                    break receipt;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await?;
        assert_eq!(first.event, "ProjectRegistered");
        let retry = run(cli(&server, &["submit", "manage", REGISTER])).await?;
        assert_eq!(serde_json::to_value(&first)?, retry);
        assert!(edge::request(&client, "manage.*", &cmd).await.is_err());
        let mut withdraw = cmd.clone();
        withdraw.id = "withdraw".into();
        withdraw.expected_version = 1;
        withdraw.action = Some(Action::WithdrawEvidence(WithdrawEvidence {
            target: "e".into(),
            reason: "obsolete".into(),
        }));
        assert!(edge::request(&client, "verify", &withdraw).await.is_err());
        assert_eq!(service.load("demo").await?.position, 1);
        let second = edge::request(&client, "manage", &withdraw).await?;
        assert_eq!(second.event, "EvidenceWithdrawn");
        Ok(())
    };
    tokio::select! {
        _ = edge::serve(&writer,&service,principal,"manage")=>bail!("writer stopped"),
        _ = edge::serve(&reader,&service,verifier,"verify")=>bail!("verifier stopped"),
        result = run=>result,
    }
}
