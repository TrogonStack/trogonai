//! The operator path: the client the `establish`, `grant` and `revoke`
//! subcommands run, against a served endpoint over a real JetStream server.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use tokio_util::sync::CancellationToken;
use trogon_decider_nats::JetStreamStore;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_project_membership_domain::{PrincipalId, ProjectId};
use trogon_project_membership_service::client::{self, GrantedRole, Operation, Outcome};
use trogon_project_membership_service::constants::PROJECT_MEMBERSHIP_BUCKET;
use trogon_project_membership_service::projector::{MembershipProjector, membership_key};
use trogon_project_membership_service::service::MembershipService;
use trogon_project_membership_service::subjects::MembershipSubjects;
use trogon_project_membership_service::{host, serve, topology};

const PROJECT: &str = "proj.1";

fn establish(administrator: &str, service: &str) -> Operation {
    Operation::Establish {
        project: PROJECT.to_owned(),
        administrator: administrator.to_owned(),
        service_principal: service.to_owned(),
    }
}

#[tokio::test]
async fn establish_writes_the_bucket_key_and_a_repeat_is_already_established() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let nats = server.client().await;
    let js = async_nats::jetstream::new(nats.clone());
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

    let key = membership_key(
        &ProjectId::parse(PROJECT).unwrap(),
        &PrincipalId::parse("alice").unwrap(),
    );
    let bucket = js.get_key_value(PROJECT_MEMBERSHIP_BUCKET).await.unwrap();
    assert!(bucket.entry(key.clone()).await.unwrap().is_none());

    let first = client::send(&nats, establish("alice", "creator-applier"))
        .await
        .unwrap();
    assert_eq!(
        first,
        Outcome::Established {
            project: PROJECT.to_owned()
        }
    );
    let entry = bucket.entry(key).await.unwrap().expect("the membership key appeared");
    assert_eq!(entry.value.as_ref(), b"administrator");

    let second = client::send(&nats, establish("mallory", "creator-applier"))
        .await
        .unwrap();
    assert_eq!(
        second,
        Outcome::AlreadyEstablished {
            project: PROJECT.to_owned()
        }
    );
    assert!(second.is_success());

    // Grant and revoke reuse the same path as an acting administrator.
    let grant = Operation::Grant {
        project: PROJECT.to_owned(),
        principal: "bob".to_owned(),
        role: GrantedRole::Member,
        acting_administrator: "alice".to_owned(),
    };
    assert_eq!(
        client::send(&nats, grant).await.unwrap(),
        Outcome::Granted {
            project: PROJECT.to_owned()
        }
    );
    let stranger = Operation::Revoke {
        project: PROJECT.to_owned(),
        principal: "bob".to_owned(),
        acting_administrator: "mallory".to_owned(),
    };
    let refused = client::send(&nats, stranger).await.unwrap();
    assert!(
        matches!(&refused, Outcome::Refused { reason, .. } if reason == "NOT_PROJECT_ADMINISTRATOR"),
        "{refused}"
    );
    assert!(!refused.is_success());

    stop.cancel();
    done.await.unwrap();
}
