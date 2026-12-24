//! A project host fixture writes the existing project history contract. The
//! follower, membership endpoint, checkpoints and KV use real JetStream.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use async_nats::{Client, HeaderMap, jetstream};
use buffa::{Message as _, MessageName as _};
use tokio_util::sync::CancellationToken;
use trogon_decider_nats::{JetStreamStore, TROGON_EVENT_HEADER_PREFIX, TROGON_EVENT_TYPE};
use trogon_decider_nats_server::event_actor::actor_headers;
use trogon_decider_runtime::{CommandPrincipal, Headers, PrincipalId, PrincipalKind};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_project_membership_service::client::{self, GrantedRole, Operation};
use trogon_project_membership_service::project_creation::ProjectCreationProjector;
use trogon_project_membership_service::projector::MembershipProjector;
use trogon_project_membership_service::service::MembershipService;
use trogon_project_membership_service::subjects::{MembershipSubjects, hex};
use trogon_project_membership_service::{host, serve, topology};
use trogonai_proto::project_memberships::projects_v1alpha1::{
    ProjectAccessPreset, ProjectCreated, ProjectEvent, project_event::Event,
};

const STREAM: &str = "PROJECT_HISTORY";
const PREFIX: &str = "project-history";
const TENANT: &str = "tenant";
const SERVICE: &str = "creator-applier";

async fn open(nats: &Client) -> anyhow::Result<ProjectCreationProjector> {
    ProjectCreationProjector::open(nats.clone(), TENANT, STREAM, PREFIX, SERVICE).await
}

fn history() -> jetstream::stream::Config {
    jetstream::stream::Config {
        name: STREAM.to_owned(),
        subjects: vec![format!("{PREFIX}.>")],
        deny_delete: true,
        deny_purge: true,
        allow_atomic_publish: true,
        ..Default::default()
    }
}

fn actor(kind: PrincipalKind) -> Headers {
    actor_headers(&CommandPrincipal::new(kind, PrincipalId::new("alice").unwrap())).unwrap()
}

async fn create(js: &jetstream::Context, id: u64, tenant: &str, subject_project: &str, project: &str, actor: Headers) {
    let mut created = ProjectCreated {
        initial_access_preset: ProjectAccessPreset::MembersOnly.into(),
        ..Default::default()
    };
    created.project_id.get_or_insert_default().value = project.to_owned();
    created.parent.get_or_insert_default().value = "workspace".to_owned();
    let event = ProjectEvent {
        event: Some(Event::ProjectCreated(Box::new(created))),
    };
    let mut headers = HeaderMap::new();
    headers.insert("Nats-Msg-Id", format!("00000000-0000-7000-8000-{id:012}"));
    headers.insert(TROGON_EVENT_TYPE, ProjectEvent::FULL_NAME);
    for (name, value) in actor.iter() {
        headers.insert(format!("{TROGON_EVENT_HEADER_PREFIX}{}", name.as_str()), value.as_str());
    }
    js.publish_with_headers(
        format!("{PREFIX}.{}.{}", hex(tenant), hex(subject_project)),
        headers,
        event.encode_to_vec().into(),
    )
    .await
    .unwrap()
    .await
    .unwrap();
}

async fn foreign_record(js: &jetstream::Context, id: u64, tenant: &str, subject_project: &str) {
    let mut headers = HeaderMap::new();
    headers.insert("Nats-Msg-Id", format!("00000000-0000-7000-8000-{id:012}"));
    headers.insert(TROGON_EVENT_TYPE, "foreign.event");
    js.publish_with_headers(
        format!("{PREFIX}.{}.{}", hex(tenant), hex(subject_project)),
        headers,
        b"owned by another projector".to_vec().into(),
    )
    .await
    .unwrap()
    .await
    .unwrap();
}

fn key(project: &str, person: &str) -> String {
    format!("{}.{}", hex(project), hex(person))
}

#[tokio::test]
async fn only_the_original_person_creator_establishes_membership_and_replay_never_restores_a_revocation() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let nats = server.client().await;
    let js = jetstream::new(nats.clone());
    let provisioned = topology::open(&js).await.unwrap();
    let memberships = provisioned.memberships.clone();
    let checkpoints = provisioned.checkpoints.clone();
    js.create_stream(history()).await.unwrap();
    let mut follower = open(&nats).await.unwrap();
    create(
        &js,
        1,
        TENANT,
        "legacy",
        "legacy",
        Headers::from_entries([("actor", "person.alice")]).unwrap(),
    )
    .await;
    create(&js, 2, TENANT, "legacy", "legacy", actor(PrincipalKind::Person)).await;
    create(&js, 3, TENANT, "agent", "agent", actor(PrincipalKind::Agent)).await;
    create(&js, 4, TENANT, "service", "service", actor(PrincipalKind::Service)).await;
    create(&js, 5, "other", "foreign", "foreign", actor(PrincipalKind::Person)).await;
    assert_eq!(follower.catch_up().await.unwrap().checkpoint.as_u64(), 5);

    create(&js, 6, TENANT, "proj.1", "proj.1", actor(PrincipalKind::Person)).await;
    // No membership endpoint yet. This event must be retried on restart.
    assert!(follower.catch_up().await.is_err());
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
    let mut resumed = open(&nats).await.unwrap();
    assert_eq!(resumed.catch_up().await.unwrap().events_applied, 1);
    assert_eq!(
        memberships.get(key("proj.1", "alice")).await.unwrap().unwrap().as_ref(),
        b"administrator"
    );
    assert_eq!(open(&nats).await.unwrap().catch_up().await.unwrap().events_applied, 0);

    for operation in [
        Operation::Grant {
            project: "proj.1".to_owned(),
            principal: "bob".to_owned(),
            role: GrantedRole::Administrator,
            acting_administrator: "alice".to_owned(),
        },
        Operation::Revoke {
            project: "proj.1".to_owned(),
            principal: "alice".to_owned(),
            acting_administrator: "bob".to_owned(),
        },
    ] {
        assert!(client::send(&nats, operation).await.unwrap().is_success());
    }
    checkpoints
        .delete(format!("projects.{}.{}.{}", hex(STREAM), hex(PREFIX), hex(TENANT)))
        .await
        .unwrap();
    assert_eq!(resumed.catch_up().await.unwrap().events_applied, 6);
    for project in ["proj.1", "legacy", "agent", "service", "foreign"] {
        assert!(memberships.get(key(project, "alice")).await.unwrap().is_none());
    }
    assert_eq!(
        memberships.get(key("proj.1", "bob")).await.unwrap().unwrap().as_ref(),
        b"administrator"
    );
    create(&js, 7, TENANT, "source", "target", actor(PrincipalKind::Person)).await;
    assert!(resumed.catch_up().await.is_err());
    assert!(memberships.get(key("target", "alice")).await.unwrap().is_none());
    stop.cancel();
    done.await.unwrap();
}

#[tokio::test]
async fn foreign_records_do_not_wedge_the_project_creation_checkpoint() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let nats = server.client().await;
    let js = jetstream::new(nats.clone());
    topology::open(&js).await.unwrap();
    js.create_stream(history()).await.unwrap();
    let mut follower = open(&nats).await.unwrap();

    foreign_record(&js, 1, TENANT, "project").await;
    create(&js, 2, TENANT, "project", "project", actor(PrincipalKind::Person)).await;

    let outcome = follower.catch_up().await.unwrap();
    assert_eq!(outcome.checkpoint.as_u64(), 2);
    assert_eq!(outcome.events_applied, 2);
}

#[tokio::test]
async fn the_follower_never_creates_or_relaxes_its_history() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let nats = server.client().await;
    let js = jetstream::new(nats.clone());
    topology::open(&js).await.unwrap();
    assert!(open(&nats).await.is_err());
    js.create_stream(jetstream::stream::Config {
        deny_delete: false,
        ..history()
    })
    .await
    .unwrap();
    assert!(open(&nats).await.is_err());
    js.update_stream(history()).await.unwrap();
    assert!(
        ProjectCreationProjector::open(nats.clone(), TENANT, STREAM, "unrelated", SERVICE)
            .await
            .is_err()
    );
    let mut follower = open(&nats).await.unwrap();
    let invalid = Headers::from_entries([("command-actor", "person.bad.id")]).unwrap();
    create(&js, 1, TENANT, "project", "project", invalid).await;
    assert!(matches!(
        follower.catch_up().await,
        Err(trogon_decider_nats::projector::CatchUpError::Apply {
            source: trogon_project_membership_service::project_creation::ApplyError::Actor(_),
            ..
        })
    ));
}
