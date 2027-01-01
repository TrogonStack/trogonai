//! The membership-backed role reader over a real `PROJECT_MEMBERSHIPS` bucket,
//! seeded in the shape the policy plane's projector writes.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::time::Duration;

use async_nats::jetstream::{self, kv};
use trogon_connector_control::admin::{AdminAction, AdminContext, AdminNamespace, AdminParent};
use trogon_connector_control::operator_admission::{AuthorityGrant, RoleReader};
use trogon_connector_control::project_roles::{KvProjectRoleReader, ProjectRoleRefresh};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_project_membership_domain::{PROJECT_MEMBERSHIP_BUCKET, membership_key_for};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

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

async fn seed(bucket: &kv::Store, project: &str, who: &str, role: &str) {
    bucket
        .put(membership_key_for(project, who), role.to_owned().into())
        .await
        .unwrap();
}

fn parent(project: &str) -> AdminParent {
    AdminParent::Connection(types::ProjectResourceParent {
        project_id: ProjectId {
            value: project.to_owned(),
        }
        .into(),
    })
}

fn grants(reader: &KvProjectRoleReader, tenant: &str, who: &str, project: &str) -> BTreeSet<AuthorityGrant> {
    let context = AdminContext {
        namespace: AdminNamespace::Tenant(tenant.to_owned()),
        principal: who.to_owned(),
    };
    reader
        .grants(&context, AdminAction::ReadConnection, &parent(project))
        .unwrap()
}

fn admin(tenant: &str, project: &str) -> AuthorityGrant {
    AuthorityGrant::ProjectAdmin {
        tenant: tenant.to_owned(),
        project: project.to_owned(),
    }
}

fn access(tenant: &str, project: &str) -> AuthorityGrant {
    AuthorityGrant::ProjectAccess {
        tenant: tenant.to_owned(),
        project: project.to_owned(),
    }
}

fn slow() -> ProjectRoleRefresh {
    ProjectRoleRefresh::new(Duration::from_secs(30), Duration::from_secs(90)).unwrap()
}

#[tokio::test]
async fn administrator_member_and_missing_memberships_map_to_grants() {
    let fixture = start().await;
    seed(&fixture.bucket, "p1", "alice", "administrator").await;
    seed(&fixture.bucket, "p1", "bob", "member").await;
    seed(&fixture.bucket, "p1", "mallory", "owner").await;
    let reader = KvProjectRoleReader::open(&fixture.js, slow()).await.unwrap();

    assert_eq!(
        grants(&reader, "t1", "alice", "p1"),
        BTreeSet::from([admin("t1", "p1"), access("t1", "p1")])
    );
    assert_eq!(grants(&reader, "t1", "bob", "p1"), BTreeSet::from([access("t1", "p1")]));
    assert!(grants(&reader, "t1", "carol", "p1").is_empty());
    assert!(grants(&reader, "t1", "mallory", "p1").is_empty());
    assert!(grants(&reader, "t1", "alice", "p2").is_empty());
}

#[tokio::test]
async fn a_revoked_membership_stops_granting_after_a_refresh() {
    let fixture = start().await;
    seed(&fixture.bucket, "p1", "alice", "administrator").await;
    seed(&fixture.bucket, "p1", "bob", "member").await;
    let reader = KvProjectRoleReader::open(&fixture.js, slow()).await.unwrap();
    assert!(!grants(&reader, "t1", "alice", "p1").is_empty());
    assert!(!grants(&reader, "t1", "bob", "p1").is_empty());

    fixture.bucket.delete(membership_key_for("p1", "alice")).await.unwrap();
    fixture.bucket.purge(membership_key_for("p1", "bob")).await.unwrap();
    reader.refresh_now().await.unwrap();

    assert!(grants(&reader, "t1", "alice", "p1").is_empty());
    assert!(grants(&reader, "t1", "bob", "p1").is_empty());
}

#[tokio::test]
async fn a_demotion_is_seen_by_the_background_refresh() {
    let fixture = start().await;
    seed(&fixture.bucket, "p1", "alice", "administrator").await;
    let fast = ProjectRoleRefresh::new(Duration::from_millis(50), Duration::from_secs(5)).unwrap();
    let reader = KvProjectRoleReader::open(&fixture.js, fast).await.unwrap();
    assert!(grants(&reader, "t1", "alice", "p1").contains(&admin("t1", "p1")));

    seed(&fixture.bucket, "p1", "alice", "member").await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if grants(&reader, "t1", "alice", "p1") == BTreeSet::from([access("t1", "p1")]) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "demotion never became visible");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_missing_bucket_is_an_error_not_an_empty_membership() {
    let server = JetStreamTestServer::start().await;
    let js = jetstream::new(server.client().await);
    assert!(KvProjectRoleReader::open(&js, slow()).await.is_err());
}
