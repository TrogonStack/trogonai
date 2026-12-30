#![allow(clippy::unwrap_used)]

use async_nats::jetstream::Context;
use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_session_plan::{
    AgentConfigurationArtifactReadError, AgentConfigurationArtifactReader, AgentConfigurationArtifactStoreConfig,
    AgentConfigurationArtifactWriteError, AgentRegistrationStorage, AgentRevisionHistoryConfig, AgentRevisionReader,
    RegistrationStorageError, provision_agent_configuration_artifact_stream, provision_agent_revision_history_stream,
    wire::agent::{self, __buffa::oneof::agent_event::Event},
};
use trogon_std::env::{ReadEnv, SystemEnv};

const AGENT: &str = "agent-one";

async fn server() -> JetStreamTestServer {
    match SystemEnv.var("TROGON_SESSION_TEST_NETWORK") {
        Ok(network) => JetStreamTestServer::start_on_network(&network).await,
        Err(_) => JetStreamTestServer::start().await,
    }
}

fn history() -> AgentRevisionHistoryConfig {
    AgentRevisionHistoryConfig::new("REGISTRATIONS", "test.registrations", 1).unwrap()
}

fn artifacts() -> AgentConfigurationArtifactStoreConfig {
    AgentConfigurationArtifactStoreConfig::new("CONFIGURATIONS", "test.configurations", 1).unwrap()
}

async fn provision(js: &Context) -> AgentRegistrationStorage {
    provision_agent_revision_history_stream(js, &history()).await.unwrap();
    provision_agent_configuration_artifact_stream(js, &artifacts())
        .await
        .unwrap();
    AgentRegistrationStorage::open(js.clone(), history(), artifacts())
        .await
        .unwrap()
}

fn artifact(description: &str) -> agent::StoredAgentConfiguration {
    let bytes = agent::AgentConfiguration {
        contract_version: 1,
        description: description.into(),
        ..Default::default()
    }
    .encode_to_vec();
    agent::StoredAgentConfiguration {
        configuration_digest: agent::Digest {
            algorithm: "sha256".into(),
            value: Sha256::digest(&bytes).to_vec(),
        }
        .into(),
        configuration_bytes: bytes,
    }
}

fn reference(artifact: &agent::StoredAgentConfiguration) -> agent::AgentConfigurationRef {
    agent::AgentConfigurationRef {
        configuration_digest: artifact.configuration_digest.clone(),
    }
}

fn revision(number: u64, artifact: &agent::StoredAgentConfiguration) -> agent::AgentRevisionRef {
    agent::AgentRevisionRef {
        agent_id: AGENT.into(),
        revision_number: number,
        configuration: reference(artifact).into(),
    }
}

fn genesis(id: &str, artifact: &agent::StoredAgentConfiguration) -> agent::AgentEvent {
    agent::AgentEvent {
        event: Some(Event::AgentProvisioned(Box::new(agent::AgentProvisioned {
            agent_id: id.into(),
            display_name: "test agent".into(),
            parent: "test project".into(),
            revision: 1,
            configuration_ref: reference(artifact).into(),
            public_identity_key: agent::Ed25519PublicJwk { x: "A".repeat(43) }.into(),
            ..Default::default()
        }))),
    }
}

fn activate(previous: &agent::StoredAgentConfiguration, next: &agent::StoredAgentConfiguration) -> agent::AgentEvent {
    agent::AgentEvent {
        event: Some(Event::AgentRevisionActivated(Box::new(agent::AgentRevisionActivated {
            previous_revision: revision(1, previous).into(),
            revision: agent::AgentRevision {
                reference: revision(2, next).into(),
                source: Some(agent::__buffa::oneof::agent_revision::Source::ProposalId(
                    "proposal".into(),
                )),
                fork_origin: None,
            }
            .into(),
        }))),
    }
}

#[tokio::test]
async fn concurrent_activation_keeps_one_successor_and_reopens_both_pinned_revisions() {
    let server = server().await;
    let js = server.jetstream().await;
    let storage = provision(&js).await;
    let empty = storage.history(AGENT).await.unwrap();
    assert_eq!(empty.position, None);
    assert!(empty.events.is_empty());

    let first = artifact("first");
    let initial = storage
        .append(AGENT, None, genesis(AGENT, &first), &first)
        .await
        .unwrap();
    assert!(matches!(
        storage.append(AGENT, None, genesis(AGENT, &first), &first).await,
        Err(RegistrationStorageError::Conflict)
    ));
    storage
        .append("other", None, genesis("other", &first), &first)
        .await
        .unwrap();

    let left = artifact("left");
    let right = artifact("right");
    let (a, b) = tokio::join!(
        storage.append(AGENT, Some(initial), activate(&first, &left), &left),
        storage.append(AGENT, Some(initial), activate(&first, &right), &right),
    );
    let (position, winner, loser) = match (a, b) {
        (Ok(position), error) => (position, left, error),
        (error, other) => (other.unwrap(), right, error),
    };
    assert!(matches!(loser, Err(RegistrationStorageError::Conflict)));
    assert!(position.as_u64() > initial.as_u64() + 1);
    drop(storage);

    let reopened = AgentRegistrationStorage::open(server.jetstream().await, history(), artifacts())
        .await
        .unwrap();
    let saved = reopened.history(AGENT).await.unwrap();
    assert_eq!(saved.position, Some(position));
    assert_eq!(saved.events, [genesis(AGENT, &first), activate(&first, &winner)]);
    assert!(matches!(
        reopened
            .append(AGENT, Some(initial), activate(&first, &winner), &winner)
            .await,
        Err(RegistrationStorageError::Conflict)
    ));

    let reader = AgentRevisionReader::open(js.clone(), history())
        .await
        .unwrap()
        .with_artifact_reader(AgentConfigurationArtifactReader::open(&js, artifacts()).await.unwrap());
    for (number, expected) in [(1, first), (2, winner)] {
        let pinned = reader
            .read_active_configuration(&revision(number, &expected))
            .await
            .unwrap();
        assert_eq!(pinned.artifact(), &expected);
        assert_eq!(reopened.lookup(&reference(&expected)).await.unwrap(), expected);
    }
}

#[tokio::test]
async fn mismatched_inputs_cannot_publish_an_agent_or_change_its_history() {
    let server = server().await;
    let js = server.jetstream().await;
    assert!(
        AgentRegistrationStorage::open(js.clone(), history(), artifacts())
            .await
            .is_err()
    );
    let storage = provision(&js).await;
    let first = artifact("first");
    let other = artifact("other");
    for event in [
        genesis("other", &first),
        genesis(AGENT, &other),
        activate(&other, &first),
    ] {
        assert!(matches!(
            storage.append(AGENT, None, event, &first).await,
            Err(RegistrationStorageError::InvalidRegistration)
        ));
    }
    let mut bad = first.clone();
    bad.configuration_bytes.push(0);
    assert!(matches!(
        storage.append(AGENT, None, genesis(AGENT, &first), &bad).await,
        Err(RegistrationStorageError::ArtifactWrite(
            AgentConfigurationArtifactWriteError::DigestMismatch
        ))
    ));
    assert!(storage.history(AGENT).await.unwrap().events.is_empty());
    assert!(matches!(
        storage.lookup(&reference(&first)).await,
        Err(RegistrationStorageError::ArtifactRead(
            AgentConfigurationArtifactReadError::NotFound
        ))
    ));
    let position = storage
        .append(AGENT, None, genesis(AGENT, &first), &first)
        .await
        .unwrap();
    assert!(matches!(
        storage
            .append(AGENT, Some(position), activate(&other, &other), &other)
            .await,
        Err(RegistrationStorageError::InvalidRegistration)
    ));
    assert_eq!(storage.history(AGENT).await.unwrap().position, Some(position));
}
