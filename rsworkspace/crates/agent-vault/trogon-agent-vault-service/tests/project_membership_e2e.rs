//! The vault service reading administrators the membership service wrote.
//!
//! A grant through the project membership service makes the vault accept an
//! administrator-only command; a revoke makes it refuse the same command. Both
//! run over one real JetStream server and the real `PROJECT_MEMBERSHIPS`
//! bucket, so the key and role format the projector writes is the one the
//! vault reads.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream;
use buffa::Message as _;
use bytes::Bytes;
use tokio_util::sync::CancellationToken;
use trogon_agent_vault_domain::domain::{PrincipalId as VaultPrincipal, ProjectId as VaultProject};
use trogon_agent_vault_service::kv_project_administration::{KvProjectAdministration, membership_key};
use trogon_agent_vault_service::memory::InMemoryPorts;
use trogon_agent_vault_service::service::AgentVaultService;
use trogon_decider_nats::JetStreamStore;
use trogon_decider_runtime::{CommandPrincipal, InMemoryStore};
use trogon_identity_types::{PrincipalId, PrincipalKind};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_project_membership_service::projector::{MembershipProjector, membership_key as projected_key};
use trogon_project_membership_service::service::MembershipService;
use trogon_project_membership_service::subjects::MembershipSubjects;
use trogon_project_membership_service::{host, serve, topology};
use trogonai_base_proto::google::rpc::Status;
use trogonai_proto::project_memberships::service_v1alpha1 as proto;
use trogonai_proto::project_memberships::{ProjectMembershipRequestCase, v1alpha1};

const PROJECT: &str = "project-1";
const WAIT: Duration = Duration::from_secs(20);

fn person(id: &str) -> CommandPrincipal {
    CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new(id).unwrap())
}

async fn send(nats: &async_nats::Client, subject: String, command: ProjectMembershipRequestCase) {
    let request = proto::ProjectMembershipRequest { command: Some(command) };
    let reply = tokio::time::timeout(WAIT, nats.request(subject, Bytes::from(request.encode_to_vec())))
        .await
        .expect("the membership service answered in time")
        .unwrap();
    assert!(
        proto::ProjectMembershipAccepted::decode_from_slice(&reply.payload).is_ok()
            && Status::decode_from_slice(&reply.payload).map(|s| s.code).unwrap_or(0) == 0,
        "the command was refused"
    );
}

fn subject(kind: &str, id: &str) -> String {
    format!("project_membership.{kind}.{id}.ProjectMembershipService.Execute")
}

#[tokio::test]
async fn a_grant_makes_the_vault_accept_an_administrator_and_a_revoke_makes_it_refuse() {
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

    // The projector and the vault agree on the key.
    assert_eq!(
        projected_key(
            &trogon_project_membership_domain::ProjectId::parse(PROJECT).unwrap(),
            &trogon_project_membership_domain::PrincipalId::parse("bob").unwrap(),
        ),
        membership_key(
            &VaultProject::parse(PROJECT).unwrap(),
            &VaultPrincipal::parse("bob").unwrap()
        )
    );

    // The vault service reads administrators live from the bucket.
    let memory = InMemoryPorts::new();
    let mut ports = memory.ports();
    ports.admins = Arc::new(KvProjectAdministration::open(&js).await.unwrap());
    let vault_service = AgentVaultService::new(InMemoryStore::new(), ports);

    let alice = person("alice");
    let bob = person("bob");
    let vault = vault_service.open_vault(&alice, PROJECT).await.unwrap().to_string();

    // Nobody is an administrator yet, so bob cannot close the vault.
    assert!(vault_service.close_vault(&bob, &vault).await.is_err());

    send(
        &nats,
        subject("service", "creator-applier"),
        ProjectMembershipRequestCase::EstablishMembership(Box::new(proto::EstablishProjectMembershipRequest {
            project_id: PROJECT.to_owned(),
            administrator_principal_id: "alice".to_owned(),
        })),
    )
    .await;
    send(
        &nats,
        subject("person", "alice"),
        ProjectMembershipRequestCase::GrantRole(Box::new(proto::GrantProjectRoleRequest {
            project_id: PROJECT.to_owned(),
            principal_id: "bob".to_owned(),
            role: v1alpha1::ProjectRole::PROJECT_ROLE_ADMINISTRATOR.into(),
        })),
    )
    .await;

    // The grant is visible to the vault: bob, who is not the owner, closes it.
    vault_service
        .close_vault(&bob, &vault)
        .await
        .expect("an administrator closes the empty vault");
    assert!(!vault_service.vault_summary(&alice, &vault).await.unwrap().open);

    // A second vault, a revoke, and the same command is refused.
    let second = vault_service.open_vault(&alice, PROJECT).await.unwrap().to_string();
    send(
        &nats,
        subject("person", "alice"),
        ProjectMembershipRequestCase::RevokeRole(Box::new(proto::RevokeProjectRoleRequest {
            project_id: PROJECT.to_owned(),
            principal_id: "bob".to_owned(),
        })),
    )
    .await;
    assert!(
        vault_service.close_vault(&bob, &second).await.is_err(),
        "a revoked administrator must be refused"
    );
    vault_service.close_vault(&alice, &second).await.unwrap();

    stop.cancel();
    done.await.unwrap();
}
