#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::time::Duration;

use async_nats::HeaderMap;
use async_nats::jetstream;
use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_decider_nats::ProtectedHistoryError;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_session_plan::{
    AgentConfigurationArtifactReadError, AgentConfigurationArtifactReader, AgentConfigurationArtifactStoreConfig,
    AgentConfigurationArtifactStoreError, AgentConfigurationArtifactWriteError, AgentConfigurationArtifactWriteOutcome,
    AgentConfigurationArtifactWriter, MAX_AGENT_CONFIGURATION_BYTES, provision_agent_configuration_artifact_stream,
    wire::agent,
};
use trogon_std::env::{ReadEnv, SystemEnv};

async fn server() -> JetStreamTestServer {
    match SystemEnv.var("TROGON_SESSION_TEST_NETWORK") {
        Ok(network) => JetStreamTestServer::start_on_network(&network).await,
        Err(_) => JetStreamTestServer::start().await,
    }
}

fn config(stream_name: &str) -> AgentConfigurationArtifactStoreConfig {
    AgentConfigurationArtifactStoreConfig::new(stream_name, format!("test.{stream_name}.configurations"), 1).unwrap()
}

fn stored(configuration_bytes: Vec<u8>) -> agent::StoredAgentConfiguration {
    agent::StoredAgentConfiguration {
        configuration_digest: agent::Digest {
            algorithm: "sha256".into(),
            value: Sha256::digest(&configuration_bytes).to_vec(),
        }
        .into(),
        configuration_bytes,
    }
}

fn reference(artifact: &agent::StoredAgentConfiguration) -> agent::AgentConfigurationRef {
    agent::AgentConfigurationRef {
        configuration_digest: artifact.configuration_digest.clone(),
    }
}

fn subject_for(config: &AgentConfigurationArtifactStoreConfig, configuration_bytes: &[u8]) -> String {
    format!(
        "{}.{}",
        config.subject_prefix(),
        hex::encode(Sha256::digest(configuration_bytes))
    )
}

async fn publish_raw(js: &jetstream::Context, subject: String, payload: Vec<u8>) {
    js.publish_with_headers(subject, HeaderMap::new(), payload.into())
        .await
        .expect("publish raw artifact")
        .await
        .expect("acknowledge raw artifact");
}

#[tokio::test]
async fn exact_original_bytes_survive_create_only_round_trip_without_reencoding() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_CONFIG_EXACT");
    provision_agent_configuration_artifact_stream(&js, &config)
        .await
        .unwrap();
    let writer = AgentConfigurationArtifactWriter::open(js.clone(), config.clone())
        .await
        .unwrap();
    let reader = AgentConfigurationArtifactReader::open(&js, config.clone())
        .await
        .unwrap();

    let configuration = agent::AgentConfiguration {
        contract_version: 1,
        description: "exact artifact".into(),
        ..Default::default()
    };
    let mut original = configuration.encode_to_vec();
    // An overlong varint is a legal alternate protobuf encoding of
    // contract_version = 1. Re-encoding the decoded message canonicalizes it.
    let version = original.windows(2).position(|window| window == [0x18, 0x01]).unwrap();
    original.splice(version..=version + 1, [0x18, 0x81, 0x00]);
    assert_ne!(
        agent::AgentConfiguration::decode_from_slice(&original)
            .unwrap()
            .encode_to_vec(),
        original
    );

    let artifact = stored(original.clone());
    let reference = reference(&artifact);
    assert_eq!(
        writer.store_once(&artifact).await.unwrap(),
        AgentConfigurationArtifactWriteOutcome::Created
    );
    assert_eq!(
        writer.store_once(&artifact).await.unwrap(),
        AgentConfigurationArtifactWriteOutcome::AlreadyExists
    );

    let loaded = reader.lookup(&reference).await.unwrap();
    assert_eq!(loaded.configuration_bytes, original);
    assert_eq!(loaded.configuration_digest, artifact.configuration_digest);
    let stream = js.get_stream(config.stream_name()).await.unwrap();
    assert_eq!(stream.get_info().await.unwrap().state.messages, 1);
}

#[tokio::test]
async fn writer_rejects_invalid_declared_digests_and_lengths_before_append() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_CONFIG_INVALID_INPUT");
    provision_agent_configuration_artifact_stream(&js, &config)
        .await
        .unwrap();
    let writer = AgentConfigurationArtifactWriter::open(js.clone(), config.clone())
        .await
        .unwrap();

    let valid = stored(vec![1, 2, 3]);
    let mut wrong_algorithm = valid.clone();
    wrong_algorithm.configuration_digest.get_or_insert_default().algorithm = "sha512".into();
    assert_eq!(
        writer.store_once(&wrong_algorithm).await.err(),
        Some(AgentConfigurationArtifactWriteError::InvalidArtifact)
    );

    let mut wrong_length = valid.clone();
    wrong_length.configuration_digest.get_or_insert_default().value = vec![0; 31];
    assert_eq!(
        writer.store_once(&wrong_length).await.err(),
        Some(AgentConfigurationArtifactWriteError::InvalidArtifact)
    );

    let mut tampered = valid;
    tampered.configuration_bytes[0] ^= 1;
    assert_eq!(
        writer.store_once(&tampered).await.err(),
        Some(AgentConfigurationArtifactWriteError::DigestMismatch)
    );

    assert_eq!(
        writer
            .store_once(&stored(vec![0; MAX_AGENT_CONFIGURATION_BYTES + 1]))
            .await
            .err(),
        Some(AgentConfigurationArtifactWriteError::InvalidArtifact)
    );
    assert_eq!(
        writer.store_once(&stored(Vec::new())).await.err(),
        Some(AgentConfigurationArtifactWriteError::InvalidArtifact)
    );

    let stream = js.get_stream(config.stream_name()).await.unwrap();
    assert_eq!(stream.get_info().await.unwrap().state.messages, 0);
}

#[tokio::test]
async fn reader_rejects_malformed_tampered_and_ambiguous_records() {
    let server = server().await;
    let js = server.jetstream().await;
    let original = stored(vec![0x08, 0x01, 0x12, 0x03, b'f', b'o', b'o']);
    let original_reference = reference(&original);

    let malformed_config = config("AGENT_CONFIG_MALFORMED");
    provision_agent_configuration_artifact_stream(&js, &malformed_config)
        .await
        .unwrap();
    let malformed_reader = AgentConfigurationArtifactReader::open(&js, malformed_config.clone())
        .await
        .unwrap();
    publish_raw(
        &js,
        subject_for(&malformed_config, &original.configuration_bytes),
        b"not a protobuf".to_vec(),
    )
    .await;
    assert_eq!(
        malformed_reader.lookup(&original_reference).await.err(),
        Some(AgentConfigurationArtifactReadError::Malformed)
    );

    let tampered_config = config("AGENT_CONFIG_TAMPERED");
    provision_agent_configuration_artifact_stream(&js, &tampered_config)
        .await
        .unwrap();
    let tampered_reader = AgentConfigurationArtifactReader::open(&js, tampered_config.clone())
        .await
        .unwrap();
    let tampered_subject = subject_for(&tampered_config, &original.configuration_bytes);
    let mut tampered = original.clone();
    tampered.configuration_bytes[1] ^= 1;
    publish_raw(&js, tampered_subject.clone(), tampered.encode_to_vec()).await;
    assert_eq!(
        tampered_reader.lookup(&original_reference).await.err(),
        Some(AgentConfigurationArtifactReadError::DigestMismatch)
    );

    let mut rebound = tampered;
    rebound.configuration_digest = agent::Digest {
        algorithm: "sha256".into(),
        value: Sha256::digest(&rebound.configuration_bytes).to_vec(),
    }
    .into();
    let rebound_config = config("AGENT_CONFIG_REBOUND");
    provision_agent_configuration_artifact_stream(&js, &rebound_config)
        .await
        .unwrap();
    let rebound_reader = AgentConfigurationArtifactReader::open(&js, rebound_config.clone())
        .await
        .unwrap();
    publish_raw(
        &js,
        subject_for(&rebound_config, &original.configuration_bytes),
        rebound.encode_to_vec(),
    )
    .await;
    assert_eq!(
        rebound_reader.lookup(&original_reference).await.err(),
        Some(AgentConfigurationArtifactReadError::DigestMismatch)
    );

    let ambiguous_config = config("AGENT_CONFIG_AMBIGUOUS");
    provision_agent_configuration_artifact_stream(&js, &ambiguous_config)
        .await
        .unwrap();
    let ambiguous_reader = AgentConfigurationArtifactReader::open(&js, ambiguous_config.clone())
        .await
        .unwrap();
    let ambiguous_subject = subject_for(&ambiguous_config, &original.configuration_bytes);
    publish_raw(&js, ambiguous_subject.clone(), original.encode_to_vec()).await;
    publish_raw(&js, ambiguous_subject, original.encode_to_vec()).await;
    assert_eq!(
        ambiguous_reader.lookup(&original_reference).await.err(),
        Some(AgentConfigurationArtifactReadError::Ambiguous)
    );
}

#[tokio::test]
async fn reader_and_writer_require_existing_storage_and_never_provision_it() {
    let server = server().await;
    let js = server.jetstream().await;
    let missing = config("AGENT_CONFIG_MISSING");

    assert!(matches!(
        AgentConfigurationArtifactReader::open(&js, missing.clone()).await.err(),
        Some(AgentConfigurationArtifactStoreError::MissingStorage)
    ));
    assert!(matches!(
        AgentConfigurationArtifactWriter::open(js.clone(), missing.clone())
            .await
            .err(),
        Some(AgentConfigurationArtifactStoreError::MissingStorage)
    ));
    assert!(js.get_stream(missing.stream_name()).await.is_err());
}

#[tokio::test]
async fn reader_rejects_invalid_references_and_unknown_exact_digests() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_CONFIG_REFERENCES");
    provision_agent_configuration_artifact_stream(&js, &config)
        .await
        .unwrap();
    let reader = AgentConfigurationArtifactReader::open(&js, config).await.unwrap();

    let mut wrong_algorithm = agent::AgentConfigurationRef::default();
    wrong_algorithm.configuration_digest.get_or_insert_default().algorithm = "sha512".into();
    wrong_algorithm.configuration_digest.get_or_insert_default().value = vec![0; 32];
    assert_eq!(
        reader.lookup(&wrong_algorithm).await.err(),
        Some(AgentConfigurationArtifactReadError::InvalidReference)
    );

    let mut wrong_length = agent::AgentConfigurationRef::default();
    wrong_length.configuration_digest.get_or_insert_default().algorithm = "sha256".into();
    wrong_length.configuration_digest.get_or_insert_default().value = vec![0; 31];
    assert_eq!(
        reader.lookup(&wrong_length).await.err(),
        Some(AgentConfigurationArtifactReadError::InvalidReference)
    );

    let unknown = agent::AgentConfigurationRef {
        configuration_digest: agent::Digest {
            algorithm: "sha256".into(),
            value: vec![0; 32],
        }
        .into(),
    };
    assert_eq!(
        reader.lookup(&unknown).await.err(),
        Some(AgentConfigurationArtifactReadError::NotFound)
    );
}

#[tokio::test]
async fn retained_reader_and_writer_refuse_a_replaced_same_name_stream_even_with_restored_bytes() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_CONFIG_REPLACED");
    provision_agent_configuration_artifact_stream(&js, &config)
        .await
        .unwrap();
    let writer = AgentConfigurationArtifactWriter::open(js.clone(), config.clone())
        .await
        .unwrap();
    let reader = AgentConfigurationArtifactReader::open(&js, config.clone())
        .await
        .unwrap();

    let configuration = agent::AgentConfiguration {
        contract_version: 1,
        description: "replaced stream".into(),
        ..Default::default()
    };
    let mut original = configuration.encode_to_vec();
    let version = original.windows(2).position(|window| window == [0x18, 0x01]).unwrap();
    original.splice(version..=version + 1, [0x18, 0x81, 0x00]);
    let artifact = stored(original.clone());
    let reference = reference(&artifact);
    assert_eq!(
        writer.store_once(&artifact).await.unwrap(),
        AgentConfigurationArtifactWriteOutcome::Created
    );
    assert_eq!(reader.lookup(&reference).await.unwrap().configuration_bytes, original);

    js.delete_stream(config.stream_name()).await.unwrap();
    provision_agent_configuration_artifact_stream(&js, &config)
        .await
        .unwrap();
    let fresh_writer = AgentConfigurationArtifactWriter::open(js.clone(), config.clone())
        .await
        .unwrap();
    assert_eq!(
        fresh_writer.store_once(&artifact).await.unwrap(),
        AgentConfigurationArtifactWriteOutcome::Created
    );

    assert!(matches!(
        reader.lookup(&reference).await.err(),
        Some(AgentConfigurationArtifactReadError::Store(
            AgentConfigurationArtifactStoreError::IdentityMismatch
        ))
    ));
    assert!(matches!(
        writer.store_once(&artifact).await.err(),
        Some(AgentConfigurationArtifactWriteError::Store(
            AgentConfigurationArtifactStoreError::IdentityMismatch
        ))
    ));

    let fresh_reader = AgentConfigurationArtifactReader::open(&js, config).await.unwrap();
    assert_eq!(
        fresh_reader.lookup(&reference).await.unwrap().configuration_bytes,
        original
    );
}

#[tokio::test]
async fn protected_retention_is_rechecked_before_open_lookup_and_write() {
    let server = server().await;
    let js = server.jetstream().await;
    let config = config("AGENT_CONFIG_RETENTION");
    provision_agent_configuration_artifact_stream(&js, &config)
        .await
        .unwrap();
    let writer = AgentConfigurationArtifactWriter::open(js.clone(), config.clone())
        .await
        .unwrap();
    let reader = AgentConfigurationArtifactReader::open(&js, config.clone())
        .await
        .unwrap();
    let artifact = stored(vec![0x08, 0x01]);
    let reference = reference(&artifact);
    writer.store_once(&artifact).await.unwrap();

    let mut weakened = js
        .get_stream(config.stream_name())
        .await
        .unwrap()
        .get_info()
        .await
        .unwrap()
        .config;
    weakened.max_age = Duration::from_secs(60);
    weakened.duplicate_window = Duration::from_secs(30);
    js.update_stream(weakened).await.unwrap();

    assert!(matches!(
        reader.lookup(&reference).await.err(),
        Some(AgentConfigurationArtifactReadError::Store(
            AgentConfigurationArtifactStoreError::Unprotected(ProtectedHistoryError::Retention)
        ))
    ));
    assert!(matches!(
        writer.store_once(&artifact).await.err(),
        Some(AgentConfigurationArtifactWriteError::Store(
            AgentConfigurationArtifactStoreError::Unprotected(ProtectedHistoryError::Retention)
        ))
    ));
    assert!(matches!(
        AgentConfigurationArtifactReader::open(&js, config.clone()).await.err(),
        Some(AgentConfigurationArtifactStoreError::Unprotected(
            ProtectedHistoryError::Retention
        ))
    ));
    assert!(matches!(
        AgentConfigurationArtifactWriter::open(js.clone(), config).await.err(),
        Some(AgentConfigurationArtifactStoreError::Unprotected(
            ProtectedHistoryError::Retention
        ))
    ));
}

#[tokio::test]
async fn writer_reconciles_create_only_against_the_existing_exact_payload() {
    let server = server().await;
    let js = server.jetstream().await;
    let reconcile_config = config("AGENT_CONFIG_RECONCILE");
    provision_agent_configuration_artifact_stream(&js, &reconcile_config)
        .await
        .unwrap();
    let writer = AgentConfigurationArtifactWriter::open(js.clone(), reconcile_config.clone())
        .await
        .unwrap();
    let artifact = stored(vec![0x08, 0x01]);
    let subject = subject_for(&reconcile_config, &artifact.configuration_bytes);

    publish_raw(&js, subject.clone(), artifact.encode_to_vec()).await;
    assert_eq!(
        writer.store_once(&artifact).await.unwrap(),
        AgentConfigurationArtifactWriteOutcome::AlreadyExists
    );

    let conflicting = config("AGENT_CONFIG_CONFLICT");
    provision_agent_configuration_artifact_stream(&js, &conflicting)
        .await
        .unwrap();
    let writer = AgentConfigurationArtifactWriter::open(js.clone(), conflicting.clone())
        .await
        .unwrap();
    let subject = subject_for(&conflicting, &artifact.configuration_bytes);
    publish_raw(&js, subject, b"different bytes".to_vec()).await;
    assert_eq!(
        writer.store_once(&artifact).await.err(),
        Some(AgentConfigurationArtifactWriteError::Conflict)
    );
    let stream = js.get_stream(conflicting.stream_name()).await.unwrap();
    assert_eq!(stream.get_info().await.unwrap().state.messages, 1);
}

#[test]
fn explicit_store_configuration_rejects_unsafe_names_prefixes_and_replicas() {
    for stream_name in ["", "bad.name", "bad name", "bad>name", "bad/name"] {
        assert!(matches!(
            AgentConfigurationArtifactStoreConfig::new(stream_name, "test.agents", 1),
            Err(AgentConfigurationArtifactStoreError::InvalidConfig)
        ));
    }
    for subject_prefix in ["", "$JS.API", "bad..prefix", "bad.>.", "bad prefix"] {
        assert!(matches!(
            AgentConfigurationArtifactStoreConfig::new("AGENT_CONFIG", subject_prefix, 1),
            Err(AgentConfigurationArtifactStoreError::InvalidConfig)
        ));
    }
    for replicas in [0, 6, usize::MAX] {
        assert!(matches!(
            AgentConfigurationArtifactStoreConfig::new("AGENT_CONFIG", "test.agents", replicas),
            Err(AgentConfigurationArtifactStoreError::InvalidConfig)
        ));
    }
}
