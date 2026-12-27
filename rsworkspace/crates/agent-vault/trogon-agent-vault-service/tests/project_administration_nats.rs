//! The membership-backed administrator adapter over a real JetStream server,
//! seeded in the shape the policy plane's projection writes, including
//! revocation.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use async_nats::jetstream::{self, kv};
use trogon_agent_vault_domain::domain::{PrincipalId, ProjectId};
use trogon_agent_vault_service::constants::{PROJECT_ADMINISTRATOR_ROLE, PROJECT_MEMBERSHIP_BUCKET};
use trogon_agent_vault_service::kv_project_administration::{KvProjectAdministration, membership_key};
use trogon_agent_vault_service::ports::{PortError, ProjectAdministration};
use trogon_nats::test_support::JetStreamTestServer;

struct Fixture {
    _server: JetStreamTestServer,
    js: jetstream::Context,
    bucket: kv::Store,
}

async fn start() -> Fixture {
    let server = JetStreamTestServer::start().await;
    let js = jetstream::new(server.client().await);
    let bucket = js
        .create_key_value(kv::Config {
            bucket: PROJECT_MEMBERSHIP_BUCKET.to_owned(),
            history: 5,
            ..Default::default()
        })
        .await
        .unwrap();
    Fixture {
        _server: server,
        js,
        bucket,
    }
}

fn project(id: &str) -> ProjectId {
    ProjectId::parse(id).unwrap()
}

fn principal(id: &str) -> PrincipalId {
    PrincipalId::parse(id).unwrap()
}

async fn seed(bucket: &kv::Store, project_id: &str, who: &str, role: &str) {
    bucket
        .put(
            membership_key(&project(project_id), &principal(who)),
            role.to_owned().into(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn only_a_live_administrator_of_the_project_is_one() {
    let fixture = start().await;
    seed(&fixture.bucket, "p1", "alice", PROJECT_ADMINISTRATOR_ROLE).await;
    seed(&fixture.bucket, "p1", "bob", "member").await;
    seed(&fixture.bucket, "p2", "carol", PROJECT_ADMINISTRATOR_ROLE).await;
    let admins = KvProjectAdministration::open(&fixture.js).await.unwrap();

    assert!(
        admins
            .is_administrator(&project("p1"), &principal("alice"))
            .await
            .unwrap()
    );
    assert!(
        !admins
            .is_administrator(&project("p1"), &principal("bob"))
            .await
            .unwrap()
    );
    assert!(
        !admins
            .is_administrator(&project("p1"), &principal("carol"))
            .await
            .unwrap()
    );
    assert!(
        !admins
            .is_administrator(&project("p2"), &principal("alice"))
            .await
            .unwrap()
    );
    assert!(
        admins
            .is_administrator(&project("p2"), &principal("carol"))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn an_administrator_who_is_removed_stops_being_one() {
    let fixture = start().await;
    seed(&fixture.bucket, "p1", "alice", PROJECT_ADMINISTRATOR_ROLE).await;
    seed(&fixture.bucket, "p1", "bob", PROJECT_ADMINISTRATOR_ROLE).await;
    let admins = KvProjectAdministration::open(&fixture.js).await.unwrap();
    let (alice, bob, p1) = (principal("alice"), principal("bob"), project("p1"));
    assert!(admins.is_administrator(&p1, &alice).await.unwrap());
    assert!(admins.is_administrator(&p1, &bob).await.unwrap());

    fixture.bucket.delete(membership_key(&p1, &alice)).await.unwrap();
    fixture.bucket.purge(membership_key(&p1, &bob)).await.unwrap();

    assert!(!admins.is_administrator(&p1, &alice).await.unwrap());
    assert!(!admins.is_administrator(&p1, &bob).await.unwrap());
}

#[tokio::test]
async fn a_demotion_and_a_later_restoration_are_both_seen_at_once() {
    let fixture = start().await;
    let admins = KvProjectAdministration::open(&fixture.js).await.unwrap();
    let (alice, p1) = (principal("alice"), project("p1"));
    seed(&fixture.bucket, "p1", "alice", PROJECT_ADMINISTRATOR_ROLE).await;
    assert!(admins.is_administrator(&p1, &alice).await.unwrap());
    seed(&fixture.bucket, "p1", "alice", "member").await;
    assert!(!admins.is_administrator(&p1, &alice).await.unwrap());
    seed(&fixture.bucket, "p1", "alice", PROJECT_ADMINISTRATOR_ROLE).await;
    assert!(admins.is_administrator(&p1, &alice).await.unwrap());
}

#[tokio::test]
async fn ids_that_would_collide_as_plain_keys_stay_distinct() {
    let fixture = start().await;
    seed(&fixture.bucket, "a.b", "c", PROJECT_ADMINISTRATOR_ROLE).await;
    let admins = KvProjectAdministration::open(&fixture.js).await.unwrap();
    assert!(admins.is_administrator(&project("a.b"), &principal("c")).await.unwrap());
    assert!(!admins.is_administrator(&project("a"), &principal("b.c")).await.unwrap());
}

#[tokio::test]
async fn a_missing_bucket_is_an_error_not_an_empty_membership() {
    let server = JetStreamTestServer::start().await;
    let js = jetstream::new(server.client().await);
    match KvProjectAdministration::open(&js).await {
        Err(PortError::Unavailable(_)) => {}
        Err(other) => panic!("unexpected error: {other}"),
        Ok(_) => panic!("opening a bucket that does not exist must fail"),
    }
}
