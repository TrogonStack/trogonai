#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::time::Duration;

use async_nats::jetstream;
use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{Event, EventEncode, EventId, EventType, Evolve, Headers};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_session_plan::{
    AgentConfigurationArtifactReader, AgentConfigurationArtifactStoreConfig, AgentConfigurationArtifactWriter,
    AgentRegistryEvent, AgentRegistryState, AgentRevisionEvolveError, AgentRevisionHistoryConfig,
    AgentRevisionHistoryError, AgentRevisionReadError, AgentRevisionReader, AgentRevisionStreamId,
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
