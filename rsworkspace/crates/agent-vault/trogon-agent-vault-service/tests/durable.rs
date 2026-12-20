//! The service over a real JetStream server, with nothing shared between
//! instances but NATS: a restarted service sees prior items and finishes
//! pending work, and two processor instances record one outcome per attempt.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use support::*;
use trogon_agent_vault_domain::domain::ProfileId;
use trogon_agent_vault_service::fake_processors::FakeProcessors;
use trogon_agent_vault_service::kv_profiles::KvProfileStore;
use trogon_agent_vault_service::memory::InMemoryPorts;
use trogon_agent_vault_service::ports::{Profile, ProfileStore};
use trogon_agent_vault_service::service::AgentVaultService;
use trogon_agent_vault_service::subjects::AgentVaultSubjects;
use trogon_agent_vault_service::topology::{self, AgentVaultTopology};
use trogon_decider_nats::JetStreamStore;
use trogon_nats::test_support::JetStreamTestServer;

type Following = AgentVaultService<JetStreamStore<AgentVaultSubjects>>;

async fn start() -> (JetStreamTestServer, async_nats::jetstream::Context, AgentVaultTopology) {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = async_nats::jetstream::new(server.client().await);
    let provisioned = topology::open(&js).await.unwrap();
    (server, js, provisioned)
}

/// A fresh service that knows nothing but the events stream.
fn instance(js: &async_nats::jetstream::Context, topology: &AgentVaultTopology, ports: &InMemoryPorts) -> Following {
    let store = JetStreamStore::builder(js.clone(), topology.events.clone(), topology.snapshots.clone())
        .with_subject_resolver(AgentVaultSubjects::new().unwrap());
    AgentVaultService::following(store, ports.ports(), topology.events.clone())
}

async fn drain(service: &Following, fakes: &FakeProcessors) {
    let processors = fakes.processors();
    for _ in 0..8 {
        let report = service.run_processors_once(&processors).await;
        if report.items + report.attempts + report.swept == 0 {
            break;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_service_sees_prior_items_and_finishes_pending_work() {
    let (_server, js, topology) = start().await;
    let ports = InMemoryPorts::new();
    let alice = person("alice");
    let bot = agent("bot");

    let first = instance(&js, &topology, &ports);
    let vault = first.open_vault(&alice, PROJECT).await.unwrap().to_string();
    let item = first
        .add_login(&alice, login(&vault, "example.com", "hunter2-password"))
        .await
        .unwrap()
        .to_string();
    first.grant_use(&alice, &vault, &item, "bot").await.unwrap();
    let attempt = first
        .request_use(&bot, &vault, &item, "session-1", None)
        .await
        .unwrap()
        .to_string();
    drop(first);

    // A new process: nothing in memory, no processor ever ran.
    let second = instance(&js, &topology, &ports);
    let counts = second
        .vault_summary(&alice, &vault)
        .await
        .unwrap()
        .counts
        .into_option()
        .unwrap_or_default();
    assert_eq!(counts.all, 1);
    assert_eq!(second.get_attempt(&bot, &attempt).await.unwrap().status, "started");

    let fakes = FakeProcessors::new();
    drain(&second, &fakes).await;
    assert_eq!(second.get_attempt(&bot, &attempt).await.unwrap().status, "succeeded");
    assert_eq!(fakes.trusted_fill.sign_in_calls(), 1);

    // A third instance finds the work done and does it no more.
    let third = instance(&js, &topology, &ports);
    let later = FakeProcessors::new();
    drain(&third, &later).await;
    assert_eq!(later.trusted_fill.sign_in_calls(), 0);
    assert_eq!(third.get_attempt(&bot, &attempt).await.unwrap().status, "succeeded");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_processor_instances_record_one_outcome_per_attempt() {
    let (_server, js, topology) = start().await;
    let ports = InMemoryPorts::new();
    let alice = person("alice");
    let bot = agent("bot");

    let front = instance(&js, &topology, &ports);
    let vault = front.open_vault(&alice, PROJECT).await.unwrap().to_string();
    let item = front
        .add_login(&alice, login(&vault, "example.com", "hunter2-password"))
        .await
        .unwrap()
        .to_string();
    front.grant_use(&alice, &vault, &item, "bot").await.unwrap();
    let mut attempts = Vec::new();
    for n in 0..6 {
        attempts.push(
            front
                .request_use(&bot, &vault, &item, &format!("session-{n}"), None)
                .await
                .unwrap()
                .to_string(),
        );
    }

    let (one, two) = (instance(&js, &topology, &ports), instance(&js, &topology, &ports));
    let (fakes_one, fakes_two) = (FakeProcessors::new(), FakeProcessors::new());
    tokio::join!(drain(&one, &fakes_one), drain(&two, &fakes_two));

    for attempt in &attempts {
        let seen = front.get_attempt(&bot, attempt).await.unwrap();
        assert_eq!(seen.status, "succeeded", "{seen:?}");
    }
    // The append precondition keeps the record to one outcome per attempt. An
    // external call can still run twice when both instances read an attempt
    // as started before either appends, so the count is a floor, not exact.
    let calls = fakes_one.trusted_fill.sign_in_calls() + fakes_two.trusted_fill.sign_in_calls();
    assert!(calls >= attempts.len(), "{calls} calls for {} attempts", attempts.len());
}

#[tokio::test]
async fn the_profile_bucket_keeps_profiles_across_handles() {
    let (_server, _js, topology) = start().await;
    let id = ProfileId::parse("profile-1").unwrap();
    let writer = KvProfileStore::new(topology.profiles.clone());
    let login = Profile::Login {
        username: "alice@example.com".to_owned(),
        display_label: Some("Work".to_owned()),
    };
    assert!(writer.get(&id).await.unwrap().is_none());
    writer.put(&id, login.clone()).await.unwrap();
    let reader = KvProfileStore::new(topology.profiles.clone());
    assert!(reader.get(&id).await.unwrap() == Some(login));
    writer.delete(&id).await.unwrap();
    assert!(reader.get(&id).await.unwrap().is_none());
}
