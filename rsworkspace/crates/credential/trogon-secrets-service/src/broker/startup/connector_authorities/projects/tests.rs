use std::sync::Mutex;

use trogon_connection_audit::relay_journal::protected_relay_stream_config;
use trogon_connector_control::operator_admission::{
    AdmissionFacts, AuthorityFacts, AuthorityGrant, PrincipalFact, ProjectFact, TenantFact,
};
use trogon_decider_runtime::{
    AppendStreamRequest, Event as StreamEvent, EventId, Headers, StreamAppend, StreamPosition, StreamWritePrecondition,
};
use trogon_identity_types::PrincipalKind;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionOwner, ConnectionRef, PersonOwner, PrincipalId, ProjectOwner,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::{
    ProjectAccessPreset, ProjectArchived, ProjectCreated, ProjectUnarchived,
};
use uuid::Uuid;

use super::super::ConnectorAuthorityConfig;
use super::*;
use crate::StaticTenantOwners;
use crate::broker::store::{BrokerStoreConfig, RestoreFence};

async fn open_authority() -> (JetStreamTestServer, NativeProjectStanding) {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let location = provision_projects(&js).await;
    let authority = NativeProjectStanding::open(&js, location, None).await.unwrap();
    (server, authority)
}

async fn provision_projects(js: &Context) -> HistoryLocation {
    js.create_stream(protected_relay_stream_config("PROJECT_HISTORY", "project-history").unwrap())
        .await
        .unwrap();
    js.create_key_value(jetstream::kv::Config {
        bucket: "PROJECT_HISTORY_SNAPSHOTS".to_owned(),
        ..Default::default()
    })
    .await
    .unwrap();
    HistoryLocation {
        events_stream: "PROJECT_HISTORY".to_owned(),
        snapshots_bucket: "PROJECT_HISTORY_SNAPSHOTS".to_owned(),
        subject_prefix: "project-history".to_owned(),
    }
}

fn created(project: &ProjectId) -> Event {
    Event::ProjectCreated(Box::new(ProjectCreated {
        project_id: Some(project.clone()).into(),
        display_name: "Custody project".to_owned(),
        goal: String::new(),
        parent: Some(NodeId {
            value: "creation-node".to_owned(),
        })
        .into(),
        initial_access_preset: ProjectAccessPreset::MembersOnly.into(),
    }))
}

async fn append_project(
    authority: &NativeProjectStanding,
    query: &OwnerQuery,
    event: Event,
    tip: Option<StreamPosition>,
) -> StreamPosition {
    let project = &query.connection_ref.resource_parent.project_id;
    let stream_id = format!(
        "{}.{}",
        hex(query.tenant_id.value.as_bytes()),
        hex(project.value.as_bytes())
    );
    authority
        .store
        .as_ref()
        .unwrap()
        .append_stream(AppendStreamRequest {
            stream_id: &stream_id,
            stream_write_precondition: StreamWritePrecondition::from(tip),
            events: vec![StreamEvent {
                id: EventId::new(Uuid::now_v7()),
                r#type: ProjectEvent::FULL_NAME.to_owned(),
                content: ProjectEvent { event: Some(event) }.encode_to_vec(),
                headers: Headers::empty(),
            }],
        })
        .await
        .unwrap()
        .stream_position
}

#[tokio::test]
async fn project_owned_connection_observes_archive_and_unarchive_in_its_exact_tenant() {
    let (_server, authority) = open_authority().await;
    let project = ProjectId {
        value: "custody-project".to_owned(),
    };
    let tenant = NodeId {
        value: "tenant".to_owned(),
    };
    let mut query = OwnerQuery {
        tenant_id: tenant.clone(),
        connection_ref: ConnectionRef {
            resource_parent: Some(ProjectResourceParent {
                project_id: Some(project.clone()).into(),
            })
            .into(),
            ..Default::default()
        },
        owner: ConnectionOwner {
            owner: Some(Owner::Project(Box::new(ProjectOwner {
                project_id: Some(project.clone()).into(),
            }))),
        },
        provider_account: None,
        account_claim_id: None,
    };
    let mut tip = None;
    let events = [
        (created(&project), true),
        (
            Event::ProjectArchived(Box::new(ProjectArchived {
                project_id: Some(project.clone()).into(),
            })),
            false,
        ),
        (
            Event::ProjectUnarchived(Box::new(ProjectUnarchived {
                project_id: Some(project.clone()).into(),
            })),
            true,
        ),
    ];
    for (event, active) in events {
        tip = Some(append_project(&authority, &query, event, tip).await);
        assert_eq!(
            authority.project_standing(&query).await,
            Ok(ProjectStanding {
                project_active: active,
                owner_access: active
            })
        );
    }

    query.tenant_id.value = "other-tenant".to_owned();
    assert_eq!(
        authority.project_standing(&query).await,
        Err(AdmissionError::Denied("project missing"))
    );

    query.tenant_id = tenant;
    query.owner.owner = Some(Owner::Project(Box::new(ProjectOwner {
        project_id: Some(ProjectId {
            value: "different-project".to_owned(),
        })
        .into(),
    })));
    assert_eq!(
        authority.project_standing(&query).await,
        Err(AdmissionError::Denied("project owner"))
    );
}

struct Policy(Mutex<Result<AuthorityFacts, AuthorityError>>);

impl ActionAuthority for Policy {
    fn action_facts(
        &self,
        context: &AdminContext,
        action: AdminAction,
        parent: &AdminParent,
    ) -> Result<AuthorityFacts, AuthorityError> {
        assert_eq!(action, AdminAction::ReadConnection);
        assert!(matches!(context.namespace, AdminNamespace::Tenant(_)));
        assert!(matches!(parent, AdminParent::Connection(p) if p.project_id.value == "custody-project"));
        self.0.lock().unwrap().clone()
    }
}

fn authorized() -> AuthorityFacts {
    AuthorityFacts {
        admission: AdmissionFacts {
            tenant: Some(TenantFact {
                id: "tenant".into(),
                active: true,
            }),
            principal: Some(PrincipalFact {
                kind: PrincipalKind::Person,
                id: "owner".into(),
                tenant: Some("tenant".into()),
                active: true,
            }),
        },
        project: Some(ProjectFact {
            id: "custody-project".into(),
            tenant: "tenant".into(),
            active: true,
        }),
        grants: [AuthorityGrant::ProjectAccess {
            tenant: "tenant".into(),
            project: "custody-project".into(),
        }]
        .into(),
    }
}

fn person(id: &str) -> ConnectionOwner {
    ConnectionOwner {
        owner: Some(Owner::Person(Box::new(PersonOwner {
            principal_id: PrincipalId { value: id.to_owned() }.into(),
        }))),
    }
}

fn personal_query() -> OwnerQuery {
    let project = ProjectId {
        value: "custody-project".to_owned(),
    };
    OwnerQuery {
        tenant_id: NodeId {
            value: "tenant".to_owned(),
        },
        connection_ref: ConnectionRef {
            resource_parent: ProjectResourceParent {
                project_id: project.into(),
            }
            .into(),
            ..Default::default()
        },
        owner: person("owner"),
        provider_account: None,
        account_claim_id: None,
    }
}

pub(in crate::broker::startup::connector_authorities) async fn verify_personal_startup(
    js: &Context,
    fence: RestoreFence,
    mut config: ConnectorAuthorityConfig,
) {
    let make_broker = |config| {
        let mut broker = NativeBroker::new(BrokerStoreConfig::default(), fence.clone(), StaticTenantOwners::new());
        broker.connector_authorities = Some(config);
        broker
    };
    let policy = Arc::new(Policy(Mutex::new(Ok(authorized()))));
    assert!(matches!(
        make_broker(config.clone()).with_personal_project_authority(policy.clone()),
        Err(BrokerStartupError::ConnectorAuthorities(
            ConnectorAuthoritiesError::MissingPersonalProjectHistory
        ))
    ));
    config.locations.projects = Some(provision_projects(js).await);
    let sources = make_broker(config)
        .with_personal_project_authority(policy.clone())
        .unwrap()
        .connector_startup()
        .unwrap()
        .open()
        .await
        .unwrap();
    let query = personal_query();
    let event = created(&query.connection_ref.resource_parent.project_id);
    append_project(&sources.projects, &query, event, None).await;
    assert!(sources.projects.project_standing(&query).await.unwrap().owner_access);
    *policy.0.lock().unwrap() = Err(AuthorityError::Denied);
    assert_eq!(
        sources.projects.project_standing(&query).await,
        Err(AdmissionError::Denied("person project access"))
    );
}

#[tokio::test]
async fn personal_standing_rechecks_access_and_denies_withdrawal_and_cross_tenant_reuse() {
    let (_server, mut authority) = open_authority().await;
    let query = personal_query();
    let project = query
        .connection_ref
        .resource_parent
        .project_id
        .as_option()
        .unwrap()
        .clone();
    let tip = append_project(&authority, &query, created(&project), None).await;
    assert_eq!(
        authority.project_standing(&query).await,
        Err(AdmissionError::Unavailable)
    );
    let policy = Arc::new(Policy(Mutex::new(Ok(authorized()))));
    authority.people = Some(policy.clone());
    assert_eq!(
        authority.project_standing(&query).await,
        Ok(ProjectStanding {
            project_active: true,
            owner_access: true
        })
    );

    let denied = Err(AdmissionError::Denied("person project access"));
    let mut other = query.clone();
    other.tenant_id.value = "other-tenant".into();
    // A project with the same ID also exists in the second tenant.
    append_project(&authority, &other, created(&project), None).await;
    assert_eq!(authority.project_standing(&other).await, denied);
    other = query.clone();
    other.owner = person("another-person");
    assert_eq!(authority.project_standing(&other).await, denied);
    other.owner = person("invalid.token");
    assert_eq!(
        authority.project_standing(&other).await,
        Err(AdmissionError::Denied("person owner"))
    );

    let mut withdrawn = authorized();
    withdrawn.grants.clear();
    let mut inactive = authorized();
    inactive.admission.principal.as_mut().unwrap().active = false;
    let mut wrong_kind = authorized();
    wrong_kind.admission.principal.as_mut().unwrap().kind = PrincipalKind::Service;
    let mut wrong_project = authorized();
    wrong_project.project.as_mut().unwrap().id = "another-project".into();
    for facts in [
        Ok(withdrawn),
        Ok(inactive),
        Ok(wrong_kind),
        Ok(wrong_project),
        Err(AuthorityError::Denied),
    ] {
        *policy.0.lock().unwrap() = facts;
        assert_eq!(authority.project_standing(&query).await, denied);
    }
    *policy.0.lock().unwrap() = Err(AuthorityError::Unavailable);
    assert_eq!(
        authority.project_standing(&query).await,
        Err(AdmissionError::Unavailable)
    );

    *policy.0.lock().unwrap() = Ok(authorized());
    let archive = Event::ProjectArchived(Box::new(ProjectArchived {
        project_id: project.into(),
    }));
    append_project(&authority, &query, archive, Some(tip)).await;
    assert_eq!(
        authority.project_standing(&query).await,
        Ok(ProjectStanding {
            project_active: false,
            owner_access: false
        })
    );
}
