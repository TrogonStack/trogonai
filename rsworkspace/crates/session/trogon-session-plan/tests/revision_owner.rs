#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::time::Duration;

use async_nats::jetstream;
use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{CommandId, Event, EventEncode, EventId, EventType, Evolve, Headers, StreamPosition};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_session_plan::{
    ActivateProposalCommand, ActivateRevertCommand, AgentConfigurationArtifactReader,
    AgentConfigurationArtifactStoreConfig, AgentConfigurationArtifactWriter, AgentLifecycleCommand,
    AgentProvisionCommand, AgentRegistryEvent, AgentRegistryState, AgentRevisionEvolveError,
    AgentRevisionHistoryConfig, AgentRevisionHistoryError, AgentRevisionReadError, AgentRevisionReader,
    AgentRevisionStreamId, AgentRevisionWriteError, AgentRevisionWriteOutcome, AgentRevisionWriter,
    provision_agent_configuration_artifact_stream, provision_agent_revision_history_stream,
    wire::{agent, agent_state},
};
use trogon_std::env::{ReadEnv, SystemEnv};
use uuid::Uuid;

async fn server() -> JetStreamTestServer {
    match SystemEnv.var("TROGON_SESSION_TEST_NETWORK") {
        Ok(network) => JetStreamTestServer::start_on_network(&network).await,
        Err(_) => JetStreamTestServer::start().await,
    }
}

fn config(stream_name: &str) -> AgentRevisionHistoryConfig {
    AgentRevisionHistoryConfig::new(stream_name, format!("test.{stream_name}.registry"), 1).unwrap()
}

fn digest(bytes: &[u8]) -> agent::Digest {
    agent::Digest {
        algorithm: "sha256".into(),
        value: Sha256::digest(bytes).to_vec(),
    }
}

fn configuration_ref(bytes: &[u8]) -> agent::AgentConfigurationRef {
    agent::AgentConfigurationRef {
        configuration_digest: digest(bytes).into(),
    }
}

fn revision_ref(
    agent_id: &str,
    revision_number: u64,
    configuration: &agent::AgentConfigurationRef,
) -> agent::AgentRevisionRef {
    agent::AgentRevisionRef {
        agent_id: agent_id.into(),
        revision_number,
        configuration: configuration.clone().into(),
    }
}

fn public_identity_key() -> agent::Ed25519PublicJwk {
    agent::Ed25519PublicJwk {
        x: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
    }
}

fn provisioned(
    agent_id: &str,
    configuration: &agent::AgentConfigurationRef,
    provisioning_id: Option<&str>,
) -> agent::AgentProvisioned {
    agent::AgentProvisioned {
        agent_id: agent_id.into(),
        display_name: "revision owner fixture".into(),
        parent: "project-example".into(),
        revision: 1,
        annotations: Default::default(),
        configuration_ref: configuration.clone().into(),
        public_identity_key: public_identity_key().into(),
        provisioning_id: provisioning_id.map(str::to_owned),
        fork_origin: None,
    }
}

fn provisioned_event(
    agent_id: &str,
    configuration: &agent::AgentConfigurationRef,
    provisioning_id: Option<&str>,
) -> AgentRegistryEvent {
    AgentRegistryEvent(agent::AgentEvent {
        event: Some(agent::__buffa::oneof::agent_event::Event::AgentProvisioned(Box::new(
            provisioned(agent_id, configuration, provisioning_id),
        ))),
    })
}

fn activation_event(
    agent_id: &str,
    previous: &agent::AgentRevisionRef,
    configuration: &agent::AgentConfigurationRef,
    proposal_id: &str,
) -> AgentRegistryEvent {
    let reference = revision_ref(agent_id, previous.revision_number + 1, configuration);
    let revision = agent::AgentRevision {
        reference: reference.into(),
        source: Some(agent::__buffa::oneof::agent_revision::Source::ProposalId(
            proposal_id.into(),
        )),
        fork_origin: None,
    };
    AgentRegistryEvent(agent::AgentEvent {
        event: Some(agent::__buffa::oneof::agent_event::Event::AgentRevisionActivated(
            Box::new(agent::AgentRevisionActivated {
                previous_revision: previous.clone().into(),
                revision: revision.into(),
            }),
        )),
    })
}

fn lifecycle_event(event: agent::__buffa::oneof::agent_event::Event) -> AgentRegistryEvent {
    AgentRegistryEvent(agent::AgentEvent { event: Some(event) })
}

async fn append_event(
    js: &jetstream::Context,
    config: &AgentRevisionHistoryConfig,
    agent_id: &str,
    event: &AgentRegistryEvent,
) {
    let stream_id = AgentRevisionStreamId::new(agent_id).unwrap();
    let subject = StreamSubject::new(config.subject_for(&stream_id)).unwrap();
    let envelope = Event {
        id: EventId::new(Uuid::now_v7()),
        r#type: event.event_type().unwrap().to_owned(),
        content: event.encode().unwrap(),
        headers: Headers::empty(),
    };
    append_stream(js, subject, None, &[envelope]).await.unwrap();
}

async fn append_raw(
    js: &jetstream::Context,
    config: &AgentRevisionHistoryConfig,
    agent_id: &str,
    event_type: &str,
    content: Vec<u8>,
) {
    let stream_id = AgentRevisionStreamId::new(agent_id).unwrap();
    let subject = StreamSubject::new(config.subject_for(&stream_id)).unwrap();
    let envelope = Event {
        id: EventId::new(Uuid::now_v7()),
        r#type: event_type.into(),
        content,
        headers: Headers::empty(),
    };
    append_stream(js, subject, None, &[envelope]).await.unwrap();
}

async fn open_reader(js: &jetstream::Context, config: &AgentRevisionHistoryConfig) -> AgentRevisionReader {
    provision_agent_revision_history_stream(js, config).await.unwrap();
    AgentRevisionReader::open(js.clone(), config.clone()).await.unwrap()
}

async fn open_artifacts(
    js: &jetstream::Context,
    stream_name: &str,
) -> (
    AgentConfigurationArtifactStoreConfig,
    AgentConfigurationArtifactWriter,
    AgentConfigurationArtifactReader,
) {
    let artifact_config =
        AgentConfigurationArtifactStoreConfig::new(stream_name, format!("test.{stream_name}.artifacts"), 1).unwrap();
    provision_agent_configuration_artifact_stream(js, &artifact_config)
        .await
        .unwrap();
    let writer = AgentConfigurationArtifactWriter::open(js.clone(), artifact_config.clone())
        .await
        .unwrap();
    let reader = AgentConfigurationArtifactReader::open(js, artifact_config.clone())
        .await
        .unwrap();
    (artifact_config, writer, reader)
}

async fn store_configuration(writer: &AgentConfigurationArtifactWriter, bytes: &[u8]) -> agent::AgentConfigurationRef {
    let artifact = agent::StoredAgentConfiguration {
        configuration_bytes: bytes.to_vec(),
        configuration_digest: digest(bytes).into(),
    };
    writer.store_once(&artifact).await.unwrap();
    agent::AgentConfigurationRef {
        configuration_digest: artifact.configuration_digest,
    }
}

async fn open_writer(
    js: &jetstream::Context,
    history_config: &AgentRevisionHistoryConfig,
    artifacts: AgentConfigurationArtifactReader,
) -> AgentRevisionWriter {
    provision_agent_revision_history_stream(js, history_config)
        .await
        .unwrap();
    AgentRevisionWriter::open(js.clone(), history_config.clone(), artifacts)
        .await
        .unwrap()
}

fn command_id(label: u128) -> CommandId {
    CommandId::new(Uuid::from_u128(label))
}

fn provision_command(
    command_id: CommandId,
    agent_id: &str,
    configuration: &agent::AgentConfigurationRef,
) -> AgentProvisionCommand {
    AgentProvisionCommand {
        command_id,
        agent_id: agent_id.into(),
        display_name: "revision writer fixture".into(),
        parent: "project-example".into(),
        configuration: configuration.clone(),
        public_identity_key: public_identity_key(),
        provisioning_id: None,
        fork_origin: None,
    }
}

fn lifecycle_command(
    command_id: CommandId,
    agent_id: &str,
    expected_position: StreamPosition,
) -> AgentLifecycleCommand {
    AgentLifecycleCommand {
        command_id,
        agent_id: agent_id.into(),
        expected_position,
    }
}

#[tokio::test]
async fn exact_revision_and_configuration_identity_survive_replay() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_EXACT");
    let reader = open_reader(&js, &config).await;
    let agent_id = "did:key:z6MkExact";
    let first_configuration = configuration_ref(b"first configuration");
    let first = revision_ref(agent_id, 1, &first_configuration);
    append_event(
        &js,
        &config,
        agent_id,
        &provisioned_event(agent_id, &first_configuration, None),
    )
    .await;
    let second_configuration = configuration_ref(b"second configuration");
    append_event(
        &js,
        &config,
        agent_id,
        &activation_event(agent_id, &first, &second_configuration, "proposal-1"),
    )
    .await;
    let second = revision_ref(agent_id, 2, &second_configuration);

    let first_read = reader.resolve(agent_id, 1).await.unwrap();
    assert_eq!(first_read.reference(), &first);
    assert_eq!(first_read.configuration(), &first_configuration);
    assert_eq!(first_read.lifecycle(), agent::AgentLifecycle::Active);

    let second_read = reader.read(&second).await.unwrap();
    assert_eq!(second_read.reference(), &second);
    assert_eq!(second_read.configuration(), &second_configuration);
    assert_eq!(second_read.lifecycle(), agent::AgentLifecycle::Active);
    reader.read_active(&second).await.unwrap();

    let mut wrong_configuration = second.clone();
    wrong_configuration.configuration = first_configuration.into();
    assert!(matches!(
        reader.read(&wrong_configuration).await,
        Err(AgentRevisionReadError::RevisionMismatch)
    ));
    assert!(matches!(
        reader.resolve(agent_id, 3).await,
        Err(AgentRevisionReadError::RevisionNotFound)
    ));
}

#[tokio::test]
async fn artifact_lookup_supplies_bytes_without_replacing_revision_authority() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_ARTIFACT");
    let agent_id = "did:key:z6MkArtifact";
    let original = agent::AgentConfiguration {
        contract_version: 1,
        description: "original bytes".into(),
        ..Default::default()
    }
    .encode_to_vec();
    let artifact = agent::StoredAgentConfiguration {
        configuration_bytes: original.clone(),
        configuration_digest: digest(&original).into(),
    };
    let reference = agent::AgentConfigurationRef {
        configuration_digest: artifact.configuration_digest.clone(),
    };
    let artifact_config =
        AgentConfigurationArtifactStoreConfig::new("AGENT_REV_ARTIFACT_STORE", "test.revision.artifacts", 1).unwrap();
    provision_agent_configuration_artifact_stream(&js, &artifact_config)
        .await
        .unwrap();
    let writer = AgentConfigurationArtifactWriter::open(js.clone(), artifact_config.clone())
        .await
        .unwrap();
    writer.store_once(&artifact).await.unwrap();
    let artifacts = AgentConfigurationArtifactReader::open(&js, artifact_config)
        .await
        .unwrap();

    let reader = open_reader(&js, &config).await.with_artifact_reader(artifacts);
    append_event(&js, &config, agent_id, &provisioned_event(agent_id, &reference, None)).await;

    let joined = reader
        .read_configuration(&revision_ref(agent_id, 1, &reference))
        .await
        .unwrap();
    assert_eq!(joined.configuration_bytes(), original);
    assert_eq!(joined.revision().configuration(), &reference);
}

#[tokio::test]
async fn missing_history_and_storage_fail_closed() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_MISSING");

    let missing_storage = AgentRevisionReader::open(js.clone(), config.clone()).await;
    assert!(matches!(
        missing_storage,
        Err(AgentRevisionReadError::History(
            AgentRevisionHistoryError::MissingStorage
        ))
    ));

    let reader = open_reader(&js, &config).await;
    assert!(matches!(
        reader.resolve("did:key:z6MkMissing", 1).await,
        Err(AgentRevisionReadError::MissingHistory)
    ));
}

#[tokio::test]
async fn unknown_events_are_not_skipped() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_UNKNOWN_EVENT");
    let reader = open_reader(&js, &config).await;
    let agent_id = "did:key:z6MkUnknown";
    append_raw(&js, &config, agent_id, "example.UnknownEvent", vec![1, 2, 3]).await;

    assert!(matches!(
        reader.resolve(agent_id, 1).await,
        Err(AgentRevisionReadError::UnknownEvent(event)) if event == "example.UnknownEvent"
    ));
}

#[tokio::test]
async fn genesis_identity_must_match_the_requested_stream() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_IDENTITY");
    let reader = open_reader(&js, &config).await;
    let requested = "did:key:z6MkRequested";
    let claimed = "did:key:z6MkClaimed";
    let configuration = configuration_ref(b"identity configuration");
    append_event(
        &js,
        &config,
        requested,
        &provisioned_event(claimed, &configuration, None),
    )
    .await;

    assert!(matches!(
        reader.resolve(requested, 1).await,
        Err(AgentRevisionReadError::StreamIdentityMismatch)
    ));
}

#[tokio::test]
async fn lifecycle_transitions_keep_revision_history_and_gate_new_work() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_LIFECYCLE");
    let reader = open_reader(&js, &config).await;
    let agent_id = "did:key:z6MkLifecycle";
    let configuration = configuration_ref(b"lifecycle configuration");
    let reference = revision_ref(agent_id, 1, &configuration);
    append_event(
        &js,
        &config,
        agent_id,
        &provisioned_event(agent_id, &configuration, Some("provisioning-1")),
    )
    .await;

    let pending = reader.resolve(agent_id, 1).await.unwrap();
    assert_eq!(pending.lifecycle(), agent::AgentLifecycle::Provisioning);
    assert!(matches!(
        reader.read_active(&reference).await,
        Err(AgentRevisionReadError::LifecycleNotActive)
    ));

    append_event(
        &js,
        &config,
        agent_id,
        &lifecycle_event(agent::__buffa::oneof::agent_event::Event::AgentProvisioningCompleted(
            Box::new(agent::AgentProvisioningCompleted {
                agent_id: agent_id.into(),
                provisioning_id: "provisioning-1".into(),
            }),
        )),
    )
    .await;
    reader.read_active(&reference).await.unwrap();

    append_event(
        &js,
        &config,
        agent_id,
        &lifecycle_event(agent::__buffa::oneof::agent_event::Event::AgentArchived(Box::new(
            agent::AgentArchived {
                agent_id: agent_id.into(),
            },
        ))),
    )
    .await;
    let archived = reader.resolve(agent_id, 1).await.unwrap();
    assert_eq!(archived.lifecycle(), agent::AgentLifecycle::Archived);
    assert!(matches!(
        reader.read_active(&reference).await,
        Err(AgentRevisionReadError::LifecycleNotActive)
    ));

    append_event(
        &js,
        &config,
        agent_id,
        &lifecycle_event(agent::__buffa::oneof::agent_event::Event::AgentUnarchived(Box::new(
            agent::AgentUnarchived {
                agent_id: agent_id.into(),
            },
        ))),
    )
    .await;
    reader.read_active(&reference).await.unwrap();
}

#[tokio::test]
async fn activation_must_extend_the_exact_previous_revision() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_PREDECESSOR");
    let reader = open_reader(&js, &config).await;
    let agent_id = "did:key:z6MkPredecessor";
    let first_configuration = configuration_ref(b"first predecessor configuration");
    let first = revision_ref(agent_id, 1, &first_configuration);
    append_event(
        &js,
        &config,
        agent_id,
        &provisioned_event(agent_id, &first_configuration, None),
    )
    .await;

    let mut forged_previous = first.clone();
    forged_previous.configuration = configuration_ref(b"forged predecessor configuration").into();
    append_event(
        &js,
        &config,
        agent_id,
        &activation_event(
            agent_id,
            &forged_previous,
            &configuration_ref(b"second predecessor configuration"),
            "proposal-forged",
        ),
    )
    .await;

    assert!(matches!(
        reader.resolve(agent_id, 1).await,
        Err(AgentRevisionReadError::Evolve(_))
    ));
}

#[tokio::test]
async fn provisioning_cancellation_is_terminal() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_CANCELLED");
    let reader = open_reader(&js, &config).await;
    let agent_id = "did:key:z6MkCancelled";
    let configuration = configuration_ref(b"cancelled configuration");
    append_event(
        &js,
        &config,
        agent_id,
        &provisioned_event(agent_id, &configuration, Some("provisioning-cancel")),
    )
    .await;
    append_event(
        &js,
        &config,
        agent_id,
        &lifecycle_event(agent::__buffa::oneof::agent_event::Event::AgentProvisioningCancelled(
            Box::new(agent::AgentProvisioningCancelled {
                agent_id: agent_id.into(),
                provisioning_id: "provisioning-cancel".into(),
            }),
        )),
    )
    .await;

    let cancelled = reader.resolve(agent_id, 1).await.unwrap();
    assert_eq!(cancelled.lifecycle(), agent::AgentLifecycle::ProvisioningCancelled);

    append_event(
        &js,
        &config,
        agent_id,
        &lifecycle_event(agent::__buffa::oneof::agent_event::Event::AgentAnnotated(Box::new(
            agent::AgentAnnotated {
                agent_id: agent_id.into(),
                annotations: Default::default(),
            },
        ))),
    )
    .await;
    assert!(matches!(
        reader.resolve(agent_id, 1).await,
        Err(AgentRevisionReadError::Evolve(_))
    ));
}

#[test]
fn unknown_lifecycle_state_is_refused_by_validation() {
    let configuration = configuration_ref(b"state configuration");
    let agent_id = "did:key:z6MkState";
    let mut state = AgentRegistryState::default()
        .evolve(&provisioned_event(agent_id, &configuration, None))
        .unwrap();
    if let Some(agent_state::__buffa::oneof::state::State::Present(agent)) = state.0.state.as_mut() {
        agent.lifecycle = buffa::EnumValue::Unknown(99);
    }

    assert_eq!(state.validate(), Err(AgentRevisionEvolveError::UnknownLifecycle));
}

#[tokio::test]
async fn weakened_history_profile_is_refused() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_PROFILE");
    provision_agent_revision_history_stream(&js, &config).await.unwrap();
    let stream = js.get_stream(config.stream_name()).await.unwrap();
    let mut weakened = stream.get_info().await.unwrap().config;
    weakened.max_age = Duration::from_secs(60);
    weakened.duplicate_window = Duration::from_secs(60);
    js.update_stream(weakened).await.unwrap();

    let error = AgentRevisionReader::open(js.clone(), config.clone()).await.err();
    assert!(matches!(
        error,
        Some(AgentRevisionReadError::History(AgentRevisionHistoryError::Unprotected(
            _
        )))
    ));
}

#[tokio::test]
async fn writer_open_never_provisions_storage() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_WRITER_MISSING");
    let (_, _, artifacts) = open_artifacts(&js, "AGENT_REV_WRITER_MISSING_ART").await;

    let error = AgentRevisionWriter::open(js.clone(), config, artifacts).await.err();
    assert!(matches!(
        error,
        Some(AgentRevisionWriteError::History(
            AgentRevisionHistoryError::MissingStorage
        ))
    ));
}

#[tokio::test]
async fn trusted_writer_provisions_and_activates_after_independent_artifact_lookup() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_WRITER_ACTIVATE");
    let (_, artifact_writer, artifacts) = open_artifacts(&js, "AGENT_REV_WRITER_ACTIVATE_ART").await;
    let writer = open_writer(&js, &config, artifacts.clone()).await;
    let reader = AgentRevisionReader::open(js.clone(), config.clone())
        .await
        .unwrap()
        .with_artifact_reader(artifacts);
    let agent_id = "did:key:z6MkWriterActivate";
    let first_configuration = store_configuration(&artifact_writer, b"writer first configuration").await;
    let first = revision_ref(agent_id, 1, &first_configuration);

    let provisioned = writer
        .provision(provision_command(command_id(1), agent_id, &first_configuration))
        .await
        .unwrap();
    assert_eq!(provisioned.outcome(), AgentRevisionWriteOutcome::Applied);
    assert_eq!(provisioned.revision().reference(), &first);
    reader.read_active(&first).await.unwrap();

    let second_configuration = store_configuration(&artifact_writer, b"writer second configuration").await;
    let activated = writer
        .activate_proposal(ActivateProposalCommand {
            command_id: command_id(2),
            previous_revision: first.clone(),
            configuration: second_configuration.clone(),
            proposal_id: "proposal-writer-1".into(),
        })
        .await
        .unwrap();
    let second = revision_ref(agent_id, 2, &second_configuration);
    assert_eq!(activated.outcome(), AgentRevisionWriteOutcome::Applied);
    assert_eq!(activated.revision().reference(), &second);
    assert_eq!(
        reader.read_configuration(&second).await.unwrap().configuration_bytes(),
        b"writer second configuration"
    );
}

#[tokio::test]
async fn trusted_writer_is_idempotent_for_the_same_command_id() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_WRITER_IDEMPOTENT");
    let (_, artifact_writer, artifacts) = open_artifacts(&js, "AGENT_REV_WRITER_IDEMPOTENT_ART").await;
    let writer = open_writer(&js, &config, artifacts).await;
    let agent_id = "did:key:z6MkWriterIdempotent";
    let configuration = store_configuration(&artifact_writer, b"idempotent configuration").await;
    let command = provision_command(command_id(11), agent_id, &configuration);

    let first = writer.provision(command.clone()).await.unwrap();
    let retry = writer.provision(command).await.unwrap();
    assert_eq!(first.outcome(), AgentRevisionWriteOutcome::Applied);
    assert_eq!(retry.outcome(), AgentRevisionWriteOutcome::AlreadyApplied);
    assert_eq!(first.revision().reference(), retry.revision().reference());
    assert_eq!(first.stream_position(), retry.stream_position());
}

#[tokio::test]
async fn inaccessible_configuration_artifact_fails_closed_before_append() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_WRITER_ARTIFACT");
    let (_, _, artifacts) = open_artifacts(&js, "AGENT_REV_WRITER_ARTIFACT_ART").await;
    let writer = open_writer(&js, &config, artifacts).await;
    let missing = configuration_ref(b"missing writer configuration");

    let error = writer
        .provision(provision_command(command_id(21), "did:key:z6MkWriterMissing", &missing))
        .await
        .err();
    assert!(matches!(error, Some(AgentRevisionWriteError::Artifact(_))));
    let reader = AgentRevisionReader::open(js.clone(), config).await.unwrap();
    assert!(matches!(
        reader.resolve("did:key:z6MkWriterMissing", 1).await,
        Err(AgentRevisionReadError::MissingHistory)
    ));
}

#[tokio::test]
async fn stale_previous_revision_precondition_fails_closed() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_WRITER_STALE");
    let (_, artifact_writer, artifacts) = open_artifacts(&js, "AGENT_REV_WRITER_STALE_ART").await;
    let writer = open_writer(&js, &config, artifacts).await;
    let agent_id = "did:key:z6MkWriterStale";
    let first_configuration = store_configuration(&artifact_writer, b"stale first configuration").await;
    let first = revision_ref(agent_id, 1, &first_configuration);
    writer
        .provision(provision_command(command_id(31), agent_id, &first_configuration))
        .await
        .unwrap();
    let second_configuration = store_configuration(&artifact_writer, b"stale second configuration").await;
    writer
        .activate_proposal(ActivateProposalCommand {
            command_id: command_id(32),
            previous_revision: first.clone(),
            configuration: second_configuration.clone(),
            proposal_id: "proposal-stale-1".into(),
        })
        .await
        .unwrap();

    let third_configuration = store_configuration(&artifact_writer, b"stale third configuration").await;
    let error = writer
        .activate_proposal(ActivateProposalCommand {
            command_id: command_id(33),
            previous_revision: first,
            configuration: third_configuration,
            proposal_id: "proposal-stale-2".into(),
        })
        .await
        .err();
    assert!(matches!(error, Some(AgentRevisionWriteError::StaleRevision)));
}

#[tokio::test]
async fn duplicate_proposal_activation_conflicts() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_WRITER_DUP_PROPOSAL");
    let (_, artifact_writer, artifacts) = open_artifacts(&js, "AGENT_REV_WRITER_DUP_PROPOSAL_ART").await;
    let writer = open_writer(&js, &config, artifacts).await;
    let agent_id = "did:key:z6MkWriterDup";
    let first_configuration = store_configuration(&artifact_writer, b"dup first configuration").await;
    let first = revision_ref(agent_id, 1, &first_configuration);
    writer
        .provision(provision_command(command_id(41), agent_id, &first_configuration))
        .await
        .unwrap();
    let second_configuration = store_configuration(&artifact_writer, b"dup second configuration").await;
    writer
        .activate_proposal(ActivateProposalCommand {
            command_id: command_id(42),
            previous_revision: first.clone(),
            configuration: second_configuration.clone(),
            proposal_id: "shared-proposal".into(),
        })
        .await
        .unwrap();
    let second = revision_ref(agent_id, 2, &second_configuration);
    let third_configuration = store_configuration(&artifact_writer, b"dup third configuration").await;

    let error = writer
        .activate_proposal(ActivateProposalCommand {
            command_id: command_id(43),
            previous_revision: second,
            configuration: third_configuration,
            proposal_id: "shared-proposal".into(),
        })
        .await
        .err();
    assert!(matches!(error, Some(AgentRevisionWriteError::Conflict)));
}

#[tokio::test]
async fn trusted_writer_can_revert_to_an_exact_retained_revision() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_WRITER_REVERT");
    let (_, artifact_writer, artifacts) = open_artifacts(&js, "AGENT_REV_WRITER_REVERT_ART").await;
    let writer = open_writer(&js, &config, artifacts).await;
    let agent_id = "did:key:z6MkWriterRevert";
    let first_configuration = store_configuration(&artifact_writer, b"revert first configuration").await;
    let first = revision_ref(agent_id, 1, &first_configuration);
    writer
        .provision(provision_command(command_id(51), agent_id, &first_configuration))
        .await
        .unwrap();
    let second_configuration = store_configuration(&artifact_writer, b"revert second configuration").await;
    writer
        .activate_proposal(ActivateProposalCommand {
            command_id: command_id(52),
            previous_revision: first.clone(),
            configuration: second_configuration.clone(),
            proposal_id: "proposal-revert-1".into(),
        })
        .await
        .unwrap();
    let second = revision_ref(agent_id, 2, &second_configuration);

    let reverted = writer
        .activate_revert(ActivateRevertCommand {
            command_id: command_id(53),
            previous_revision: second,
            revert_of: first.clone(),
        })
        .await
        .unwrap();
    assert_eq!(reverted.outcome(), AgentRevisionWriteOutcome::Applied);
    assert_eq!(reverted.revision().reference().revision_number, 3);
    assert_eq!(
        reverted.revision().configuration(),
        first.configuration.as_option().unwrap()
    );
}

#[tokio::test]
async fn exact_command_replay_returns_original_revision_after_later_change() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_WRITER_REPLAY_EXACT");
    let (_, artifact_writer, artifacts) = open_artifacts(&js, "AGENT_REV_WRITER_REPLAY_EXACT_ART").await;
    let writer = open_writer(&js, &config, artifacts).await;
    let agent_id = "did:key:z6MkWriterReplayExact";
    let first_configuration = store_configuration(&artifact_writer, b"replay exact first").await;
    let provision = provision_command(command_id(61), agent_id, &first_configuration);
    let first_write = writer.provision(provision.clone()).await.unwrap();
    let first = revision_ref(agent_id, 1, &first_configuration);
    let second_configuration = store_configuration(&artifact_writer, b"replay exact second").await;
    writer
        .activate_proposal(ActivateProposalCommand {
            command_id: command_id(62),
            previous_revision: first.clone(),
            configuration: second_configuration,
            proposal_id: "proposal-replay-exact".into(),
        })
        .await
        .unwrap();

    let replay = writer.provision(provision).await.unwrap();
    assert_eq!(replay.outcome(), AgentRevisionWriteOutcome::AlreadyApplied);
    assert_eq!(replay.revision().reference(), &first);
    assert_eq!(replay.revision().reference().revision_number, 1);
    assert_eq!(replay.stream_position(), first_write.stream_position());
    assert_ne!(
        replay.revision().reference().revision_number,
        2,
        "replay must not surface the newer head revision"
    );
}

#[tokio::test]
async fn reused_command_id_with_different_bytes_conflicts_after_later_revision() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_WRITER_REUSED_ID");
    let (_, artifact_writer, artifacts) = open_artifacts(&js, "AGENT_REV_WRITER_REUSED_ID_ART").await;
    let writer = open_writer(&js, &config, artifacts).await;
    let agent_id = "did:key:z6MkWriterReusedId";
    let first_configuration = store_configuration(&artifact_writer, b"reused id first").await;
    let first = revision_ref(agent_id, 1, &first_configuration);
    let reused = command_id(71);
    writer
        .provision(provision_command(reused, agent_id, &first_configuration))
        .await
        .unwrap();
    let second_configuration = store_configuration(&artifact_writer, b"reused id second").await;
    writer
        .activate_proposal(ActivateProposalCommand {
            command_id: command_id(72),
            previous_revision: first.clone(),
            configuration: second_configuration.clone(),
            proposal_id: "proposal-reused-id-1".into(),
        })
        .await
        .unwrap();
    let second = revision_ref(agent_id, 2, &second_configuration);
    let third_configuration = store_configuration(&artifact_writer, b"reused id third").await;

    let error = writer
        .activate_proposal(ActivateProposalCommand {
            command_id: reused,
            previous_revision: second,
            configuration: third_configuration,
            proposal_id: "proposal-reused-id-2".into(),
        })
        .await
        .err();
    assert!(matches!(error, Some(AgentRevisionWriteError::Conflict)));
}

#[tokio::test]
async fn append_is_capped_before_exhausting_replay_capacity() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_WRITER_CAPACITY");
    let (_, artifact_writer, artifacts) = open_artifacts(&js, "AGENT_REV_WRITER_CAPACITY_ART").await;
    provision_agent_revision_history_stream(&js, &config).await.unwrap();
    let writer = AgentRevisionWriter::open(js.clone(), config.clone(), artifacts)
        .await
        .unwrap()
        .with_max_events(1);
    let agent_id = "did:key:z6MkWriterCapacity";
    let first_configuration = store_configuration(&artifact_writer, b"capacity first").await;
    let first = revision_ref(agent_id, 1, &first_configuration);
    writer
        .provision(provision_command(command_id(81), agent_id, &first_configuration))
        .await
        .unwrap();
    let second_configuration = store_configuration(&artifact_writer, b"capacity second").await;

    let error = writer
        .activate_proposal(ActivateProposalCommand {
            command_id: command_id(82),
            previous_revision: first,
            configuration: second_configuration,
            proposal_id: "proposal-capacity".into(),
        })
        .await
        .err();
    assert!(matches!(
        error,
        Some(AgentRevisionWriteError::Read(AgentRevisionReadError::TooManyEvents))
    ));
}

#[tokio::test]
async fn altered_history_fails_closed_on_write() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_WRITER_ALTERED");
    let (_, artifact_writer, artifacts) = open_artifacts(&js, "AGENT_REV_WRITER_ALTERED_ART").await;
    let writer = open_writer(&js, &config, artifacts).await;
    let agent_id = "did:key:z6MkWriterAltered";
    let first_configuration = store_configuration(&artifact_writer, b"altered first").await;
    let first = revision_ref(agent_id, 1, &first_configuration);
    writer
        .provision(provision_command(command_id(91), agent_id, &first_configuration))
        .await
        .unwrap();
    append_raw(&js, &config, agent_id, "example.UnknownEvent", vec![9, 9, 9]).await;
    let second_configuration = store_configuration(&artifact_writer, b"altered second").await;

    let error = writer
        .activate_proposal(ActivateProposalCommand {
            command_id: command_id(92),
            previous_revision: first,
            configuration: second_configuration,
            proposal_id: "proposal-altered".into(),
        })
        .await
        .err();
    assert!(matches!(
        error,
        Some(AgentRevisionWriteError::Read(AgentRevisionReadError::UnknownEvent(_)))
    ));
}

#[tokio::test]
async fn weakened_history_profile_is_refused_before_write() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_REVISION_WRITER_PROFILE");
    let (_, artifact_writer, artifacts) = open_artifacts(&js, "AGENT_REV_WRITER_PROFILE_ART").await;
    let writer = open_writer(&js, &config, artifacts).await;
    let stream = js.get_stream(config.stream_name()).await.unwrap();
    let mut weakened = stream.get_info().await.unwrap().config;
    weakened.max_age = Duration::from_secs(60);
    weakened.duplicate_window = Duration::from_secs(60);
    js.update_stream(weakened).await.unwrap();
    let configuration = store_configuration(&artifact_writer, b"writer profile configuration").await;

    let error = writer
        .provision(provision_command(
            command_id(101),
            "did:key:z6MkWriterProfile",
            &configuration,
        ))
        .await
        .err();
    assert!(matches!(
        error,
        Some(AgentRevisionWriteError::History(
            AgentRevisionHistoryError::Unprotected(_)
        )) | Some(AgentRevisionWriteError::Read(AgentRevisionReadError::History(
            AgentRevisionHistoryError::Unprotected(_)
        )))
    ));
}

#[tokio::test]
async fn retained_registry_handles_refuse_recreated_history() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("REGISTRY_CONTINUITY");
    let (_, artifacts, reader) = open_artifacts(&js, "REGISTRY_CONTINUITY_ARTIFACTS").await;
    let original = open_writer(&js, &config, reader.clone()).await;
    let stale = open_reader(&js, &config).await;
    let configuration = store_configuration(&artifacts, b"first configuration").await;
    let command = provision_command(command_id(120), "agent", &configuration);
    let first = original.provision(command.clone()).await.unwrap();
    js.delete_stream(config.stream_name()).await.unwrap();
    let replacement = open_writer(&js, &config, reader).await;
    replacement.provision(command.clone()).await.unwrap();
    assert!(matches!(
        stale.read(first.revision().reference()).await,
        Err(AgentRevisionReadError::History(
            AgentRevisionHistoryError::ProfileMismatch
        ))
    ));
    assert!(original.provision(command).await.is_err());
    let current = open_reader(&js, &config).await;
    assert_eq!(
        current.read(first.revision().reference()).await.unwrap().reference(),
        first.revision().reference()
    );
}

#[tokio::test]
async fn concurrent_provision_retries_converge_on_one_record() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_RACE");
    let (_, artifacts, reader) = open_artifacts(&js, "AGENT_RACE_ART").await;
    let writer = open_writer(&js, &config, reader).await;
    let configuration = store_configuration(&artifacts, b"concurrent configuration").await;
    let command = provision_command(command_id(121), "agent", &configuration);
    let (left, right) = tokio::join!(writer.provision(command.clone()), writer.provision(command));
    let (left, right) = (left.unwrap(), right.unwrap());
    assert_eq!(left.stream_position(), right.stream_position());
    assert_eq!(left.revision(), right.revision());
    assert_ne!(left.outcome(), right.outcome());
    assert_eq!(
        js.get_stream(config.stream_name())
            .await
            .unwrap()
            .cached_info()
            .state
            .messages,
        1
    );
}

#[tokio::test]
async fn command_ids_on_different_agents_do_not_collide_in_the_shared_stream() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_SCOPE");
    let (_, artifacts, reader) = open_artifacts(&js, "AGENT_SCOPE_ART").await;
    let writer = open_writer(&js, &config, reader).await;
    let configuration = store_configuration(&artifacts, b"shared configuration").await;
    for agent in ["author", "reviewer"] {
        let command = provision_command(command_id(122), agent, &configuration);
        let written = writer.provision(command.clone()).await.unwrap();
        assert_eq!(written.revision().reference().agent_id, agent);
        assert_eq!(written.outcome(), AgentRevisionWriteOutcome::Applied);
        assert_eq!(
            writer.provision(command).await.unwrap().outcome(),
            AgentRevisionWriteOutcome::AlreadyApplied
        );
    }
    assert_eq!(
        js.get_stream(config.stream_name())
            .await
            .unwrap()
            .cached_info()
            .state
            .messages,
        2
    );
}

#[tokio::test]
async fn lifecycle_retries_keep_the_original_position_across_archive_cycles() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_LIFECYCLE_RETRY");
    let (_, artifact_writer, artifacts) = open_artifacts(&js, "AGENT_LIFECYCLE_RETRY_ART").await;
    let writer = open_writer(&js, &config, artifacts).await;
    let reader = AgentRevisionReader::open(js.clone(), config).await.unwrap();
    let id = "did:key:z6MkLifecycleRetry";
    assert!(matches!(
        reader.head(id).await,
        Err(AgentRevisionReadError::MissingHistory)
    ));
    let configuration = store_configuration(&artifact_writer, b"original configuration").await;
    let first = writer
        .provision(provision_command(command_id(131), id, &configuration))
        .await
        .unwrap();
    let next = store_configuration(&artifact_writer, b"new configuration").await;
    let activation = writer
        .activate_proposal(ActivateProposalCommand {
            command_id: command_id(132),
            previous_revision: first.revision().reference().clone(),
            configuration: next,
            proposal_id: "second".into(),
        })
        .await
        .unwrap();
    let (active, original) = reader.head(id).await.unwrap();
    assert_eq!(active.reference(), activation.revision().reference());
    assert_eq!(original, activation.stream_position());

    let archive = lifecycle_command(command_id(133), id, original);
    assert!(matches!(
        writer.unarchive(archive.clone()).await,
        Err(AgentRevisionWriteError::LifecycleConflict)
    ));
    let archived = writer.archive(archive.clone()).await.unwrap();
    assert_eq!(archived.outcome(), AgentRevisionWriteOutcome::Applied);
    let (inactive, position) = reader.head(id).await.unwrap();
    assert_eq!(position, archived.stream_position());
    assert_eq!(inactive.lifecycle(), agent::AgentLifecycle::Archived);
    assert_eq!(inactive.reference(), active.reference());

    let restore = lifecycle_command(command_id(134), id, position);
    assert!(matches!(
        writer.archive(restore.clone()).await,
        Err(AgentRevisionWriteError::LifecycleConflict)
    ));
    let unarchived = writer.unarchive(restore.clone()).await.unwrap();
    assert_eq!(unarchived.outcome(), AgentRevisionWriteOutcome::Applied);
    let (restored, current) = reader.head(id).await.unwrap();
    assert_eq!(current, unarchived.stream_position());
    assert_eq!(restored, active);

    // The revision did not change, but a delayed archive must not apply again.
    assert!(matches!(
        writer.archive(lifecycle_command(command_id(135), id, original)).await,
        Err(AgentRevisionWriteError::StaleRevision)
    ));
    let retry = writer.archive(archive).await.unwrap();
    assert_eq!(retry.outcome(), AgentRevisionWriteOutcome::AlreadyApplied);
    assert_eq!(retry.stream_position(), position);
    assert_eq!(reader.head(id).await.unwrap().1, current);
    writer
        .archive(lifecycle_command(command_id(136), id, current))
        .await
        .unwrap();
    let retry = writer.unarchive(restore).await.unwrap();
    assert_eq!(retry.outcome(), AgentRevisionWriteOutcome::AlreadyApplied);
    assert_eq!(retry.stream_position(), current);
    assert_eq!(
        reader.head(id).await.unwrap().0.lifecycle(),
        agent::AgentLifecycle::Archived
    );
}

#[tokio::test]
async fn reused_lifecycle_command_id_with_wrong_position_or_opposite_event_conflicts() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_LIFECYCLE_REUSED_ID");
    let (_, artifact_writer, artifacts) = open_artifacts(&js, "AGENT_LIFECYCLE_REUSED_ID_ART").await;
    let writer = open_writer(&js, &config, artifacts).await;
    let agent_id = "did:key:z6MkLifecycleReuse";
    let configuration = store_configuration(&artifact_writer, b"lifecycle reuse configuration").await;
    let provisioned = writer
        .provision(provision_command(command_id(141), agent_id, &configuration))
        .await
        .unwrap();
    let reused = command_id(142);
    let archived = writer
        .archive(lifecycle_command(reused, agent_id, provisioned.stream_position()))
        .await
        .unwrap();

    let changed = lifecycle_command(reused, agent_id, archived.stream_position());
    assert!(matches!(
        writer.archive(changed.clone()).await,
        Err(AgentRevisionWriteError::Conflict)
    ));
    assert!(matches!(
        writer.unarchive(changed).await,
        Err(AgentRevisionWriteError::Conflict)
    ));
}

#[tokio::test]
async fn archive_is_available_when_the_configuration_store_is_lost() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_LIFECYCLE_LOSS");
    let (store, artifacts, reader) = open_artifacts(&js, "AGENT_LIFECYCLE_LOSS_ART").await;
    let writer = open_writer(&js, &config, reader).await;
    let configuration = store_configuration(&artifacts, b"configuration before loss").await;
    let id = "reviewer";
    let head = writer
        .provision(provision_command(command_id(143), id, &configuration))
        .await
        .unwrap();
    js.delete_stream(store.stream_name()).await.unwrap();
    assert!(writer.artifacts().lookup(&configuration).await.is_err());
    let command = lifecycle_command(command_id(144), id, head.stream_position());
    let archived = writer.archive(command).await.unwrap();
    assert_eq!(archived.outcome(), AgentRevisionWriteOutcome::Applied);
}

#[tokio::test]
async fn concurrent_archive_retries_converge_and_other_agent_subjects_stay_isolated() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_LIFECYCLE_RACE");
    let (_, artifacts, reader) = open_artifacts(&js, "AGENT_LIFECYCLE_RACE_ART").await;
    let writer = open_writer(&js, &config, reader).await;
    let configuration = store_configuration(&artifacts, b"lifecycle race configuration").await;

    let left_agent = "author";
    let right_agent = "reviewer";
    let left_provision = writer
        .provision(provision_command(command_id(171), left_agent, &configuration))
        .await
        .unwrap();
    let right_provision = writer
        .provision(provision_command(command_id(171), right_agent, &configuration))
        .await
        .unwrap();
    assert_ne!(left_provision.stream_position(), right_provision.stream_position());

    let shared = command_id(172);
    let left_command = lifecycle_command(shared, left_agent, left_provision.stream_position());
    let (first, second) = tokio::join!(
        writer.archive(left_command.clone()),
        writer.archive(left_command.clone())
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!(first.stream_position(), second.stream_position());
    assert_ne!(first.outcome(), second.outcome());
    assert_eq!(
        writer.archive(left_command).await.unwrap().outcome(),
        AgentRevisionWriteOutcome::AlreadyApplied
    );

    let right = writer
        .archive(lifecycle_command(
            shared,
            right_agent,
            right_provision.stream_position(),
        ))
        .await
        .unwrap();
    assert_eq!(right.outcome(), AgentRevisionWriteOutcome::Applied);
    assert_ne!(right.stream_position(), first.stream_position());
    assert_eq!(
        js.get_stream(config.stream_name())
            .await
            .unwrap()
            .cached_info()
            .state
            .messages,
        4
    );
}
