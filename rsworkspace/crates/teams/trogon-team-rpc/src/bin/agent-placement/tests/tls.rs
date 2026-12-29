//! Mutual-TLS JetStream coverage for the agent-placement owner commands.
//!
//! Connects like the adjacent project-lifecycle-feed driver test, then drives
//! the same place / move / remove / reconcile paths `run` uses after the
//! operator NATS connection is already open.

use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use async_nats::jetstream::{self, kv, stream};
use trogon_decider_nats::require_protected_history;
use trogon_nats::{NatsAuth, test_support::TlsTestServer};
use trogon_team_nats::{LiveTeamHierarchy, PlacementView, ResourceHierarchyProjection, TeamHierarchy};
use trogonai_proto::teams::{AgentId, ProjectId};

use super::super::{Options, dispatch, open_owner, project_after_commit};
use super::{base_args, parse};

#[tokio::test]
async fn place_move_stale_revision_remove_and_reconcile_over_mutual_tls() -> Result<()> {
    let broker = TlsTestServer::start_jetstream_verifying_clients().await;
    let client = broker
        .connect_options(NatsAuth::None)
        .await
        .context("mutual TLS connect options")?
        .add_client_certificate(broker.client_cert(), broker.client_key())
        .connect(broker.address())
        .await
        .context("mutual TLS JetStream connect")?;
    ensure!(
        client.server_info().tls_required,
        "agent-placement TLS fixture must require TLS"
    );
    let js = jetstream::new(client);

    let command = |args: &[&str]| -> Result<Options> {
        let mut full = base_args();
        full.extend_from_slice(args);
        parse(&full)?.validated()
    };
    let options = command(&["place", "--agent", "worker", "--project", "shop"])?;
    provision_history(&js, &options).await?;
    js.create_key_value(kv::Config {
        bucket: "RESOURCE_HIERARCHY".into(),
        history: 5,
        ..Default::default()
    })
    .await
    .context("create RESOURCE_HIERARCHY")?;

    let tenant = options.tenant_id();
    let agent = AgentId { value: "worker".into() };
    let shop = ProjectId { value: "shop".into() };
    let lab = ProjectId { value: "lab".into() };
    let hierarchy = ResourceHierarchyProjection::open(&js, tenant.clone())
        .await
        .context("open hierarchy projection")?;
    hierarchy
        .publish_live_project(&shop, 0)
        .await
        .context("mark shop live")?;
    hierarchy.publish_live_project(&lab, 0).await.context("mark lab live")?;
    let shop_reader = LiveTeamHierarchy::open(&js, tenant.clone(), shop.clone())
        .await
        .context("open shop hierarchy reader")?;
    let lab_reader = LiveTeamHierarchy::open(&js, tenant.clone(), lab.clone())
        .await
        .context("open lab hierarchy reader")?;

    ensure!(
        !shop_reader
            .agent_belongs_to_project(&tenant, &shop, &agent)
            .await
            .context("shop membership before place")?,
        "worker must start unplaced"
    );

    dispatch(&js, &options).await?;
    let owner = open_owner(&js, &options).await?;
    let placed = owner.get(&agent).await?;
    assert_eq!(
        placed,
        PlacementView {
            tenant: tenant.clone(),
            agent: agent.clone(),
            project: Some(shop.clone()),
            revision: Some(1),
        }
    );
    assert!(shop_reader.agent_belongs_to_project(&tenant, &shop, &agent).await?);
    let move_to_lab = |revision: &str| {
        command(&[
            "move",
            "--agent",
            "worker",
            "--source",
            "shop",
            "--destination",
            "lab",
            "--expected-revision",
            revision,
        ])
    };
    let stale = dispatch(&js, &move_to_lab("99")?)
        .await
        .err()
        .context("expected stale revision")?;
    assert!(stale.to_string().contains("do not retry"));
    assert_eq!(owner.get(&agent).await?, placed);

    dispatch(&js, &move_to_lab("1")?).await?;
    assert_eq!(owner.get(&agent).await?.revision, Some(2));
    assert!(!shop_reader.agent_belongs_to_project(&tenant, &shop, &agent).await?);
    assert!(lab_reader.agent_belongs_to_project(&tenant, &lab, &agent).await?);

    let remove = command(&[
        "remove",
        "--agent",
        "worker",
        "--source",
        "lab",
        "--expected-revision",
        "2",
    ])?;
    dispatch(&js, &remove).await?;
    let removed = owner.get(&agent).await?;
    assert_eq!(removed.project, None);
    assert_eq!(removed.revision, Some(3));
    assert!(!lab_reader.agent_belongs_to_project(&tenant, &lab, &agent).await?);

    dispatch(&js, &command(&["reconcile", "--agent", "worker"])?).await?;
    assert_eq!(owner.get(&agent).await?, removed);

    // A projection open failure must still report the acknowledged revision.
    let committed = owner.place(&agent, &lab, removed.revision).await?;
    js.delete_key_value("RESOURCE_HIERARCHY").await?;
    let failure = project_after_commit(&js, &options, &agent.value, committed.clone())
        .await
        .err()
        .context("expected unavailable projection")?
        .to_string();
    assert!(failure.contains("revision=4") && failure.contains("do not retry the mutation"));
    assert_eq!(owner.get(&agent).await?, committed);
    Ok(())
}

async fn provision_history(js: &jetstream::Context, options: &Options) -> Result<()> {
    let config = stream::Config {
        name: options.events_stream.clone(),
        subjects: vec![format!("{}.>", options.subject_prefix)],
        storage: stream::StorageType::File,
        persist_mode: Some(stream::PersistenceMode::Default),
        retention: stream::RetentionPolicy::Limits,
        discard: stream::DiscardPolicy::New,
        max_age: Duration::ZERO,
        deny_delete: true,
        deny_purge: true,
        allow_rollup: false,
        allow_atomic_publish: true,
        no_ack: false,
        sealed: false,
        allow_message_ttl: false,
        allow_message_counter: false,
        ..Default::default()
    };
    require_protected_history(&config).context("protected placement history profile")?;
    js.create_stream(config)
        .await
        .context("create placement events stream")?;
    js.create_key_value(kv::Config {
        bucket: options.snapshots_bucket.clone(),
        ..Default::default()
    })
    .await
    .context("create placement snapshots bucket")?;
    Ok(())
}
