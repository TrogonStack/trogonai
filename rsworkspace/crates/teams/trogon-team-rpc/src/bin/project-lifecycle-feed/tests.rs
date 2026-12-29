use std::path::PathBuf;

use anyhow::Context as _;
use clap::Parser;
use clap::error::ErrorKind;
use trogon_nats::NatsAuth;
use trogon_std::env::InMemoryEnv;

use super::*;

fn parse(args: &[&str]) -> Result<Options> {
    Ok(Options::try_parse_from(args)?)
}

fn base_args() -> Vec<&'static str> {
    vec![
        "project-lifecycle-feed",
        "--operator-nats-file",
        "/etc/trogon/operator-nats.toml",
        "--tenant",
        "demo",
        "--events-stream",
        "PROJECT_EVENTS",
        "--snapshots-bucket",
        "PROJECT_SNAPSHOTS",
        "--subject-prefix",
        "projects.demo",
        "--checkpoints-bucket",
        "PROJECT_LIFECYCLE_CHECKPOINTS",
    ]
}

#[test]
fn parses_required_operator_identity_tenant_and_history() -> Result<()> {
    let options = parse(&base_args())?.validated()?;
    assert_eq!(
        options,
        Options {
            operator_nats_file: PathBuf::from("/etc/trogon/operator-nats.toml"),
            tenant: "demo".into(),
            events_stream: "PROJECT_EVENTS".into(),
            snapshots_bucket: "PROJECT_SNAPSHOTS".into(),
            subject_prefix: "projects.demo".into(),
            checkpoints_bucket: "PROJECT_LIFECYCLE_CHECKPOINTS".into(),
            poll_interval_ms: DEFAULT_POLL_INTERVAL_MS,
        }
    );
    Ok(())
}

#[test]
fn poll_interval_defaults_and_accepts_bounds() -> Result<()> {
    let mut args = base_args();
    args.extend(["--poll-interval-ms", "100"]);
    assert_eq!(parse(&args)?.poll_interval_ms, MIN_POLL_INTERVAL_MS);

    let mut args = base_args();
    args.extend(["--poll-interval-ms", "60000"]);
    assert_eq!(parse(&args)?.poll_interval_ms, MAX_POLL_INTERVAL_MS);
    Ok(())
}

#[test]
fn poll_interval_outside_bounds_is_refused() -> Result<()> {
    let mut args = base_args();
    args.extend(["--poll-interval-ms", "99"]);
    let error = Options::try_parse_from(args).err().context("below minimum")?;
    assert_eq!(error.kind(), ErrorKind::ValueValidation);

    let mut args = base_args();
    args.extend(["--poll-interval-ms", "60001"]);
    let error = Options::try_parse_from(args).err().context("above maximum")?;
    assert_eq!(error.kind(), ErrorKind::ValueValidation);
    Ok(())
}

#[test]
fn missing_operator_nats_file_is_required() -> Result<()> {
    let error = Options::try_parse_from([
        "project-lifecycle-feed",
        "--tenant",
        "demo",
        "--events-stream",
        "PROJECT_EVENTS",
        "--snapshots-bucket",
        "PROJECT_SNAPSHOTS",
        "--subject-prefix",
        "projects.demo",
        "--checkpoints-bucket",
        "PROJECT_LIFECYCLE_CHECKPOINTS",
    ])
    .err()
    .context("operator NATS file is required")?;
    assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
    Ok(())
}

#[test]
fn invalid_tenant_or_history_args_fail_closed_before_connect() -> Result<()> {
    let mut options = parse(&base_args())?;
    options.tenant = String::new();
    assert!(options.clone().validated().is_err());

    options = parse(&base_args())?;
    options.tenant = "demo.>".into();
    assert!(options.clone().validated().is_err());

    options = parse(&base_args())?;
    options.events_stream = " PROJECT_EVENTS".into();
    assert!(options.clone().validated().is_err());

    options = parse(&base_args())?;
    options.subject_prefix = "projects.*".into();
    assert!(options.clone().validated().is_err());

    options = parse(&base_args())?;
    options.checkpoints_bucket = String::new();
    assert!(options.validated().is_err());
    Ok(())
}

#[test]
fn ambient_nats_env_is_not_used_as_operator_authority() -> Result<()> {
    let env = InMemoryEnv::new();
    env.set("NATS_URL", "nats://ambient-team-host:4222");
    env.set("NATS_CREDS", "/etc/trogon/team-host.creds");
    env.set("NATS_CA", "/etc/trogon/team-host-ca.pem");
    let config = operator_nats("tls://owner.internal:4222", "/etc/trogon/operator.creds", None, &env)?;
    assert!(matches!(
        config.tls,
        Ok(NatsTls::Enabled {
            ca: None,
            client_cert: None
        })
    ));
    for endpoint in [
        "nats://owner.internal:4222",
        "tls://user@localhost:4222",
        "tls://owner.internal?token",
    ] {
        assert!(operator_nats(endpoint, "/etc/trogon/operator.creds", None, &env).is_err());
    }
    assert!(operator_nats("tls://owner.internal:4222", "relative.creds", None, &env).is_err());

    let error = operator_nats("", "/etc/trogon/operator.creds", None, &env)
        .err()
        .context("expected invalid operator settings")?;
    assert!(matches!(error, OperatorNatsError::MissingNatsServer));

    let error = operator_nats("tls://nats.internal:4222", "", None, &env)
        .err()
        .context("expected invalid operator settings")?;
    assert!(matches!(error, OperatorNatsError::Authority));
    Ok(())
}

#[test]
fn operator_nats_requires_credentials_file_and_tls() -> Result<()> {
    let env = InMemoryEnv::new();
    let config = operator_nats(
        "tls://nats.internal:4222",
        "file:///etc/trogon/operator.creds",
        Some("file:///etc/trogon/nats-ca.pem"),
        &env,
    )?;
    assert!(matches!(config.auth, NatsAuth::Credentials(_)));
    assert!(matches!(config.tls, Ok(NatsTls::Enabled { .. })));

    let env = InMemoryEnv::new();
    env.set("NATS_TLS_DISABLED", "yes");
    let error = operator_nats(
        "nats://nats.internal:4222",
        "file:///etc/trogon/operator.creds",
        None,
        &env,
    )
    .err()
    .context("expected invalid operator settings")?;
    assert!(matches!(error, OperatorNatsError::Authority));

    let env = InMemoryEnv::new();
    let error = operator_nats("tls://nats.internal:4222", "op://vault/item/field", None, &env)
        .err()
        .context("expected invalid operator settings")?;
    assert!(matches!(error, OperatorNatsError::Authority));
    Ok(())
}

#[test]
fn missing_operator_nats_file_is_refused_without_connecting() -> Result<()> {
    let path = PathBuf::from("/tmp/trogon-missing-project-lifecycle-operator-nats.toml");
    let error = load_operator_nats(&path, &InMemoryEnv::new())
        .err()
        .context("expected invalid operator settings")?;
    assert!(matches!(error, OperatorNatsError::Read(_)));
    Ok(())
}

#[test]
fn incomplete_operator_nats_file_is_refused() -> Result<()> {
    assert!(
        toml::from_str::<OperatorNatsWire>(r#"url = "tls://nats.internal:4222""#).is_err(),
        "creds field is required"
    );

    let wire: OperatorNatsWire = toml::from_str(
        r#"
url = "tls://nats.internal:4222"
creds = ""
"#,
    )?;
    let error = operator_nats(&wire.url, &wire.creds, wire.ca.as_deref(), &InMemoryEnv::new())
        .err()
        .context("expected invalid operator settings")?;
    assert!(matches!(error, OperatorNatsError::Authority));
    Ok(())
}

#[tokio::test]
async fn driver_publishes_then_withdraws_project_access_and_stops_on_authority_loss() -> Result<()> {
    use async_nats::{HeaderMap, jetstream};
    use buffa::{Message as _, MessageName as _};
    use trogon_decider_nats::TROGON_EVENT_TYPE;
    use trogon_nats::test_support::TlsTestServer;
    use trogon_team_nats::{LiveTeamHierarchy, TeamHierarchy};
    use trogonai_proto::projects::projects::v1alpha1::{
        ProjectAccessPreset, ProjectArchived, ProjectCreated, ProjectEvent, project_event::Event,
    };
    use trogonai_proto::teams::ProjectId;

    let broker = TlsTestServer::start_jetstream_verifying_clients().await;
    let client = broker
        .connect_options(NatsAuth::None)
        .await?
        .add_client_certificate(broker.client_cert(), broker.client_key())
        .connect(broker.address())
        .await?;
    assert!(client.server_info().tls_required);
    let js = jetstream::new(client);
    let options = parse(&base_args())?.validated()?;
    let tenant = TenantId { value: options.tenant };
    let project = ProjectId { value: "shop".into() };
    js.create_stream(jetstream::stream::Config {
        name: options.events_stream.clone(),
        subjects: vec![format!("{}.>", options.subject_prefix)],
        deny_delete: true,
        deny_purge: true,
        allow_atomic_publish: true,
        ..Default::default()
    })
    .await?;
    for name in [
        "RESOURCE_HIERARCHY",
        &options.snapshots_bucket,
        &options.checkpoints_bucket,
    ] {
        js.create_key_value(jetstream::kv::Config {
            bucket: name.into(),
            ..Default::default()
        })
        .await?;
    }
    let subject = format!(
        "{}.{}.{}",
        options.subject_prefix,
        hex::encode(&tenant.value),
        hex::encode(&project.value)
    );
    let feed = ProjectLifecycleFeed::open(
        &js,
        tenant.clone(),
        ProjectHistoryConfig {
            events_stream: options.events_stream,
            snapshots_bucket: options.snapshots_bucket,
            subject_prefix: options.subject_prefix,
        },
        &options.checkpoints_bucket,
    )
    .await?;
    let reader = LiveTeamHierarchy::open(&js, tenant.clone(), project.clone()).await?;
    let publish = async |event: Event| -> Result<()> {
        let mut headers = HeaderMap::new();
        headers.insert("Nats-Msg-Id", uuid::Uuid::now_v7().to_string());
        headers.insert(TROGON_EVENT_TYPE, ProjectEvent::FULL_NAME);
        js.publish_with_headers(
            subject.clone(),
            headers,
            ProjectEvent { event: Some(event) }.encode_to_vec().into(),
        )
        .await?
        .await?;
        Ok(())
    };
    let mut created = ProjectCreated {
        display_name: "Shop".into(),
        initial_access_preset: ProjectAccessPreset::MembersOnly.into(),
        ..Default::default()
    };
    created.project_id.get_or_insert_default().value = project.value.clone();
    created.parent.get_or_insert_default().value = "workspace-node".into();
    publish(Event::ProjectCreated(Box::new(created))).await?;
    let wait_for = async |live: bool| -> Result<()> {
        while reader.project_is_live(&tenant, &project).await? != live {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(())
    };
    let driver = drive(feed, Duration::from_millis(MIN_POLL_INTERVAL_MS));
    tokio::pin!(driver);
    let exercise = async {
        wait_for(true).await?;
        publish(Event::ProjectArchived(Box::new(ProjectArchived {
            project_id: Some(project.clone()).into(),
        })))
        .await?;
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
