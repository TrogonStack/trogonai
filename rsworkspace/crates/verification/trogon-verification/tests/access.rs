use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::StreamExt;
use trogon_nats::{
    NatsAuth, NatsConfig, NatsTls, NatsToken, connect_once,
    test_support::{RestartableTestServer, TlsJetStreamCluster},
};
use trogon_verification::{Journal, jetstream::JetStreamJournal};

async fn connect(config: &NatsConfig) -> Result<async_nats::Client> {
    Ok(connect_once(config, config.auth.clone(), Duration::from_secs(5)).await?)
}

#[tokio::test]
async fn restart_preserves_the_guard_journal_and_project_evidence() -> Result<()> {
    let server = RestartableTestServer::start_with_jetstream().await;
    let config = NatsConfig::new(vec![server.address().into()], NatsAuth::None).with_tls(NatsTls::Disabled);
    let before = JetStreamJournal::open(connect(&config).await?, 1).await?;
    let evidence = before.stage("demo", b"design").await?;
    let position = before.append("demo", "claim", "design", 0, vec![1]).await?;
    let pin = before.incarnation();
    drop(before);
    server.stop().await;
    server.restart().await;
    let after = JetStreamJournal::resume(connect(&config).await?, 1, &pin).await?;
    assert_eq!(after.retrieve("demo", &evidence).await?, b"design");
    assert_eq!(after.project_head("demo").await?, position);
    assert_eq!(after.project_head("elsewhere").await?, 0);
    assert!(after.append("demo", "task", "check", 0, vec![2]).await.is_err());
    assert!(after.append("demo", "task", "check", position, vec![2]).await? > position);
    assert_eq!(after.read("demo").await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn broker_restricts_independent_certificates_to_exact_project_and_grant() -> Result<()> {
    let grants = [
        "reviewer",
        "design-reviewer",
        "code-reviewer",
        "release-owner",
        "verifier",
    ];
    let mut users = vec![(
        NatsToken::new("listener")?,
        serde_json::json!({
            "publish":["_INBOX.>"],"subscribe":["trogonai.verification.v1.>"]
        }),
    )];
    for grant in grants {
        let subject = format!("trogonai.verification.v1.command.demo.{grant}");
        users.push((
            NatsToken::new(grant)?,
            serde_json::json!({
                "publish":[subject],"subscribe":["_INBOX.>"]
            }),
        ));
    }
    let cluster = TlsJetStreamCluster::start(&users).await;
    let manager = connect(&cluster.config(&users[0].0).context("listener")?).await?;
    let mut commands = manager.subscribe("trogonai.verification.v1.>").await?;
    manager.flush().await?;
    for (idx, grant) in grants.iter().enumerate() {
        let config = cluster.config(&users[idx + 1].0).context("grant")?;
        let reviewer = connect(&config).await?;
        let permitted = format!("trogonai.verification.v1.command.demo.{grant}");
        let other = grants[(idx + 1) % grants.len()];
        for forbidden in [
            format!("trogonai.verification.v1.command.demo.{other}"),
            format!("trogonai.verification.v1.command.other.{grant}"),
            "trogonai.verification.v1.journal.demo.claim.design".into(),
        ] {
            reviewer.publish(forbidden, "forbidden".into()).await?;
        }
        reviewer.publish(permitted.clone(), "permitted".into()).await?;
        reviewer.flush().await?;
        let accepted = tokio::time::timeout(Duration::from_secs(5), commands.next())
            .await?
            .context("subscriber closed")?;
        assert_eq!(accepted.subject.as_str(), permitted);
        assert_eq!(accepted.payload.as_ref(), b"permitted");
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(300), commands.next())
            .await
            .is_err()
    );
    Ok(())
}
