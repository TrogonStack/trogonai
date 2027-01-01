//! The membership service over a real JetStream server: commands through the
//! protobuf codec, the refusals the decider and the authorizer make, and the
//! `PROJECT_MEMBERSHIPS` bucket the projector keeps in the shape the Agent
//! Vault service reads.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::Duration;

use async_nats::jetstream::{self, kv};
use buffa::Message as _;
use bytes::Bytes;
use tokio_util::sync::CancellationToken;
use trogon_decider_nats::JetStreamStore;
use trogon_decider_nats_server::find_detail;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_project_membership_domain::{PrincipalId, ProjectId, ProjectRole};
use trogon_project_membership_service::constants::{PROJECT_MEMBERSHIP_BUCKET, PROJECTOR_CHECKPOINT_BUCKET};
use trogon_project_membership_service::projector::{MembershipProjector, membership_key};
use trogon_project_membership_service::service::MembershipService;
use trogon_project_membership_service::subjects::MembershipSubjects;
use trogon_project_membership_service::{host, serve, topology};
use trogonai_base_proto::google::rpc::{Code, ErrorInfo, Status};
use trogonai_project_memberships_proto::service_v1alpha1 as proto;
use trogonai_project_memberships_proto::{ProjectMembershipRequestCase, v1alpha1};

const WAIT: Duration = Duration::from_secs(20);
const PROJECT: &str = "proj.1";

fn subject(kind: &str, id: &str) -> String {
    format!("project_membership.{kind}.{id}.ProjectMembershipService.Execute")
}

struct Running {
    _server: JetStreamTestServer,
    nats: async_nats::Client,
    js: jetstream::Context,
    stop: CancellationToken,
    done: tokio::task::JoinHandle<()>,
}

impl Running {
    async fn start() -> Self {
        let server = JetStreamTestServer::start_with_atomic_batches().await;
        let nats = server.client().await;
        let js = jetstream::new(nats.clone());
        let provisioned = topology::open(&js).await.unwrap();
        let store = JetStreamStore::builder(js.clone(), provisioned.events.clone(), provisioned.snapshots)
            .with_subject_resolver(MembershipSubjects::new().unwrap());
        let projector = MembershipProjector::new(provisioned.events, provisioned.checkpoints, provisioned.memberships);
        let service = MembershipService::new(store, projector);
        let bound = serve::MembershipServer::bind(nats.clone(), host::execute_dispatcher(&service).unwrap())
            .await
            .unwrap();
        let stop = CancellationToken::new();
        let shutdown = stop.clone();
        let done = tokio::spawn(async move { bound.run(shutdown.cancelled_owned()).await });
        Self {
            _server: server,
            nats,
            js,
            stop,
            done,
        }
    }

    async fn call(&self, subject: String, command: ProjectMembershipRequestCase) -> Vec<u8> {
        let request = proto::ProjectMembershipRequest { command: Some(command) };
        tokio::time::timeout(WAIT, self.nats.request(subject, Bytes::from(request.encode_to_vec())))
            .await
            .expect("the service answered in time")
            .unwrap()
            .payload
            .to_vec()
    }

    async fn establish(&self, admin: &str) -> Vec<u8> {
        self.call(
            subject("service", "creator-applier"),
            ProjectMembershipRequestCase::EstablishMembership(Box::new(proto::EstablishProjectMembershipRequest {
                project_id: PROJECT.to_owned(),
                administrator_principal_id: admin.to_owned(),
            })),
        )
        .await
    }

    async fn grant(&self, by: &str, principal: &str, role: v1alpha1::ProjectRole) -> Vec<u8> {
        self.call(
            subject("person", by),
            ProjectMembershipRequestCase::GrantRole(Box::new(proto::GrantProjectRoleRequest {
                project_id: PROJECT.to_owned(),
                principal_id: principal.to_owned(),
                role: role.into(),
            })),
        )
        .await
    }

    async fn revoke(&self, by: &str, principal: &str) -> Vec<u8> {
        self.call(
            subject("person", by),
            ProjectMembershipRequestCase::RevokeRole(Box::new(proto::RevokeProjectRoleRequest {
                project_id: PROJECT.to_owned(),
                principal_id: principal.to_owned(),
            })),
        )
        .await
    }

    async fn bucket(&self) -> kv::Store {
        self.js.get_key_value(PROJECT_MEMBERSHIP_BUCKET).await.unwrap()
    }

    async fn role_of(&self, principal: &str) -> Option<String> {
        let key = membership_key(
            &ProjectId::parse(PROJECT).unwrap(),
            &PrincipalId::parse(principal).unwrap(),
        );
        self.bucket()
            .await
            .entry(key)
            .await
            .unwrap()
            .filter(|entry| entry.operation == kv::Operation::Put)
            .map(|entry| String::from_utf8(entry.value.to_vec()).unwrap())
    }

    async fn stop(self) {
        self.stop.cancel();
        self.done.await.unwrap();
    }
}

fn accepted(bytes: &[u8]) -> proto::ProjectMembershipAccepted {
    proto::ProjectMembershipAccepted::decode_from_slice(bytes).expect("an accepted reply")
}

fn refusal(bytes: &[u8]) -> (i32, String) {
    let status = Status::decode_from_slice(bytes).expect("a status");
    let info = find_detail::<ErrorInfo>(&status).expect("an ErrorInfo");
    (status.code, info.reason.clone())
}

#[tokio::test]
async fn provisioning_creates_every_bucket_and_is_repeatable() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = jetstream::new(server.client().await);
    topology::open(&js).await.unwrap();
    topology::open(&js).await.unwrap();
    let mut events = js.get_stream("PROJECT_MEMBERSHIP_EVENTS").await.unwrap();
    let info = events.info().await.unwrap();
    assert!(info.config.allow_atomic_publish && info.config.deny_delete && info.config.deny_purge);
    js.get_key_value(PROJECT_MEMBERSHIP_BUCKET).await.unwrap();
    js.get_key_value(PROJECTOR_CHECKPOINT_BUCKET).await.unwrap();
}

#[tokio::test]
async fn establish_grant_and_revoke_reach_the_bucket_in_the_vault_format() {
    let running = Running::start().await;

    assert_eq!(
        accepted(&running.establish("alice").await).project_id.as_deref(),
        Some(PROJECT)
    );
    assert_eq!(running.role_of("alice").await.as_deref(), Some("administrator"));

    accepted(
        &running
            .grant("alice", "bob", v1alpha1::ProjectRole::PROJECT_ROLE_MEMBER)
            .await,
    );
    assert_eq!(running.role_of("bob").await.as_deref(), Some("member"));

    accepted(
        &running
            .grant("alice", "bob", v1alpha1::ProjectRole::PROJECT_ROLE_ADMINISTRATOR)
            .await,
    );
    assert_eq!(running.role_of("bob").await.as_deref(), Some("administrator"));

    accepted(&running.revoke("alice", "bob").await);
    assert_eq!(running.role_of("bob").await, None);
    // The revoke leaves a delete marker, not a put, which is what the vault reads as "no".
    let key = membership_key(&ProjectId::parse(PROJECT).unwrap(), &PrincipalId::parse("bob").unwrap());
    let entry = running.bucket().await.entry(key).await.unwrap().expect("a marker");
    assert_eq!(entry.operation, kv::Operation::Delete);

    running.stop().await;
}

#[tokio::test]
async fn the_decider_and_the_authorizer_refuse_what_they_must() {
    let running = Running::start().await;

    // Nothing is established yet.
    let (code, reason) = refusal(
        &running
            .grant("alice", "bob", v1alpha1::ProjectRole::PROJECT_ROLE_MEMBER)
            .await,
    );
    assert_eq!(
        (code, reason.as_str()),
        (Code::FAILED_PRECONDITION as i32, "MEMBERSHIP_NOT_ESTABLISHED")
    );

    accepted(&running.establish("alice").await);

    // A second establishment is refused.
    let (_, reason) = refusal(&running.establish("mallory").await);
    assert_eq!(reason, "MEMBERSHIP_ALREADY_ESTABLISHED");

    // A person cannot establish: only the service can.
    let denied = running
        .call(
            subject("person", "mallory"),
            ProjectMembershipRequestCase::EstablishMembership(Box::new(proto::EstablishProjectMembershipRequest {
                project_id: "proj.other".to_owned(),
                administrator_principal_id: "mallory".to_owned(),
            })),
        )
        .await;
    let (code, reason) = refusal(&denied);
    assert_eq!(
        (code, reason.as_str()),
        (Code::PERMISSION_DENIED as i32, "PRINCIPAL_UNAUTHORIZED")
    );

    // A stranger cannot grant themselves anything.
    let (_, reason) = refusal(
        &running
            .grant("mallory", "mallory", v1alpha1::ProjectRole::PROJECT_ROLE_ADMINISTRATOR)
            .await,
    );
    assert_eq!(reason, "NOT_PROJECT_ADMINISTRATOR");
    assert_eq!(running.role_of("mallory").await, None);

    // A member cannot revoke an administrator.
    accepted(
        &running
            .grant("alice", "bob", v1alpha1::ProjectRole::PROJECT_ROLE_MEMBER)
            .await,
    );
    let (_, reason) = refusal(&running.revoke("bob", "alice").await);
    assert_eq!(reason, "NOT_PROJECT_ADMINISTRATOR");
    assert_eq!(running.role_of("alice").await.as_deref(), Some("administrator"));

    // The last administrator can be neither revoked nor demoted.
    let (_, reason) = refusal(&running.revoke("alice", "alice").await);
    assert_eq!(reason, "LAST_ADMINISTRATOR");
    let (_, reason) = refusal(
        &running
            .grant("alice", "alice", v1alpha1::ProjectRole::PROJECT_ROLE_MEMBER)
            .await,
    );
    assert_eq!(reason, "LAST_ADMINISTRATOR");
    assert_eq!(running.role_of("alice").await.as_deref(), Some("administrator"));

    // An unreadable payload is an invalid request.
    let garbage = running
        .nats
        .request(subject("person", "alice"), Bytes::from_static(&[0xff, 0xff]))
        .await
        .unwrap();
    assert!(!garbage.payload.is_empty());

    running.stop().await;
}

#[tokio::test]
async fn a_restarted_projector_resumes_from_its_checkpoint() {
    let running = Running::start().await;
    accepted(&running.establish("alice").await);
    accepted(
        &running
            .grant("alice", "bob", v1alpha1::ProjectRole::PROJECT_ROLE_MEMBER)
            .await,
    );

    // A fresh projector over the same checkpoint bucket has nothing to apply.
    let provisioned = topology::open(&running.js).await.unwrap();
    let fresh = MembershipProjector::new(
        provisioned.events.clone(),
        provisioned.checkpoints.clone(),
        provisioned.memberships.clone(),
    );
    assert_eq!(fresh.catch_up().await.unwrap().events_applied, 0);

    // With the checkpoint gone, it replays from the first event and the bucket
    // converges to the same state (applying is idempotent).
    provisioned.checkpoints.purge("projector").await.unwrap();
    let replayed = MembershipProjector::new(provisioned.events, provisioned.checkpoints, provisioned.memberships);
    assert_eq!(replayed.catch_up().await.unwrap().events_applied, 2);
    assert_eq!(running.role_of("alice").await.as_deref(), Some("administrator"));
    assert_eq!(running.role_of("bob").await.as_deref(), Some("member"));

    running.stop().await;
}

#[test]
fn the_role_text_is_what_the_vault_matches() {
    assert_eq!(ProjectRole::Administrator.as_str(), "administrator");
}
