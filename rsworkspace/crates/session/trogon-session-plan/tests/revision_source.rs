#![allow(clippy::expect_used, clippy::unwrap_used)]

#[allow(dead_code)]
mod support;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use async_nats::jetstream;
use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{Event, EventEncode, EventId, EventType, Headers};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_session_plan::{
    AgentConfigurationArtifactReader, AgentConfigurationArtifactStoreConfig, AgentConfigurationArtifactWriter,
    AgentRegistryEvent, AgentRevisionHistoryConfig, AgentRevisionPlanSource, AgentRevisionReader,
    AgentRevisionSourceLimits, AgentRevisionStreamId, MAX_REVISION_SOURCE_LEASE_TTL, PlanError, PlanSourceLease,
    RuntimePlanInterpreter, provision_agent_configuration_artifact_stream, provision_agent_revision_history_stream,
    wire::{agent, plan},
};
use trogon_session_store::SessionAdmissionLease;
use trogon_std::env::{ReadEnv, SystemEnv};
use uuid::Uuid;

async fn server() -> JetStreamTestServer {
    match SystemEnv.var("TROGON_SESSION_TEST_NETWORK") {
        Ok(network) => JetStreamTestServer::start_on_network(&network).await,
        Err(_) => JetStreamTestServer::start().await,
    }
}

fn history_config(stream_name: &str) -> AgentRevisionHistoryConfig {
    AgentRevisionHistoryConfig::new(stream_name, format!("test.{stream_name}.registry"), 1).unwrap()
}

fn artifact_config(stream_name: &str) -> AgentConfigurationArtifactStoreConfig {
    AgentConfigurationArtifactStoreConfig::new(stream_name, format!("test.{stream_name}.configurations"), 1).unwrap()
}

fn digest(bytes: &[u8]) -> agent::Digest {
    agent::Digest {
        algorithm: "sha256".into(),
        value: Sha256::digest(bytes).to_vec(),
    }
}

fn public_identity_key() -> agent::Ed25519PublicJwk {
    agent::Ed25519PublicJwk {
        x: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
    }
}

#[derive(Clone)]
struct Interpreter {
    implementation: agent::AgentImplementation,
    settings_contract: agent::ConfigurationContractRef,
    settings_type_url: String,
    execution_contract: agent::ConfigurationContractRef,
    effective: agent::NativeConfiguration,
}

impl RuntimePlanInterpreter for Interpreter {
    fn implementation(&self) -> &agent::AgentImplementation {
        &self.implementation
    }

    fn settings_contract(&self) -> &agent::ConfigurationContractRef {
        &self.settings_contract
    }

    fn settings_type_url(&self) -> &str {
        &self.settings_type_url
    }

    fn execution_contract(&self) -> &agent::ConfigurationContractRef {
        &self.execution_contract
    }

    fn validate_and_project(
        &self,
        _original: &agent::AgentConfiguration,
        _plan: &plan::SessionExecutionPlan,
    ) -> Result<agent::NativeConfiguration, PlanError> {
        Ok(self.effective.clone())
    }
}

fn interpreter() -> Interpreter {
    let value = support::valid_plan();
    Interpreter {
        implementation: value.implementation.as_option().unwrap().clone(),
        settings_contract: value.runtime_settings.contract.as_option().unwrap().clone(),
        settings_type_url: "type.googleapis.com/google.protobuf.Empty".into(),
        execution_contract: value.execution_contract.as_option().unwrap().clone(),
        effective: value.effective_runtime_configuration.as_option().unwrap().clone(),
    }
}

fn configuration_bytes(interpreter: &Interpreter) -> Vec<u8> {
    agent::AgentConfiguration {
        runtime: interpreter.implementation.clone().into(),
        settings: buffa_types::google::protobuf::Any {
            type_url: interpreter.settings_type_url.clone(),
            value: Vec::new().into(),
            ..Default::default()
        }
        .into(),
        contract_version: 1,
        description: "revision source fixture".into(),
        ..Default::default()
    }
    .encode_to_vec()
}

fn revision_ref(agent_id: &str, bytes: &[u8]) -> agent::AgentRevisionRef {
    agent::AgentRevisionRef {
        agent_id: agent_id.into(),
        revision_number: 1,
        configuration: agent::AgentConfigurationRef {
            configuration_digest: digest(bytes).into(),
        }
        .into(),
    }
}

fn provisioned(agent_id: &str, parent: &str, bytes: &[u8]) -> AgentRegistryEvent {
    AgentRegistryEvent(agent::AgentEvent {
        event: Some(agent::__buffa::oneof::agent_event::Event::AgentProvisioned(Box::new(
            agent::AgentProvisioned {
                agent_id: agent_id.into(),
                display_name: "revision source fixture".into(),
                parent: parent.into(),
                revision: 1,
                annotations: Default::default(),
                configuration_ref: agent::AgentConfigurationRef {
                    configuration_digest: digest(bytes).into(),
                }
                .into(),
                public_identity_key: public_identity_key().into(),
                provisioning_id: None,
                fork_origin: None,
            },
        ))),
    })
}

fn archived(agent_id: &str) -> AgentRegistryEvent {
    AgentRegistryEvent(agent::AgentEvent {
        event: Some(agent::__buffa::oneof::agent_event::Event::AgentArchived(Box::new(
            agent::AgentArchived {
                agent_id: agent_id.into(),
            },
        ))),
    })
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

async fn open_source(
    js: &jetstream::Context,
    history_name: &str,
    artifact_name: &str,
    original: &[u8],
) -> (AgentRevisionPlanSource<Interpreter>, AgentRevisionHistoryConfig) {
    let history = history_config(history_name);
    let artifacts = artifact_config(artifact_name);
    provision_agent_revision_history_stream(js, &history).await.unwrap();
    provision_agent_configuration_artifact_stream(js, &artifacts)
        .await
        .unwrap();
    let writer = AgentConfigurationArtifactWriter::open(js.clone(), artifacts.clone())
        .await
        .unwrap();
    writer
        .store_once(&agent::StoredAgentConfiguration {
            configuration_bytes: original.to_vec(),
            configuration_digest: digest(original).into(),
        })
        .await
        .unwrap();
    let reader = AgentRevisionReader::open(js.clone(), history.clone())
        .await
        .unwrap()
        .with_artifact_reader(AgentConfigurationArtifactReader::open(js, artifacts).await.unwrap());
    let source = AgentRevisionPlanSource::new(reader, interpreter())
        .with_limits(AgentRevisionSourceLimits {
            read_timeout: Duration::from_secs(5),
            observe_interval: Duration::from_millis(50),
            max_lease_ttl: Duration::from_secs(30),
        })
        .unwrap();
    (source, history)
}

#[tokio::test]
async fn admits_active_revision_under_matching_registry_parent() {
    let server = server().await;
    let js = server.jetstream().await;
    let interpreter = interpreter();
    let original = configuration_bytes(&interpreter);
    let agent_id = "did:key:z6MkSourceOk";
    let project_id = "project-example";
    let (source, history) = open_source(&js, "AGENT_SOURCE_OK", "AGENT_SOURCE_OK_BYTES", &original).await;
    append_event(&js, &history, agent_id, &provisioned(agent_id, project_id, &original)).await;

    let lease = source
        .admit(
            project_id,
            revision_ref(agent_id, &original),
            Instant::now() + Duration::from_secs(10),
        )
        .await
        .unwrap();

    assert_eq!(lease.project_id(), project_id);
    assert_eq!(lease.revision().agent_id, agent_id);
    assert_eq!(lease.candidate(), None);
    assert_eq!(lease.original_configuration().unwrap(), original.as_slice());
    lease.require_live().unwrap();
}

#[tokio::test]
async fn refuses_mismatched_registry_parent_and_inactive_lifecycle() {
    let server = server().await;
    let js = server.jetstream().await;
    let interpreter = interpreter();
    let original = configuration_bytes(&interpreter);
    let agent_id = "did:key:z6MkSourceParent";
    let (source, history) = open_source(&js, "AGENT_SOURCE_PARENT", "AGENT_SOURCE_PARENT_BYTES", &original).await;
    append_event(
        &js,
        &history,
        agent_id,
        &provisioned(agent_id, "project-example", &original),
    )
    .await;

    assert_eq!(
        source
            .admit(
                "other-project",
                revision_ref(agent_id, &original),
                Instant::now() + Duration::from_secs(10),
            )
            .await
            .err(),
        Some(PlanError::OriginalSourceMismatch)
    );

    let inactive_id = "did:key:z6MkSourceInactive";
    append_event(
        &js,
        &history,
        inactive_id,
        &provisioned(inactive_id, "project-example", &original),
    )
    .await;
    append_event(&js, &history, inactive_id, &archived(inactive_id)).await;
    assert_eq!(
        source
            .admit(
                "project-example",
                revision_ref(inactive_id, &original),
                Instant::now() + Duration::from_secs(10),
            )
            .await
            .err(),
        Some(PlanError::OriginalSourceMismatch)
    );
}

#[tokio::test]
async fn archive_withdraws_a_retained_observation_and_last_drop_stops_it() {
    let server = server().await;
    let js = server.jetstream().await;
    let interpreter = interpreter();
    let original = configuration_bytes(&interpreter);
    let agent_id = "did:key:z6MkSourceWatch";
    let project_id = "project-example";
    let (source, history) = open_source(&js, "AGENT_SOURCE_WATCH", "AGENT_SOURCE_WATCH_BYTES", &original).await;
    append_event(&js, &history, agent_id, &provisioned(agent_id, project_id, &original)).await;

    let first = source
        .admit(
            project_id,
            revision_ref(agent_id, &original),
            Instant::now() + Duration::from_secs(10),
        )
        .await
        .unwrap();
    let second = source
        .admit(
            project_id,
            revision_ref(agent_id, &original),
            Instant::now() + Duration::from_secs(10),
        )
        .await
        .unwrap();
    first.require_live().unwrap();
    second.require_live().unwrap();

    append_event(&js, &history, agent_id, &archived(agent_id)).await;

    let withdrawn = tokio::time::timeout(Duration::from_secs(2), first.withdrawn()).await;
    assert!(withdrawn.is_ok());
    assert_eq!(first.require_live().err(), Some(PlanError::AuthorityWithdrawn));
    assert_eq!(second.require_live().err(), Some(PlanError::AuthorityWithdrawn));

    drop(first);
    drop(second);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let again = source
        .admit(
            project_id,
            revision_ref(agent_id, &original),
            Instant::now() + Duration::from_secs(10),
        )
        .await;
    assert_eq!(again.err(), Some(PlanError::OriginalSourceMismatch));
}

#[tokio::test]
async fn last_drop_stops_monitor_so_fresh_admit_can_retain_again() {
    let server = server().await;
    let js = server.jetstream().await;
    let interpreter = interpreter();
    let original = configuration_bytes(&interpreter);
    let agent_id = "did:key:z6MkSourceRestart";
    let project_id = "project-example";
    let (source, history) = open_source(&js, "AGENT_SOURCE_RESTART", "AGENT_SOURCE_RESTART_BYTES", &original).await;
    append_event(&js, &history, agent_id, &provisioned(agent_id, project_id, &original)).await;

    let lease = source
        .admit(
            project_id,
            revision_ref(agent_id, &original),
            Instant::now() + Duration::from_secs(10),
        )
        .await
        .unwrap();
    lease.require_live().unwrap();
    drop(lease);
    tokio::time::sleep(Duration::from_millis(100)).await;

    let again = source
        .admit(
            project_id,
            revision_ref(agent_id, &original),
            Instant::now() + Duration::from_secs(10),
        )
        .await
        .unwrap();
    again.require_live().unwrap();
}

#[tokio::test]
async fn history_stream_loss_withdraws_retained_observation() {
    let server = server().await;
    let js = server.jetstream().await;
    let interpreter = interpreter();
    let original = configuration_bytes(&interpreter);
    let agent_id = "did:key:z6MkSourceStreamLoss";
    let project_id = "project-example";
    let history_name = "AGENT_SOURCE_STREAM_LOSS";
    let (source, history) = open_source(&js, history_name, "AGENT_SOURCE_STREAM_LOSS_BYTES", &original).await;
    append_event(&js, &history, agent_id, &provisioned(agent_id, project_id, &original)).await;

    let lease = source
        .admit(
            project_id,
            revision_ref(agent_id, &original),
            Instant::now() + Duration::from_secs(10),
        )
        .await
        .unwrap();
    lease.require_live().unwrap();

    js.delete_stream(history_name).await.unwrap();

    let withdrawn = tokio::time::timeout(Duration::from_secs(2), lease.withdrawn()).await;
    assert!(withdrawn.is_ok());
    assert_eq!(lease.require_live().err(), Some(PlanError::AuthorityWithdrawn));
}

#[tokio::test]
async fn expired_deadline_and_missing_configuration_fail_closed() {
    let server = server().await;
    let js = server.jetstream().await;
    let interpreter = interpreter();
    let original = configuration_bytes(&interpreter);
    let agent_id = "did:key:z6MkSourceDeadline";
    let project_id = "project-example";
    let (source, history) = open_source(&js, "AGENT_SOURCE_DEADLINE", "AGENT_SOURCE_DEADLINE_BYTES", &original).await;
    append_event(&js, &history, agent_id, &provisioned(agent_id, project_id, &original)).await;

    assert_eq!(
        source
            .admit(project_id, revision_ref(agent_id, &original), Instant::now())
            .await
            .err(),
        Some(PlanError::AuthorityWithdrawn)
    );

    let history_only = history_config("AGENT_SOURCE_NO_BYTES");
    provision_agent_revision_history_stream(&js, &history_only)
        .await
        .unwrap();
    let bare = AgentRevisionReader::open(js.clone(), history_only.clone())
        .await
        .unwrap();
    append_event(
        &js,
        &history_only,
        agent_id,
        &provisioned(agent_id, project_id, &original),
    )
    .await;
    let unavailable = AgentRevisionPlanSource::new(bare, interpreter);
    assert_eq!(
        unavailable
            .admit(
                project_id,
                revision_ref(agent_id, &original),
                Instant::now() + Duration::from_secs(5),
            )
            .await
            .err(),
        Some(PlanError::SourceUnavailable)
    );
}

#[tokio::test]
async fn lease_ttl_bound_caps_admit_deadline() {
    let server = server().await;
    let js = server.jetstream().await;
    let original = configuration_bytes(&interpreter());
    let agent_id = "did:key:z6MkSourceTtl";
    let project_id = "project-example";
    let history = history_config("AGENT_SOURCE_TTL");
    let artifacts = artifact_config("AGENT_SOURCE_TTL_BYTES");
    provision_agent_revision_history_stream(&js, &history).await.unwrap();
    provision_agent_configuration_artifact_stream(&js, &artifacts)
        .await
        .unwrap();
    let writer = AgentConfigurationArtifactWriter::open(js.clone(), artifacts.clone())
        .await
        .unwrap();
    writer
        .store_once(&agent::StoredAgentConfiguration {
            configuration_bytes: original.to_vec(),
            configuration_digest: digest(&original).into(),
        })
        .await
        .unwrap();
    let reader = AgentRevisionReader::open(js.clone(), history.clone())
        .await
        .unwrap()
        .with_artifact_reader(AgentConfigurationArtifactReader::open(&js, artifacts).await.unwrap());
    append_event(&js, &history, agent_id, &provisioned(agent_id, project_id, &original)).await;

    let max_lease_ttl = Duration::from_millis(200);
    let source = AgentRevisionPlanSource::new(reader, interpreter())
        .with_limits(AgentRevisionSourceLimits {
            read_timeout: Duration::from_millis(100),
            observe_interval: Duration::from_millis(50),
            max_lease_ttl,
        })
        .unwrap();
    let before = Instant::now();
    let lease = source
        .admit(
            project_id,
            revision_ref(agent_id, &original),
            before + Duration::from_secs(60),
        )
        .await
        .unwrap();
    assert!(lease.deadline() <= before + max_lease_ttl + Duration::from_millis(50));
    assert!(lease.deadline() > before);
    assert!(
        AgentRevisionPlanSource::new(AgentRevisionReader::open(js, history).await.unwrap(), interpreter())
            .with_limits(AgentRevisionSourceLimits {
                max_lease_ttl: MAX_REVISION_SOURCE_LEASE_TTL + Duration::from_secs(1),
                ..AgentRevisionSourceLimits::default()
            })
            .is_err()
    );
}

#[tokio::test]
async fn shared_observation_is_one_retained_watch_per_pin() {
    let server = server().await;
    let js = server.jetstream().await;
    let interpreter = interpreter();
    let original = configuration_bytes(&interpreter);
    let agent_id = "did:key:z6MkSourceShared";
    let project_id = "project-example";
    let (source, history) = open_source(&js, "AGENT_SOURCE_SHARED", "AGENT_SOURCE_SHARED_BYTES", &original).await;
    append_event(&js, &history, agent_id, &provisioned(agent_id, project_id, &original)).await;
    let source = Arc::new(source);

    let first = source
        .admit(
            project_id,
            revision_ref(agent_id, &original),
            Instant::now() + Duration::from_secs(10),
        )
        .await
        .unwrap();
    let second = source
        .admit(
            project_id,
            revision_ref(agent_id, &original),
            Instant::now() + Duration::from_secs(10),
        )
        .await
        .unwrap();

    drop(first);
    second.require_live().unwrap();
    tokio::time::timeout(Duration::from_millis(200), second.withdrawn())
        .await
        .expect_err("shared observation must stay live while one lease remains");
    drop(second);
}

#[tokio::test]
async fn restore_between_observations_does_not_revive_an_old_lease() {
    let server = server().await;
    let js = server.jetstream().await;
    let original = configuration_bytes(&interpreter());
    let agent_id = "agent-restored";
    let project = "project-example";
    let (source, history) = open_source(&js, "RESTORE", "RESTORE_BYTES", &original).await;
    let source = source
        .with_limits(AgentRevisionSourceLimits {
            observe_interval: Duration::from_secs(1),
            ..Default::default()
        })
        .unwrap();
    append_event(&js, &history, agent_id, &provisioned(agent_id, project, &original)).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    let previous = source
        .admit(project, revision_ref(agent_id, &original), deadline)
        .await
        .unwrap();
    append_event(&js, &history, agent_id, &archived(agent_id)).await;
    let restored = AgentRegistryEvent(agent::AgentEvent {
        event: Some(agent::__buffa::oneof::agent_event::Event::AgentUnarchived(Box::new(
            agent::AgentUnarchived {
                agent_id: agent_id.into(),
            },
        ))),
    });
    append_event(&js, &history, agent_id, &restored).await;
    let fresh = source
        .clone()
        .admit(project, revision_ref(agent_id, &original), deadline)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(4), previous.withdrawn())
        .await
        .unwrap();
    assert_eq!(previous.require_live(), Err(PlanError::AuthorityWithdrawn));
    fresh.require_live().unwrap();
}

#[tokio::test]
async fn registry_plan_retains_the_authorized_bytes_and_rechecks_the_original_lease() {
    use trogon_identity_types::SubjectPrincipal;
    use trogon_nats::NatsToken;
    use trogon_session_plan::{
        ManagedPrimaryModelResolver, PlanOwnerContext, PlanOwners, RegisteredPlanDecoder, RegistryReadyPlan,
        ScopedSessionSource,
    };
    use trogon_session_store::SessionKey;

    // The registry binding is under test. Managed admission separately checks
    // the contents of the primary route against the original settings.
    struct Resolver(std::sync::atomic::AtomicUsize);

    impl ManagedPrimaryModelResolver for Resolver {
        fn resolve_primary(
            &self,
            _: &agent::AgentConfiguration,
            _: &agent::AgentRevisionRef,
            _: &str,
        ) -> Result<plan::ResolvedModel, PlanError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(plan::ResolvedModel::default())
        }
    }

    let server = server().await;
    let js = server.jetstream().await;
    let original = configuration_bytes(&interpreter());
    let (source, history) = open_source(&js, "READY_PLAN", "READY_PLAN_BYTES", &original).await;
    let id = "did:key:z6MkReady";
    let project = "project-example";
    append_event(&js, &history, id, &provisioned(id, project, &original)).await;
    let revision = revision_ref(id, &original);
    let retained = source
        .admit(project, revision.clone(), Instant::now() + Duration::from_secs(15))
        .await
        .unwrap();
    let mut value = support::valid_plan();
    value.effective_configuration = revision.configuration.clone();
    value.agent_revision = revision.into();
    let decoder = RegisteredPlanDecoder::new(support::contract()).unwrap();
    let decode = |v: &plan::SessionExecutionPlan| decoder.decode(&support::stored_bytes(v.encode_to_vec())).unwrap();
    let plan = decode(&value);
    let key = SessionKey::new(NatsToken::new("scope").unwrap(), value.session_id.as_deref().unwrap()).unwrap();
    let caller = SubjectPrincipal::from_tokens("service", "reader").unwrap();
    let resolver = Resolver(std::sync::atomic::AtomicUsize::new(0));
    let bind = || {
        RegistryReadyPlan::new(
            key.clone(),
            *plan.digest(),
            retained.clone(),
            retained.clone(),
            &resolver,
        )
        .unwrap()
    };
    let grants = |key| ScopedSessionSource::new(key, [(caller.clone(), retained.clone())]).unwrap();
    let other = SessionKey::new(key.namespace().clone(), "another").unwrap();
    assert!(matches!(
        bind().with_source(grants(other)),
        Err(PlanError::OriginalSourceMismatch)
    ));
    let owners = bind().with_source(grants(key.clone())).unwrap();
    let read = |plan| {
        owners.admit_plan(PlanOwnerContext {
            caller: &caller,
            key: &key,
            plan,
        })
    };
    let lease = read(&plan).await.unwrap();
    value.working_directory.get_or_insert_default().relative_path = Some("different".into());
    let changed = decode(&value);
    assert!(matches!(read(&changed).await, Err(PlanError::OriginalSourceMismatch)));
    append_event(&js, &history, id, &archived(id)).await;
    tokio::time::timeout(Duration::from_secs(3), lease.withdrawn())
        .await
        .unwrap();
    assert!(matches!(read(&plan).await, Err(PlanError::AuthorityWithdrawn)));
    assert_eq!(resolver.0.load(std::sync::atomic::Ordering::Relaxed), 2);
}
