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

/// Like [`instance`], saving the projection after every catch-up that applied events.
fn saving_instance(
    js: &async_nats::jetstream::Context,
    topology: &AgentVaultTopology,
    ports: &InMemoryPorts,
) -> Following {
    let store = JetStreamStore::builder(js.clone(), topology.events.clone(), topology.snapshots.clone())
        .with_subject_resolver(AgentVaultSubjects::new().unwrap());
    AgentVaultService::following_with_snapshots(
        store,
        ports.ports(),
        topology.events.clone(),
        topology.projection.clone(),
        1,
    )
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
    // The attempt stream is the claim: the instance whose claim append wins
    // calls the port, the other skips, so each call happens exactly once.
    assert_eq!(
        fakes_one.trusted_fill.sign_in_calls() + fakes_two.trusted_fill.sign_in_calls(),
        attempts.len()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_instances_call_each_card_and_sandbox_port_exactly_once() {
    let (_server, js, topology) = start().await;
    let ports = InMemoryPorts::new();
    let alice = person("alice");
    let bot = agent("bot");

    let front = instance(&js, &topology, &ports);
    let vault = front.open_vault(&alice, PROJECT).await.unwrap().to_string();
    let card_item = front
        .add_payment_card(&alice, support::card(&vault))
        .await
        .unwrap()
        .to_string();
    let env = front
        .add_environment_secret(&alice, env(&vault, "API_TOKEN", "env-secret-value-1"))
        .await
        .unwrap()
        .to_string();
    let (one, two) = (instance(&js, &topology, &ports), instance(&js, &topology, &ports));
    let (fakes_one, fakes_two) = (FakeProcessors::new(), FakeProcessors::new());
    // The card is tokenized, verified and activated by whichever instance wins each claim.
    tokio::join!(drain(&one, &fakes_one), drain(&two, &fakes_two));
    front.grant_use(&alice, &vault, &card_item, "bot").await.unwrap();
    front.grant_use(&alice, &vault, &env, "bot").await.unwrap();
    let mut attempts = Vec::new();
    for n in 0..4 {
        let amount = trogon_agent_vault_service::request::ChargeAmount {
            amount_minor: 100 + n,
            currency: "USD".into(),
        };
        attempts.push(
            front
                .request_use(&bot, &vault, &card_item, &format!("card-{n}"), Some(amount))
                .await
                .unwrap()
                .to_string(),
        );
        attempts.push(
            front
                .request_use(&bot, &vault, &env, &format!("env-{n}"), None)
                .await
                .unwrap()
                .to_string(),
        );
    }
    tokio::join!(drain(&one, &fakes_one), drain(&two, &fakes_two));
    for attempt in &attempts {
        let seen = front.get_attempt(&bot, attempt).await.unwrap();
        assert_eq!(seen.status, "succeeded", "{seen:?}");
    }
    let sum = |f: fn(&FakeProcessors) -> usize| f(&fakes_one) + f(&fakes_two);
    assert_eq!(sum(|f| f.cards.tokenize_calls()), 1);
    assert_eq!(sum(|f| f.cards.verify_calls()), 1);
    assert_eq!(sum(|f| f.cards.charge_calls()), 4);
    assert_eq!(sum(|f| f.sandbox.calls()), 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_service_resumes_from_the_saved_checkpoint() {
    let (_server, js, topology) = start().await;
    let ports = InMemoryPorts::new();
    let alice = person("alice");
    let bot = agent("bot");

    let first = saving_instance(&js, &topology, &ports);
    let vault = first.open_vault(&alice, PROJECT).await.unwrap().to_string();
    let item = first
        .add_login(&alice, login(&vault, "example.com", "hunter2-password"))
        .await
        .unwrap()
        .to_string();
    first.grant_use(&alice, &vault, &item, "bot").await.unwrap();
    let fakes = FakeProcessors::new();
    drain(&first, &fakes).await;
    let total = first.refresh().await.unwrap() + {
        // Everything the first instance applied, counted from a cold start.
        let cold = instance(&js, &topology, &ports);
        cold.refresh().await.unwrap()
    };
    assert!(total > 0);

    // A restart: the saved projection and checkpoint stand in for a replay.
    let second = saving_instance(&js, &topology, &ports);
    let applied = second.refresh().await.unwrap();
    let cold_total = instance(&js, &topology, &ports).refresh().await.unwrap();
    assert!(
        applied < cold_total,
        "resumed with {applied} events, a cold start applies {cold_total}"
    );
    let counts = second
        .vault_summary(&alice, &vault)
        .await
        .unwrap()
        .counts
        .into_option()
        .unwrap_or_default();
    assert_eq!(counts.all, 1);

    // Work done after the save is picked up from the checkpoint onward.
    let attempt = second
        .request_use(&bot, &vault, &item, "session-1", None)
        .await
        .unwrap()
        .to_string();
    let third = saving_instance(&js, &topology, &ports);
    let resumed = third.refresh().await.unwrap();
    let cold_total = instance(&js, &topology, &ports).refresh().await.unwrap();
    assert!(resumed < cold_total, "resumed with {resumed} of {cold_total}");
    assert_eq!(third.get_attempt(&bot, &attempt).await.unwrap().status, "started");
    drain(&third, &fakes).await;
    assert_eq!(third.get_attempt(&bot, &attempt).await.unwrap().status, "succeeded");
    assert_eq!(fakes.trusted_fill.sign_in_calls(), 1);
}

#[tokio::test]
async fn an_unreadable_saved_projection_falls_back_to_a_full_replay() {
    let (_server, js, topology) = start().await;
    let ports = InMemoryPorts::new();
    let alice = person("alice");
    let first = saving_instance(&js, &topology, &ports);
    let vault = first.open_vault(&alice, PROJECT).await.unwrap().to_string();
    first.vault_summary(&alice, &vault).await.unwrap();
    topology
        .projection
        .put("projection", "not a projection".into())
        .await
        .unwrap();
    let second = saving_instance(&js, &topology, &ports);
    assert!(
        second
            .vault_summary(&alice, &vault)
            .await
            .unwrap()
            .counts
            .as_option()
            .is_some()
    );
    assert!(second.refresh().await.unwrap() == 0);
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
