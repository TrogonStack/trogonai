use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_nats::connection::State;
use async_nats::jetstream::kv::Store;
use buffa::{EnumValue, Message, MessageField};
use buffa_types::google::protobuf::Timestamp;
use futures::StreamExt;
use serde_json::json;
use trogon_audit::{AuditName, WriterId, WriterIdentity};
use trogon_nats::NatsToken;
use trogon_nats::test_support::TlsJetStreamCluster;
use trogon_workload_identity::test_support::{TestCa, WorkloadApiFixture};
use trogon_workload_identity::{ActivationAudit, ActivationAuditError, ActivationFact};
use trogon_workload_registration::{MAX_SNAPSHOT_BYTES, RegistrationProjectionError};
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::{
    RegistrationBinding, RegistrationSnapshot, WorkloadRole,
};

use super::*;
use crate::audit_config::AuditConfig;
use crate::constants::LIVE_POLICY_TEST_WAIT as WAIT;
use crate::trust_domain::TrustDomain;

mod readiness_tests;

const RELAY: &str = "registration_api";

struct Acknowledged;

#[async_trait::async_trait]
impl ActivationAudit for Acknowledged {
    async fn record(&self, _: &ActivationFact) -> Result<(), ActivationAuditError> {
        Ok(())
    }
}

/// A scoped reader on a three-node cluster, holding the registration stream the producer provisions. The driver reads
/// through a relay that can rewrite each JetStream API reply.
struct Fixture {
    _broker: Option<TlsJetStreamCluster>,
    context: async_nats::jetstream::Context,
    client: async_nats::Client,
    config: WorkloadIdentityConfig,
    identity: IdentityStore,
    store: Store,
    wire: RegistrationSnapshot,
    driver: RegistrationDriver,
    relay: Relay,
    api: WorkloadApiFixture,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn new() -> Self {
        let user = NatsToken::new("registration-reader").unwrap();
        let broker = TlsJetStreamCluster::start(&[(user.clone(), json!({"publish": [">"], "subscribe": [">"]}))]).await;
        let nats = broker.config(&user).unwrap();
        let admin = trogon_nats::connect_once(&nats, nats.auth.clone(), WAIT).await.unwrap();
        let client = trogon_nats::connect(&nats, WAIT).await.unwrap();
        client.flush().await.unwrap();
        let context = async_nats::jetstream::new(admin);
        let ca = TestCa::new();
        let local = "spiffe://trogon.example/service/egress";
        let api = WorkloadApiFixture::start(vec![ca.issue(local, Duration::from_secs(120))]).await;
        let audit = AuditConfig {
            nats,
            identity: WriterIdentity::new(
                WriterId::new("egress-proxy:registration-fixture").unwrap(),
                NatsToken::new("egress_proxy").unwrap(),
                AuditName::new("acme").unwrap(),
                NatsToken::new("payments").unwrap(),
            ),
        };
        let config = WorkloadIdentityConfig::new(
            &api.endpoint().as_uri(),
            local,
            NonZeroU64::MIN,
            &TrustDomain::new("trogon.example").unwrap(),
            &audit,
        )
        .unwrap();
        context.create_stream(config.live().stream_config()).await.unwrap();
        let store = context.get_key_value(config.registration_bucket()).await.unwrap();
        let now = SystemTime::now();
        let wire = RegistrationSnapshot {
            tenant: "acme".into(),
            project: "payments".into(),
            recovery_fence: 1,
            registration_revision: 1,
            trust_revision: 1,
            issued_at: MessageField::some(Timestamp::from(now)),
            expires_at: MessageField::some(Timestamp::from(now + Duration::from_secs(60))),
            bindings: vec![RegistrationBinding {
                spiffe_id: local.into(),
                tenant: "acme".into(),
                project: "payments".into(),
                role: EnumValue::from(WorkloadRole::EgressProxy),
                application_id: None,
            }],
            approved_root_sha256: vec![ca.root_sha256().to_vec()],
        };
        put_first(&store, &config.registration_key(), wire.encode_to_vec()).await;
        let relay = Relay::start(&context, &client, &config).await;
        let (identity, source) = IdentityStore::new(config.identity().clone(), Arc::new(Acknowledged));
        let driver = RegistrationDriver::open_with(
            async_nats::jetstream::with_prefix(client.clone(), RELAY),
            config.clone(),
            identity.clone(),
        )
        .await
        .unwrap();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(source.run(shutdown.clone()));
        let fixture = Self {
            _broker: Some(broker),
            context,
            client,
            config,
            identity,
            store,
            wire,
            driver,
            relay,
            api,
            shutdown,
            task,
        };
        fixture.usable().await;
        fixture
    }

    async fn usable(&self) {
        tokio::time::timeout(WAIT, async {
            while self.identity.material().is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("current authenticated material");
    }

    async fn publish(&mut self) {
        self.wire.registration_revision += 1;
        self.store
            .put(self.config.registration_key(), self.wire.encode_to_vec().into())
            .await
            .unwrap();
    }

    async fn renew(&mut self) {
        self.publish().await;
        self.driver
            .refresh()
            .await
            .expect("new governed revision recovers authority");
        self.usable().await;
    }

    async fn stop(self) {
        self.shutdown.cancel();
        self.task.await.unwrap();
        self.api.stop().await;
    }
}

/// Writes the first value into a stream the cluster has just created. The stream lives on one node, and the node the
/// writer is connected to learns its subject interest over the routes some time after the create reply; a write sent
/// before then finds no responders, which async-nats reports as `StreamNotFound`, and stores nothing, so it is sent
/// again until the wait runs out.
async fn put_first(store: &Store, key: &str, value: Vec<u8>) {
    tokio::time::timeout(WAIT, async {
        loop {
            match store.put(key, value.clone().into()).await {
                Err(error) if is_no_responders(&error) => tokio::time::sleep(Duration::from_millis(20)).await,
                written => return written.unwrap(),
            }
        }
    })
    .await
    .expect("the new stream answers a write within the wait");
}

fn is_no_responders(error: &async_nats::jetstream::kv::PutError) -> bool {
    std::error::Error::source(error)
        .and_then(|source| source.downcast_ref::<async_nats::jetstream::context::PublishError>())
        .is_some_and(|publish| publish.kind() == async_nats::jetstream::context::PublishErrorKind::StreamNotFound)
}

fn missing() -> serde_json::Value {
    serde_json::json!({"error":{"code":404,"err_code":10059,"description":"fixture entry unavailable"}})
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Connection {
    server: String,
    client: u64,
}

fn connection(client: &async_nats::Client) -> Connection {
    let info = client.server_info();
    Connection {
        server: info.server_id,
        client: info.client_id,
    }
}

async fn changed_connection(client: &async_nats::Client, before: &Connection) {
    tokio::time::timeout(WAIT, async {
        while client.connection_state() != State::Connected || &connection(client) == before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("actual native replacement connection");
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    Pass,
    Incarnation,
    Regression,
    Equivocation,
    Oversized,
    WrongSubject,
    MissingInfo,
    MissingEntry,
    DisconnectDuringRead,
    Silent,
}

struct Relay {
    fault: Arc<Mutex<Fault>>,
    task: tokio::task::JoinHandle<()>,
}

impl Relay {
    async fn start(
        context: &async_nats::jetstream::Context,
        reader: &async_nats::Client,
        config: &WorkloadIdentityConfig,
    ) -> Self {
        let admin = context.client();
        let mut requests = admin.subscribe(format!("{RELAY}.>")).await.unwrap();
        admin.flush().await.unwrap();
        let fault = Arc::new(Mutex::new(Fault::Pass));
        let selected = Arc::clone(&fault);
        let probe = reader;
        let reader = reader.clone();
        let stream = format!("KV_{}", config.registration_bucket());
        let task = tokio::spawn(async move {
            while let Some(request) = requests.next().await {
                let current = *selected.lock().unwrap();
                let get = request.subject.as_str().contains("STREAM.MSG.GET");
                if current == Fault::Silent && get {
                    continue;
                }
                let suffix = request.subject.as_str().strip_prefix("registration_api.").unwrap();
                let reply = admin
                    .request(format!("$JS.API.{suffix}"), request.payload)
                    .await
                    .unwrap();
                let mut body: serde_json::Value = serde_json::from_slice(&reply.payload).unwrap();
                match current {
                    Fault::Incarnation if !get => body["created"] = serde_json::json!("2000-01-01T00:00:00Z"),
                    Fault::Regression if get => body["message"]["seq"] = serde_json::json!(0),
                    Fault::Equivocation if get => body["message"]["data"] = serde_json::json!("AA=="),
                    Fault::Oversized if get => {
                        body["message"]["seq"] = serde_json::json!(body["message"]["seq"].as_u64().unwrap() + 1);
                        body["message"]["data"] = serde_json::json!("A".repeat((MAX_SNAPSHOT_BYTES / 3 + 1) * 4));
                    }
                    Fault::WrongSubject if get => {
                        body["message"]["subject"] = serde_json::json!("$KV.REGISTRATIONS.other")
                    }
                    Fault::MissingInfo if !get => body = missing(),
                    Fault::MissingEntry if get => body = missing(),
                    Fault::DisconnectDuringRead if get => {
                        let before = connection(&reader);
                        reader.force_reconnect().await.unwrap();
                        changed_connection(&reader, &before).await;
                        async_nats::jetstream::new(reader.clone())
                            .get_stream(&stream)
                            .await
                            .unwrap();
                    }
                    _ => {}
                }
                admin
                    .publish(request.reply.unwrap(), serde_json::to_vec(&body).unwrap().into())
                    .await
                    .unwrap();
            }
        });
        // The relay and the reader can sit on different cluster nodes, so the subscription takes a moment to reach the reader.
        tokio::time::timeout(WAIT, async {
            while probe.request(format!("{RELAY}.INFO"), "".into()).await.is_err() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("relay reachable from the reader");
        Self { fault, task }
    }

    fn select(&self, fault: Fault) {
        *self.fault.lock().unwrap() = fault;
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn authenticated_registration_replies_cannot_regress_equivocate_or_cross_a_stream_incarnation() {
    let mut fixture = Fixture::new().await;
    // A fault in stream metadata shows only when the stream is re-checked, which a new entry triggers.
    for (fault, reason, new_entry) in [
        (Fault::Incarnation, "incarnation", true),
        (Fault::Regression, "revision", false),
        (Fault::Equivocation, "revision", false),
        (Fault::WrongSubject, "removed", false),
        (Fault::MissingInfo, "transport", true),
        (Fault::MissingEntry, "transport", false),
        (Fault::Silent, "timeout", false),
    ] {
        fixture.relay.select(fault);
        if new_entry {
            fixture.publish().await;
        }
        let error = fixture
            .driver
            .refresh()
            .await
            .expect_err("invalid authority must fail closed");
        assert_eq!(error.reason(), reason);
        assert!(fixture.identity.material().is_none());
        fixture.relay.select(Fault::Pass);
        fixture.renew().await;
    }
    fixture.relay.select(Fault::Oversized);
    let error = fixture.driver.refresh().await.expect_err("oversized broker response");
    assert!(matches!(
        error,
        RegistrationSourceError::Read(LiveReadError::Projection(RegistrationProjectionError::TooLarge))
    ));
    assert_eq!(error.reason(), "invalid_projection");
    assert!(fixture.identity.material().is_none());
    fixture.relay.select(Fault::Pass);
    fixture.publish().await;
    assert!(matches!(
        fixture.driver.refresh().await,
        Err(RegistrationSourceError::Read(LiveReadError::Revision))
    ));
    assert!(fixture.identity.material().is_none());
    fixture.renew().await;
    drop(fixture._broker.take().unwrap());
    tokio::time::timeout(WAIT, async {
        while fixture.client.connection_state() == State::Connected {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        fixture.driver.refresh().await,
        Err(RegistrationSourceError::Read(LiveReadError::Disconnected))
    ));
    assert!(fixture.identity.material().is_none());
    fixture.stop().await;
}

#[tokio::test]
async fn registration_sources_reject_another_host_identity_and_streams_off_the_producer_profile() {
    let fixture = Fixture::new().await;
    let other = trogon_workload_identity::IdentityConfig::new(
        fixture.api.endpoint(),
        fixture.config.identity().local().clone(),
        NonZeroU64::new(2).unwrap(),
    );
    let (identity, _) = IdentityStore::new(other, Arc::new(Acknowledged));
    let error = RegistrationDriver::open(fixture.client.clone(), fixture.config.clone(), identity)
        .await
        .err()
        .unwrap();
    assert!(matches!(
        error,
        RegistrationSourceError::Authority(RegistrationError::Scope)
    ));
    let mut profile = fixture.store.stream.get_info().await.unwrap().config;
    profile.max_messages = 2;
    fixture.context.update_stream(profile).await.unwrap();
    let error = RegistrationDriver::open(fixture.client.clone(), fixture.config.clone(), fixture.identity.clone())
        .await
        .err()
        .unwrap();
    assert_eq!(error.reason(), "configuration");
    assert!(fixture.identity.material().is_none());
    fixture.stop().await;
}

#[tokio::test]
async fn reconnect_between_or_during_reads_requires_a_new_governed_revision() {
    let mut fixture = Fixture::new().await;
    let before = connection(&fixture.client);
    fixture.client.force_reconnect().await.unwrap();
    changed_connection(&fixture.client, &before).await;
    let error = fixture
        .driver
        .refresh()
        .await
        .expect_err("a reconnect withdraws the registration and re-checks the stream");
    assert_eq!(error.reason(), "reconnected");
    assert!(fixture.identity.material().is_none());
    let error = fixture
        .driver
        .refresh()
        .await
        .expect_err("the old revision cannot reactivate after reconnect");
    assert_eq!(error.reason(), "authority");
    assert!(fixture.identity.material().is_none());
    fixture.renew().await;
    fixture.relay.select(Fault::DisconnectDuringRead);
    let error = fixture
        .driver
        .refresh()
        .await
        .expect_err("a response from a changed connection is not authority");
    assert!(
        matches!(error, RegistrationSourceError::Read(LiveReadError::Disconnected)),
        "unexpected rejection: {}",
        error.reason()
    );
    assert!(fixture.identity.material().is_none());
    fixture.relay.select(Fault::Pass);
    fixture.renew().await;
    fixture.stop().await;
}
