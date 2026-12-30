use async_nats::jetstream::kv;
use serde_json::{Value, json};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_service::TeamServiceError;

use super::{TEAM_DIRECTORY, TeamDirectory, directory_key};
use crate::constants::VALUE_LIMIT;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    _broker: JetStreamTestServer,
    directory: TeamDirectory,
    bucket: kv::Store,
}

async fn open_directory() -> Result<Fixture, Box<dyn std::error::Error>> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_DIRECTORY.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let directory = TeamDirectory::open(&js).await?;
    Ok(Fixture {
        _broker: broker,
        directory,
        bucket,
    })
}

#[tokio::test]
async fn register_writes_the_trusted_collaboration_mapping() -> TestResult {
    let fixture = open_directory().await?;
    let revision = fixture
        .directory
        .register("demo", "shop", "checkout", "checkout-team")
        .await?;
    assert!(revision > 0);
    let entry = fixture
        .bucket
        .entry(directory_key("demo", "shop", "checkout"))
        .await?
        .ok_or("missing mapping")?;
    assert_eq!(entry.revision, revision);
    let record: Value = serde_json::from_slice(&entry.value)?;
    assert_eq!(
        record,
        json!({
            "version": 1,
            "tenant_id": "demo",
            "project_id": "shop",
            "collaboration_ref": "checkout",
            "team_id": "checkout-team",
        })
    );
    assert_eq!(
        fixture
            .directory
            .register("demo", "shop", "checkout", "checkout-team")
            .await?,
        revision
    );
    assert_eq!(
        fixture.directory.resolve("demo", "shop", "checkout").await?,
        ("checkout-team".into(), revision)
    );
    Ok(())
}

#[tokio::test]
async fn register_denies_overwriting_a_different_team_for_the_same_reference() -> TestResult {
    let fixture = open_directory().await?;
    fixture
        .directory
        .register("demo", "shop", "checkout", "checkout-team")
        .await?;
    assert_eq!(
        fixture
            .directory
            .register("demo", "shop", "checkout", "other-team")
            .await,
        Err(TeamServiceError::Denied)
    );
    assert_eq!(
        fixture.directory.resolve("demo", "shop", "checkout").await?,
        (
            "checkout-team".into(),
            fixture
                .bucket
                .entry(directory_key("demo", "shop", "checkout"))
                .await?
                .ok_or("missing mapping")?
                .revision
        )
    );
    Ok(())
}

#[tokio::test]
async fn scopes_stay_isolated_across_tenants_projects_and_references() -> TestResult {
    let fixture = open_directory().await?;
    let checkout = fixture
        .directory
        .register("demo", "shop", "checkout", "checkout-team")
        .await?;
    let review = fixture
        .directory
        .register("demo", "shop", "review", "review-team")
        .await?;
    let other_project = fixture
        .directory
        .register("demo", "warehouse", "checkout", "warehouse-team")
        .await?;
    let other_tenant = fixture
        .directory
        .register("acme", "shop", "checkout", "acme-team")
        .await?;

    assert_ne!(
        directory_key("demo", "shop", "checkout"),
        directory_key("demo", "shop", "review")
    );
    assert_ne!(
        directory_key("demo", "shop", "checkout"),
        directory_key("demo", "warehouse", "checkout")
    );
    assert_ne!(
        directory_key("demo", "shop", "checkout"),
        directory_key("acme", "shop", "checkout")
    );
    assert_eq!(
        fixture.directory.resolve("demo", "shop", "checkout").await?,
        ("checkout-team".into(), checkout)
    );
    assert_eq!(
        fixture.directory.resolve("demo", "shop", "review").await?,
        ("review-team".into(), review)
    );
    assert_eq!(
        fixture.directory.resolve("demo", "warehouse", "checkout").await?,
        ("warehouse-team".into(), other_project)
    );
    assert_eq!(
        fixture.directory.resolve("acme", "shop", "checkout").await?,
        ("acme-team".into(), other_tenant)
    );

    fixture
        .directory
        .revoke("demo", "shop", "checkout", "checkout-team", checkout)
        .await?;
    assert_eq!(
        fixture.directory.resolve("demo", "shop", "checkout").await,
        Err(TeamServiceError::NotFound)
    );
    assert_eq!(
        fixture.directory.resolve("demo", "shop", "review").await?,
        ("review-team".into(), review)
    );
    Ok(())
}

#[tokio::test]
async fn revoke_removes_the_matching_revision_and_rejects_stale_attempts() -> TestResult {
    let fixture = open_directory().await?;
    let revision = fixture
        .directory
        .register("demo", "shop", "checkout", "checkout-team")
        .await?;
    assert_eq!(
        fixture
            .directory
            .revoke("demo", "shop", "checkout", "checkout-team", revision + 1)
            .await,
        Err(TeamServiceError::Conflict)
    );
    assert!(
        fixture
            .bucket
            .entry(directory_key("demo", "shop", "checkout"))
            .await?
            .is_some()
    );
    assert_eq!(
        fixture
            .directory
            .revoke("demo", "shop", "checkout", "other-team", revision)
            .await,
        Err(TeamServiceError::Conflict)
    );
    assert!(
        fixture
            .bucket
            .entry(directory_key("demo", "shop", "checkout"))
            .await?
            .is_some()
    );
    fixture
        .directory
        .revoke("demo", "shop", "checkout", "checkout-team", revision)
        .await?;
    assert!(
        fixture
            .bucket
            .entry(directory_key("demo", "shop", "checkout"))
            .await?
            .is_none_or(|entry| entry.operation != kv::Operation::Put)
    );
    assert_eq!(
        fixture
            .directory
            .revoke("demo", "shop", "checkout", "checkout-team", revision)
            .await,
        Err(TeamServiceError::NotFound)
    );
    assert_eq!(
        fixture.directory.resolve("demo", "shop", "checkout").await,
        Err(TeamServiceError::NotFound)
    );
    assert_eq!(
        fixture
            .directory
            .register("demo", "shop", "checkout", "checkout-team")
            .await,
        Err(TeamServiceError::Denied)
    );
    Ok(())
}

#[tokio::test]
async fn resolve_fails_closed_on_scope_substitution_and_malformed_payloads() -> TestResult {
    let fixture = open_directory().await?;
    let key = directory_key("demo", "shop", "checkout");

    fixture
        .bucket
        .put(
            &key,
            json!({
                "version": 1,
                "tenant_id": "other",
                "project_id": "shop",
                "collaboration_ref": "checkout",
                "team_id": "checkout-team",
            })
            .to_string()
            .into(),
        )
        .await?;
    assert_eq!(
        fixture.directory.resolve("demo", "shop", "checkout").await,
        Err(TeamServiceError::Denied)
    );

    fixture
        .bucket
        .put(
            &key,
            json!({
                "version": 1,
                "tenant_id": "demo",
                "project_id": "shop",
                "collaboration_ref": "checkout",
                "team_id": "checkout-team",
                "extra": true,
            })
            .to_string()
            .into(),
        )
        .await?;
    assert_eq!(
        fixture.directory.resolve("demo", "shop", "checkout").await,
        Err(TeamServiceError::InvalidInput)
    );

    fixture.bucket.put(&key, b"{".as_slice().into()).await?;
    assert_eq!(
        fixture.directory.resolve("demo", "shop", "checkout").await,
        Err(TeamServiceError::InvalidInput)
    );

    assert_eq!(
        fixture.directory.resolve("demo", "shop", "missing").await,
        Err(TeamServiceError::NotFound)
    );
    Ok(())
}

#[tokio::test]
async fn register_refuses_an_altered_directory_bucket_profile() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: TEAM_DIRECTORY.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let directory = TeamDirectory::open(&js).await?;
    let mut config = bucket.stream.get_info().await?.config;
    config.max_age = std::time::Duration::from_secs(3600);
    js.update_stream(config).await?;
    assert_eq!(
        directory.register("demo", "shop", "checkout", "checkout-team").await,
        Err(TeamServiceError::Unavailable)
    );
    Ok(())
}

#[tokio::test]
async fn validation_rejects_wildcards_empty_ids_and_zero_revision_revoke() -> TestResult {
    let fixture = open_directory().await?;

    assert_eq!(
        fixture.directory.register("demo", "shop", "*", "checkout-team").await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture
            .directory
            .register("demo", "shop.>", "checkout", "checkout-team")
            .await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.directory.register("demo", "shop", "checkout", "").await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture
            .directory
            .register(" demo", "shop", "checkout", "checkout-team")
            .await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.directory.resolve("demo", "*", "checkout").await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture
            .directory
            .revoke("demo", "shop", "checkout", "checkout-team", 0)
            .await,
        Err(TeamServiceError::InvalidInput)
    );
    Ok(())
}

#[tokio::test]
async fn oversized_mapping_does_not_poison_the_authority_reader() -> TestResult {
    let fixture = open_directory().await?;
    let oversized = "x".repeat(VALUE_LIMIT);
    assert_eq!(
        fixture.directory.register("demo", "shop", "checkout", &oversized).await,
        Err(TeamServiceError::InvalidInput)
    );
    assert_eq!(
        fixture.directory.resolve("demo", "shop", "checkout").await,
        Err(TeamServiceError::NotFound)
    );
    let revision = fixture
        .directory
        .register("demo", "shop", "checkout", "checkout-team")
        .await?;
    assert_eq!(
        fixture.directory.resolve("demo", "shop", "checkout").await?,
        ("checkout-team".into(), revision)
    );
    Ok(())
}

#[tokio::test]
async fn concurrent_registers_cannot_both_create_conflicting_mappings() -> TestResult {
    let fixture = open_directory().await?;
    let directory = &fixture.directory;
    let results = tokio::join!(
        directory.register("demo", "shop", "checkout", "checkout-team"),
        directory.register("demo", "shop", "checkout", "other-team")
    );
    match results {
        (Ok(revision), Err(TeamServiceError::Denied)) => {
            assert_eq!(
                directory.resolve("demo", "shop", "checkout").await?,
                ("checkout-team".into(), revision)
            );
        }
        (Err(TeamServiceError::Denied), Ok(revision)) => {
            assert_eq!(
                directory.resolve("demo", "shop", "checkout").await?,
                ("other-team".into(), revision)
            );
        }
        (Ok(first), Ok(second)) if first == second => {
            // Exact concurrent retries of different teams cannot both confirm.
            return Err("conflicting mappings must not both succeed".into());
        }
        _ => return Err("expected exactly one accepted conflicting create".into()),
    }
    Ok(())
}

#[test]
fn reject_positional_directory_records() {
    assert_eq!(
        super::DirectoryRecord::parse(br#"[1,"demo","shop","checkout","checkout-team"]"#),
        Err(TeamServiceError::InvalidInput)
    );
}
