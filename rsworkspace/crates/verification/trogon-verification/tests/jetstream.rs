use std::time::Duration;

use anyhow::{Context, Result};
use async_nats::jetstream::{
    message::PublishMessage,
    stream::{Config, StorageType},
};
use trogon_nats::{
    NatsToken, connect_once,
    test_support::{JetStreamTestServer, TlsJetStreamCluster},
};
use trogon_verification::{AppendError, Journal, Stored, jetstream::JetStreamJournal};

const STREAM: &str = "VERIFICATION_JOURNAL";

#[tokio::test]
async fn a_project_withdrawal_fences_another_subject_and_replay_skips_other_projects() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let journal = JetStreamJournal::open(server.client().await, 1).await?;
    assert!(journal.read("demo").await?.is_empty());
    assert!(journal.read("demo.*").await.is_err());
    assert!(matches!(
        journal.append("demo", "release", "r.1", 0, vec![1]).await,
        Err(AppendError::Unavailable(_))
    ));
    let build = journal.append("demo", "release", "r1", 0, vec![1]).await?;
    let other = journal.append("other", "project", "scope", 0, vec![2]).await?;
    let withdrawal = journal.append("demo", "project", "scope", build, vec![3]).await?;
    assert!(build < other && other < withdrawal);
    assert!(matches!(
        journal.append("demo", "release", "r1", build, vec![4]).await,
        Err(AppendError::Conflict)
    ));
    let resumed = JetStreamJournal::resume(server.client().await, 1, &journal.incarnation()).await?;
    assert_eq!(
        resumed.read("demo").await?,
        vec![
            Stored {
                kind: "release".into(),
                key: "r1".into(),
                sequence: build,
                bytes: vec![1]
            },
            Stored {
                kind: "project".into(),
                key: "scope".into(),
                sequence: withdrawal,
                bytes: vec![3]
            },
        ]
    );
    assert_eq!(resumed.read("other").await?.len(), 1);

    let js = server.jetstream().await;
    let weak = PublishMessage::build()
        .expected_stream(STREAM)
        .expected_last_subject_sequence(build)
        .payload(vec![4].into());
    let accepted = js
        .send_publish("trogonai.verification.v1.journal.demo.release.r1", weak)
        .await?
        .await?;
    assert!(accepted.sequence > withdrawal);
    assert!(resumed.read("demo").await.is_err());
    Ok(())
}

#[tokio::test]
async fn journal_rejects_direct_reads_on_open_resume_and_live_replay() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let journal = JetStreamJournal::open(server.client().await, 1).await?;
    let incarnation = journal.incarnation();
    let head = journal.append("demo", "claim", "design", 0, vec![1]).await?;
    let prefix = journal.read("demo").await?;
    let js = server.jetstream().await;
    let mut config = js.get_stream(STREAM).await?.cached_info().config.clone();
    assert!(!config.allow_direct && !config.mirror_direct);
    config.allow_direct = true;
    assert!(js.update_stream(&config).await?.config.allow_direct);

    assert!(journal.read("demo").await.is_err());
    assert!(journal.project_head("demo").await.is_err());
    assert!(matches!(
        journal.append("demo", "claim", "design", head, vec![2]).await,
        Err(AppendError::Unavailable(_))
    ));
    assert!(JetStreamJournal::open(server.client().await, 1).await.is_err());
    assert!(
        JetStreamJournal::resume(server.client().await, 1, &incarnation)
            .await
            .is_err()
    );

    config.allow_direct = false;
    js.update_stream(config).await?;
    assert_eq!(journal.read("demo").await?, prefix);
    Ok(())
}

#[tokio::test]
async fn evidence_rejects_direct_reads_and_survives_in_place_repair() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let journal = JetStreamJournal::open(server.client().await, 1).await?;
    let incarnation = journal.incarnation();
    let js = server.jetstream().await;
    let stream = js.get_stream("OBJ_VERIFICATION_EVIDENCE").await?;
    let mut config = stream.cached_info().config.clone();
    assert!(!config.allow_direct && !config.mirror_direct);
    let evidence = journal.stage("demo", b"model").await?;
    assert_eq!(journal.retrieve("demo", &evidence).await?, b"model");
    drop(journal);

    config.allow_direct = true;
    assert!(js.update_stream(&config).await?.config.allow_direct);
    let error = JetStreamJournal::resume(server.client().await, 1, &incarnation)
        .await
        .err()
        .context("accepted direct evidence reads")?;
    assert!(error.to_string().contains("OBJ_VERIFICATION_EVIDENCE"), "{error}");

    config.allow_direct = false;
    js.update_stream(config).await?;
    let resumed = JetStreamJournal::resume(server.client().await, 1, &incarnation).await?;
    assert_eq!(resumed.incarnation(), incarnation);
    assert_eq!(resumed.retrieve("demo", &evidence).await?, b"model");
    Ok(())
}

#[tokio::test]
async fn legacy_probe_requires_operator_migration_without_replacing_project_storage() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let journal = JetStreamJournal::open(server.client().await, 1).await?;
    let incarnation = journal.incarnation();
    let position = journal.append("demo", "claim", "design", 0, vec![1]).await?;
    let evidence = journal.stage("demo", b"model").await?;
    drop(journal);

    let js = server.jetstream().await;
    let name = "VERIFICATION_GUARD";
    let config = js.get_stream(name).await?.cached_info().config.clone();
    js.delete_stream(name).await?;
    js.create_stream(Config {
        storage: StorageType::Memory,
        ..config.clone()
    })
    .await?;
    let error = JetStreamJournal::resume(server.client().await, 1, &incarnation)
        .await
        .err()
        .context("accepted a memory-backed probe")?;
    assert!(
        error.to_string().contains("VERIFICATION_GUARD requires file storage"),
        "{error}"
    );
    assert_eq!(
        js.get_stream(name).await?.cached_info().config.storage,
        StorageType::Memory
    );

    js.delete_stream(name).await?;
    js.create_stream(config).await?;
    let resumed = JetStreamJournal::resume(server.client().await, 1, &incarnation).await?;
    assert_eq!(resumed.project_head("demo").await?, position);
    assert_eq!(resumed.retrieve("demo", &evidence).await?, b"model");
    Ok(())
}

#[tokio::test]
async fn missing_or_replaced_storage_cannot_be_mistaken_for_an_empty_project() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let journal = JetStreamJournal::open(server.client().await, 1).await?;
    journal.append("demo", "project", "scope", 0, vec![1]).await?;
    let original = journal.incarnation();
    let js = server.jetstream().await;
    let stream = js.get_stream(STREAM).await?;
    assert!(stream.delete_message(1).await.is_err());
    js.delete_stream(STREAM).await?;
    assert!(
        JetStreamJournal::resume(server.client().await, 1, &original)
            .await
            .is_err()
    );
    assert!(js.get_stream(STREAM).await.is_err());
    js.create_stream(stream.cached_info().config.clone()).await?;
    assert!(
        JetStreamJournal::resume(server.client().await, 1, &original)
            .await
            .is_err()
    );
    assert!(journal.read("demo").await.is_err());
    assert!(matches!(
        journal.append("demo", "project", "scope", 0, vec![2]).await,
        Err(AppendError::Unavailable(_))
    ));
    js.delete_stream(STREAM).await?;
    js.create_stream(Config {
        name: STREAM.into(),
        subjects: vec!["trogonai.verification.v1.journal.*.*.*".into()],
        max_age: Duration::from_secs(60),
        ..Config::default()
    })
    .await?;
    assert!(JetStreamJournal::open(server.client().await, 1).await.is_err());
    Ok(())
}

#[tokio::test]
async fn evidence_is_bound_to_project_generation_length_and_content() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let journal = JetStreamJournal::open(server.client().await, 1).await?;
    let bytes = vec![7; 300_000];
    let reference = journal.stage("demo", &bytes).await?;
    let second = journal.stage("demo", &bytes).await?;
    assert_ne!(reference.generation, second.generation);
    assert_eq!(reference.digest, second.digest);
    assert_eq!(journal.retrieve("demo", &reference).await?, bytes);
    assert!(journal.retrieve("other", &reference).await.is_err());
    let mut bad = reference.clone();
    bad.length += 1;
    assert!(journal.retrieve("demo", &bad).await.is_err());
    let mut bad = reference.clone();
    bad.digest = "0".repeat(64);
    assert!(journal.retrieve("demo", &bad).await.is_err());
    let bucket = server
        .jetstream()
        .await
        .get_object_store("VERIFICATION_EVIDENCE")
        .await?;
    let name = format!("demo.{}", reference.generation);
    let replacement = vec![8; bytes.len()];
    bucket.put(name.as_str(), &mut replacement.as_slice()).await?;
    assert!(journal.retrieve("demo", &reference).await.is_err());
    Ok(())
}

#[tokio::test]
async fn full_journal_refuses_new_work_without_eviction() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let journal = JetStreamJournal::open(server.client().await, 1).await?;
    let js = server.jetstream().await;
    let mut config = js.get_stream(STREAM).await?.cached_info().config.clone();
    config.max_messages = 1;
    js.update_stream(config).await?;
    let first = journal.append("demo", "project", "scope", 0, vec![1]).await?;
    let result = journal.append("demo", "release", "r1", first, vec![2]).await;
    assert!(matches!(
        result,
        Err(AppendError::Unavailable(_) | AppendError::Unknown(_))
    ));
    let retained = journal.read("demo").await?;
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0].sequence, first);
    assert_eq!(retained[0].bytes, vec![1]);
    Ok(())
}

async fn connect_node(cluster: &TlsJetStreamCluster, node: usize) -> Result<async_nats::Client> {
    let mut config = cluster
        .config(&NatsToken::new("journal")?)
        .context("journal identity")?;
    config.servers = vec![config.servers[node].clone()];
    Ok(connect_once(&config, config.auth.clone(), Duration::from_secs(5)).await?)
}

#[tokio::test]
async fn independent_nodes_have_only_one_winner_at_a_shared_project_head() -> Result<()> {
    let cluster = TlsJetStreamCluster::start(&[(
        NatsToken::new("journal")?,
        serde_json::json!({
            "publish": [
                "$JS.API.>", "trogonai.verification.v1.probe.*.*.*", "trogonai.verification.v1.journal.demo.*.*",
                "$O.VERIFICATION_EVIDENCE.C.*", "$O.VERIFICATION_EVIDENCE.M.*"
            ],
            "subscribe": ["_INBOX.>"]
        }),
    )])
    .await;
    let first = JetStreamJournal::open(connect_node(&cluster, 0).await?, 3)
        .await
        .context("bootstrap first")?;
    let second = JetStreamJournal::resume(connect_node(&cluster, 1).await?, 3, &first.incarnation())
        .await
        .context("resume second")?;
    let evidence = first.stage("demo", b"replicated evidence").await?;
    assert_eq!(second.retrieve("demo", &evidence).await?, b"replicated evidence");
    let mut head = 0;
    for round in 1..=8 {
        let pair = tokio::join!(
            first.append("demo", "claim", "c1", head, vec![round]),
            second.append("demo", "finding", "f1", head, vec![round]),
        );
        head = match pair {
            (Ok(seq), Err(AppendError::Conflict)) | (Err(AppendError::Conflict), Ok(seq)) => seq,
            unexpected => anyhow::bail!("expected one guarded winner, got {unexpected:?}"),
        };
    }
    let third = connect_node(&cluster, 2).await?;
    let js = async_nats::jetstream::new(third.clone());
    let stream = js.get_stream(STREAM).await?;
    let leader = stream
        .cached_info()
        .cluster
        .as_ref()
        .and_then(|c| c.leader.as_deref())
        .context("original leader")?;
    let response: serde_json::Value = js.request(format!("STREAM.LEADER.STEPDOWN.{STREAM}"), &()).await?;
    assert_eq!(response["success"], true);
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(info) = stream.get_info().await
                && info
                    .cluster
                    .is_some_and(|c| c.leader.as_deref().is_some_and(|next| next != leader))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .context("replacement leader")?;
    let reader = JetStreamJournal::resume(third, 3, &first.incarnation())
        .await
        .context("resume reader")?;
    let prefix = reader.read("demo").await?;
    assert_eq!(prefix.len(), 8);
    assert_eq!(prefix.last().map(|r| r.sequence), Some(head));
    assert_eq!(prefix, first.read("demo").await?);
    assert!(matches!(
        reader.append("demo", "release", "r1", head - 1, vec![9]).await,
        Err(AppendError::Conflict)
    ));
    assert!(reader.append("demo", "release", "r1", head, vec![10]).await? > head);
    Ok(())
}
