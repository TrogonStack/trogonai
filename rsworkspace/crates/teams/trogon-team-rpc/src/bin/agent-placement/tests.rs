mod tls_tests;

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use async_nats::jetstream;
use clap::Parser;
use clap::error::ErrorKind;
use trogon_nats::NatsAuth;
use trogon_nats::test_support::TlsTestServer;
use trogon_team_nats::{LiveTeamHierarchy, ResourceHierarchyProjection, TeamHierarchy};

use super::*;

fn parse(args: &[&str]) -> Result<Options> {
    Ok(Options::try_parse_from(args)?)
}

fn base_args() -> Vec<&'static str> {
    vec![
        "agent-placement",
        "--operator-nats-file",
        "/etc/trogon/operator-nats.toml",
        "--tenant",
        "demo",
        "--events-stream",
        "AGENT_PLACEMENT_EVENTS",
        "--snapshots-bucket",
        "AGENT_PLACEMENT_SNAPSHOTS",
        "--subject-prefix",
        "placements.demo",
    ]
}

fn feed_args() -> Vec<&'static str> {
    let mut args = base_args();
    args.extend(["feed", "--checkpoints-bucket", "AGENT_PLACEMENT_CHECKPOINTS"]);
    args
}

#[test]
fn parses_get_with_required_operator_identity_tenant_and_history() -> Result<()> {
    let mut args = base_args();
    args.extend(["get", "--agent", "worker"]);
    let options = parse(&args)?.validated()?;
    assert_eq!(
        options,
        Options {
            operator_nats_file: PathBuf::from("/etc/trogon/operator-nats.toml"),
            tenant: "demo".into(),
            events_stream: "AGENT_PLACEMENT_EVENTS".into(),
            snapshots_bucket: "AGENT_PLACEMENT_SNAPSHOTS".into(),
            subject_prefix: "placements.demo".into(),
            command: Command::Get { agent: "worker".into() },
        }
    );
    Ok(())
}

#[test]
fn place_omits_expected_revision_only_for_first_ever() -> Result<()> {
    let mut args = base_args();
    args.extend(["place", "--agent", "worker", "--project", "shop"]);
    let options = parse(&args)?.validated()?;
    assert_eq!(
        options.command,
        Command::Place {
            agent: "worker".into(),
            project: "shop".into(),
            expected_revision: None,
        }
    );

    let mut args = base_args();
    args.extend([
        "place",
        "--agent",
        "worker",
        "--project",
        "shop",
        "--expected-revision",
        "3",
    ]);
    let options = parse(&args)?.validated()?;
    assert_eq!(
        options.command,
        Command::Place {
            agent: "worker".into(),
            project: "shop".into(),
            expected_revision: Some(3),
        }
    );
    Ok(())
}

#[test]
fn place_refuses_zero_expected_revision_before_connect() -> Result<()> {
    let mut args = base_args();
    args.extend([
        "place",
        "--agent",
        "worker",
        "--project",
        "shop",
        "--expected-revision",
        "0",
    ]);
    let error = parse(&args)?.validated().err().context("zero revision")?;
    assert!(error.to_string().contains("expected-revision"));
    Ok(())
}

#[test]
fn move_and_remove_require_positive_expected_revision() -> Result<()> {
    let mut args = base_args();
    args.extend([
        "move",
        "--agent",
        "worker",
        "--source",
        "shop",
        "--destination",
        "lab",
        "--expected-revision",
        "2",
    ]);
    let options = parse(&args)?.validated()?;
    assert_eq!(
        options.command,
        Command::Move {
            agent: "worker".into(),
            source: "shop".into(),
            destination: "lab".into(),
            expected_revision: 2,
        }
    );

    let mut args = base_args();
    args.extend([
        "remove",
        "--agent",
        "worker",
        "--source",
        "shop",
        "--expected-revision",
        "4",
    ]);
    let options = parse(&args)?.validated()?;
    assert_eq!(
        options.command,
        Command::Remove {
            agent: "worker".into(),
            source: "shop".into(),
            expected_revision: 4,
        }
    );

    let mut args = base_args();
    args.extend([
        "move",
        "--agent",
        "worker",
        "--source",
        "shop",
        "--destination",
        "lab",
        "--expected-revision",
        "0",
    ]);
    let error = Options::try_parse_from(args).err().context("zero move revision")?;
    assert_eq!(error.kind(), ErrorKind::ValueValidation);

    let mut args = base_args();
    args.extend(["remove", "--agent", "worker", "--source", "shop"]);
    let error = Options::try_parse_from(args).err().context("missing remove revision")?;
    assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
    Ok(())
}

#[test]
fn reconcile_does_not_require_mutation_arguments() -> Result<()> {
    let mut args = base_args();
    args.extend(["reconcile", "--agent", "worker"]);
    let options = parse(&args)?.validated()?;
    assert_eq!(options.command, Command::Reconcile { agent: "worker".into() });
    Ok(())
}

#[test]
fn feed_defaults_to_continuous_cadence_with_bounded_poll() -> Result<()> {
    let options = parse(&feed_args())?.validated()?;
    assert_eq!(
        options.command,
        Command::Feed {
            checkpoints_bucket: "AGENT_PLACEMENT_CHECKPOINTS".into(),
            cadence: Cadence::Continuous,
            poll_interval_ms: DEFAULT_POLL_INTERVAL_MS,
        }
    );

    let mut args = feed_args();
    args.extend(["--cadence", "once"]);
    let options = parse(&args)?.validated()?;
    assert_eq!(
        options.command,
        Command::Feed {
            checkpoints_bucket: "AGENT_PLACEMENT_CHECKPOINTS".into(),
            cadence: Cadence::Once,
            poll_interval_ms: DEFAULT_POLL_INTERVAL_MS,
        }
    );

    let mut args = feed_args();
    args.extend(["--cadence", "continuous", "--poll-interval-ms", "100"]);
    let options = parse(&args)?.validated()?;
    assert_eq!(
        options.command,
        Command::Feed {
            checkpoints_bucket: "AGENT_PLACEMENT_CHECKPOINTS".into(),
            cadence: Cadence::Continuous,
            poll_interval_ms: MIN_POLL_INTERVAL_MS,
        }
    );

    let mut args = feed_args();
    args.extend(["--poll-interval-ms", "60000"]);
    assert_eq!(
        parse(&args)?.validated()?.command,
        Command::Feed {
            checkpoints_bucket: "AGENT_PLACEMENT_CHECKPOINTS".into(),
            cadence: Cadence::Continuous,
            poll_interval_ms: MAX_POLL_INTERVAL_MS,
        }
    );
    Ok(())
}

#[test]
fn feed_requires_checkpoints_bucket_and_refuses_poll_out_of_bounds() -> Result<()> {
    let mut args = base_args();
    args.push("feed");
    let error = Options::try_parse_from(args)
        .err()
        .context("checkpoints bucket is required")?;
    assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);

    let mut args = feed_args();
    args.extend(["--poll-interval-ms", "99"]);
    let error = Options::try_parse_from(args).err().context("below minimum")?;
    assert_eq!(error.kind(), ErrorKind::ValueValidation);

    let mut args = feed_args();
    args.extend(["--poll-interval-ms", "60001"]);
    let error = Options::try_parse_from(args).err().context("above maximum")?;
    assert_eq!(error.kind(), ErrorKind::ValueValidation);

    let mut options = parse(&feed_args())?;
    options.command = Command::Feed {
        checkpoints_bucket: String::new(),
        cadence: Cadence::Once,
        poll_interval_ms: DEFAULT_POLL_INTERVAL_MS,
    };
    assert!(options.validated().is_err());
    Ok(())
}

#[test]
fn missing_operator_nats_file_is_required() -> Result<()> {
    let error = Options::try_parse_from([
        "agent-placement",
        "--tenant",
        "demo",
        "--events-stream",
        "AGENT_PLACEMENT_EVENTS",
        "--snapshots-bucket",
        "AGENT_PLACEMENT_SNAPSHOTS",
        "--subject-prefix",
        "placements.demo",
        "get",
        "--agent",
        "worker",
    ])
    .err()
    .context("operator NATS file is required")?;
    assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
    Ok(())
}

#[test]
fn invalid_tenant_agent_or_history_args_fail_closed_before_connect() -> Result<()> {
    let mut args = base_args();
    args.extend(["get", "--agent", "worker"]);
    let mut options = parse(&args)?;
    options.tenant = String::new();
    assert!(options.clone().validated().is_err());

    options = parse(&args)?;
    options.tenant = "demo.>".into();
    assert!(options.clone().validated().is_err());

    options = parse(&args)?;
    options.events_stream = " AGENT_PLACEMENT_EVENTS".into();
    assert!(options.clone().validated().is_err());

    options = parse(&args)?;
    options.subject_prefix = "placements.*".into();
    assert!(options.clone().validated().is_err());

    options = parse(&args)?;
    options.command = Command::Get {
        agent: "worker.>".into(),
    };
    assert!(options.validated().is_err());
    Ok(())
}

#[test]
fn projection_after_commit_error_names_reconcile_not_retry() -> Result<()> {
    let error = ProjectionAfterCommitError {
        revision: 7,
        source: TeamServiceError::Conflict,
    };
    assert_eq!(error.revision, 7);
    assert!(matches!(error.source, TeamServiceError::Conflict));
    let mut output = Vec::new();
    write_failure(&mut output, &error.into())?;
    let message = String::from_utf8(output)?;
    assert!(message.contains("revision=7"));
    assert!(message.contains("reconcile"));
    assert!(message.contains("do not retry the mutation"));
    Ok(())
}

#[test]
fn conflict_mapping_refuses_automatic_retry() {
    let message = map_service(TeamServiceError::Conflict).to_string();
    assert!(message.contains("do not retry"));
    assert!(message.contains("agent-placement get"));
}

#[test]
fn print_view_and_outcome_keep_empty_fields_explicit() -> Result<()> {
    let view = PlacementView {
        tenant: TenantId { value: "demo".into() },
        agent: AgentId { value: "worker".into() },
        project: None,
        revision: None,
    };
    let mut output = Vec::new();
    write_view(&mut output, &view, None)?;
    write_view(&mut output, &view, Some(0))?;
    assert_eq!(
        String::from_utf8(output)?,
        concat!(
            "tenant=demo agent=worker project= revision=\n",
            "tenant=demo agent=worker project= revision= hierarchy_revision=0\n",
        )
    );
    Ok(())
}

#[tokio::test]
async fn feed_one_shot_places_then_exits_and_continuous_stops_on_authority_loss() -> Result<()> {
    let broker = TlsTestServer::start_jetstream_verifying_clients().await;
    let client = broker
        .connect_options(NatsAuth::None)
        .await?
        .add_client_certificate(broker.client_cert(), broker.client_key())
        .connect(broker.address())
        .await?;
    assert!(client.server_info().tls_required);
    let js = jetstream::new(client);
    let options = parse(&feed_args())?.validated()?;
    let Command::Feed { checkpoints_bucket, .. } = options.command.clone() else {
        anyhow::bail!("expected feed command");
    };
    let tenant = options.tenant_id();
    let project = ProjectId { value: "shop".into() };
    let agent = AgentId { value: "worker".into() };
    js.create_stream(jetstream::stream::Config {
        name: options.events_stream.clone(),
        subjects: vec![format!("{}.>", options.subject_prefix)],
        deny_delete: true,
        deny_purge: true,
        allow_atomic_publish: true,
        ..Default::default()
    })
    .await?;
    for name in ["RESOURCE_HIERARCHY", &options.snapshots_bucket, &checkpoints_bucket] {
        js.create_key_value(jetstream::kv::Config {
            bucket: name.into(),
            ..Default::default()
        })
        .await?;
    }

    let hierarchy = ResourceHierarchyProjection::open(&js, tenant.clone()).await?;
    hierarchy.publish_live_project(&project, 0).await?;
    let owner = AgentPlacementOwner::open(&js, tenant.clone(), options.history()).await?;
    let placed = owner.place(&agent, &project, None).await?;
    let placed_revision = placed.revision.context("place must commit a positive stream head")?;

    let reader = LiveTeamHierarchy::open(&js, tenant.clone(), project.clone()).await?;
    let once = AgentPlacementFeed::open(&js, tenant.clone(), options.history(), &checkpoints_bucket).await?;
    drive_feed(once, Cadence::Once, Duration::from_millis(MIN_POLL_INTERVAL_MS)).await?;
    assert!(reader.agent_belongs_to_project(&tenant, &project, &agent).await?);

    owner
        .remove(&agent, &project, placed_revision)
        .await
        .map_err(map_service)?;
    let continuous = AgentPlacementFeed::open(&js, tenant.clone(), options.history(), &checkpoints_bucket).await?;
    let driver = drive_feed(
        continuous,
        Cadence::Continuous,
        Duration::from_millis(MIN_POLL_INTERVAL_MS),
    );
    tokio::pin!(driver);
    let wait_for = async |belongs: bool| -> Result<()> {
        while reader.agent_belongs_to_project(&tenant, &project, &agent).await? != belongs {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(())
    };
    let exercise = async {
        wait_for(false).await?;
        js.delete_key_value("RESOURCE_HIERARCHY").await?;
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        result = &mut driver => anyhow::bail!("unexpected driver exit: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(15), exercise) => result??,
    }
    let error = tokio::time::timeout(Duration::from_secs(5), driver)
        .await?
        .err()
        .context("lost hierarchy authority")?;
    assert!(error.to_string().contains("catch-up failed closed"));
    Ok(())
}
