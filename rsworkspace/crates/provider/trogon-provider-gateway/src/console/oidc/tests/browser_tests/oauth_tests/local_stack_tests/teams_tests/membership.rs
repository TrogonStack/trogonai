//! The production project-membership service over the test NATS client: establish
//! shop, grant the Console principals, and revoke through the fixture administrator.

use tokio_util::sync::CancellationToken;
use trogon_decider_nats::JetStreamStore;
use trogon_project_membership_service::client::{self, GrantedRole, Operation, Outcome};
use trogon_project_membership_service::projector::MembershipProjector;
use trogon_project_membership_service::service::MembershipService;
use trogon_project_membership_service::subjects::MembershipSubjects;
use trogon_project_membership_service::{host, serve, topology};

const PROJECT: &str = "shop";
const SERVICE: &str = "creator-applier";

pub(super) struct Membership {
    nats: async_nats::Client,
    administrator: String,
    person: String,
    stop: CancellationToken,
    done: tokio::task::JoinHandle<()>,
}

impl Membership {
    pub(super) async fn start(client: async_nats::Client, administrator: String, person: &str, member: &str) -> Self {
        let js = async_nats::jetstream::new(client.clone());
        let provisioned = topology::open(&js).await.unwrap();
        let store = JetStreamStore::builder(js, provisioned.events.clone(), provisioned.snapshots)
            .with_subject_resolver(MembershipSubjects::new().unwrap());
        let projector = MembershipProjector::new(provisioned.events, provisioned.checkpoints, provisioned.memberships);
        let service = MembershipService::new(store, projector);
        let bound = serve::MembershipServer::bind(client.clone(), host::execute_dispatcher(&service).unwrap())
            .await
            .unwrap();
        let stop = CancellationToken::new();
        let shutdown = stop.clone();
        let done = tokio::spawn(async move { bound.run(shutdown.cancelled_owned()).await });

        let established = client::send(
            &client,
            Operation::Establish {
                project: PROJECT.to_owned(),
                administrator: administrator.clone(),
                service_principal: SERVICE.to_owned(),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            established,
            Outcome::Established {
                project: PROJECT.to_owned()
            }
        );

        for (principal, role) in [(person, GrantedRole::Administrator), (member, GrantedRole::Member)] {
            let granted = client::send(
                &client,
                Operation::Grant {
                    project: PROJECT.to_owned(),
                    principal: principal.to_owned(),
                    role,
                    acting_administrator: administrator.clone(),
                },
            )
            .await
            .unwrap();
            assert_eq!(
                granted,
                Outcome::Granted {
                    project: PROJECT.to_owned()
                }
            );
        }

        let refused = client::send(
            &client,
            Operation::Revoke {
                project: PROJECT.to_owned(),
                principal: person.to_owned(),
                acting_administrator: member.to_owned(),
            },
        )
        .await
        .unwrap();
        assert!(matches!(refused, Outcome::Refused { reason, .. } if reason == "NOT_PROJECT_ADMINISTRATOR"));

        Self {
            nats: client,
            administrator,
            person: person.to_owned(),
            stop,
            done,
        }
    }

    pub(super) async fn revoke(&self) {
        let revoked = client::send(
            &self.nats,
            Operation::Revoke {
                project: PROJECT.to_owned(),
                principal: self.person.clone(),
                acting_administrator: self.administrator.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            revoked,
            Outcome::Revoked {
                project: PROJECT.to_owned()
            }
        );
    }

    pub(super) async fn stop(self) {
        self.stop.cancel();
        self.done.await.unwrap();
    }
}
