use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use trogon_identity_types::PrincipalKind;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_project_membership_domain::{PROJECT_MEMBERSHIP_BUCKET, membership_key_for};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::*;

const TENANT: &str = "tenant-a";
const PROJECT: &str = "project-1";

#[derive(Clone, Default)]
struct Readers {
    tenants: Arc<Mutex<BTreeMap<String, TenantFact>>>,
    principals: Arc<Mutex<BTreeMap<String, PrincipalFact>>>,
    projects: Arc<Mutex<BTreeMap<(String, String), ProjectFact>>>,
    grants: Arc<Mutex<BTreeSet<AuthorityGrant>>>,
    reads: Arc<Mutex<Vec<&'static str>>>,
}

impl Readers {
    fn record(&self, read: &'static str) {
        self.reads.lock().expect("reads").push(read);
    }

    fn reads(&self) -> Vec<&'static str> {
        self.reads.lock().expect("reads").clone()
    }

    fn with_tenant(self, tenant: &str) -> Self {
        self.tenants.lock().expect("tenants").insert(
            tenant.to_owned(),
            TenantFact {
                id: tenant.to_owned(),
                active: true,
            },
        );
        self
    }

    fn with_principal(self, tenant: &str, id: &str) -> Self {
        self.principals.lock().expect("principals").insert(
            id.to_owned(),
            PrincipalFact {
                kind: PrincipalKind::Person,
                id: id.to_owned(),
                tenant: Some(tenant.to_owned()),
                active: true,
            },
        );
        self
    }

    fn with_project(self, tenant: &str, project: &str) -> Self {
        self.projects.lock().expect("projects").insert(
            (tenant.to_owned(), project.to_owned()),
            ProjectFact {
                id: project.to_owned(),
                tenant: tenant.to_owned(),
                active: true,
            },
        );
        self
    }

    fn with_grants(self, grants: impl IntoIterator<Item = AuthorityGrant>) -> Self {
        self.grants.lock().expect("grants").extend(grants);
        self
    }
}

impl TenantReader for Readers {
    fn tenant(&self, tenant: &str) -> Result<Option<TenantFact>, AuthorityError> {
        self.record("tenant");
        Ok(self.tenants.lock().expect("tenants").get(tenant).cloned())
    }
}

impl PrincipalReader for Readers {
    fn principal(&self, principal: &str) -> Result<Option<PrincipalFact>, AuthorityError> {
        self.record("principal");
        Ok(self.principals.lock().expect("principals").get(principal).cloned())
    }
}

impl ProjectReader for Readers {
    fn project(&self, tenant: &str, project: &str) -> Result<Option<ProjectFact>, AuthorityError> {
        self.record("project");
        Ok(self
            .projects
            .lock()
            .expect("projects")
            .get(&(tenant.to_owned(), project.to_owned()))
            .cloned())
    }
}

impl RoleReader for Readers {
    fn grants(
        &self,
        _context: &AdminContext,
        _action: AdminAction,
        _parent: &AdminParent,
    ) -> Result<BTreeSet<AuthorityGrant>, AuthorityError> {
        self.record("roles");
        Ok(self.grants.lock().expect("grants").clone())
    }
}

fn subject(tenant: &str, kind: &str, id: &str, service: &str, method: &str) -> String {
    format!("{tenant}.connector.{kind}.{id}.{service}.{method}")
}

fn project_parent(project: &str) -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: project.to_owned(),
        }
        .into(),
    }
}

fn connection_parent(project: &str) -> AdminParent {
    AdminParent::Connection(project_parent(project))
}

fn admission(readers: Readers) -> OperatorAdmission<LiveControlAuthority<Readers, Readers, Readers, Readers>> {
    let authority = LiveControlAuthority::new(
        TenantBinding::Subject,
        readers.clone(),
        readers.clone(),
        readers.clone(),
        readers,
    )
    .expect("authority");
    OperatorAdmission::new("connector", TenantBinding::Subject, authority).expect("admission")
}

fn authenticate(
    admission: &OperatorAdmission<LiveControlAuthority<Readers, Readers, Readers, Readers>>,
    subject: &str,
) -> Result<AdminContext, ServiceFault> {
    admission.authenticate(RequestMetadata {
        subject,
        reply: Some("_INBOX.reply"),
    })
}

fn tenant_context(principal: &str) -> AdminContext {
    AdminContext {
        namespace: AdminNamespace::Tenant(TENANT.to_owned()),
        principal: principal.to_owned(),
    }
}

pub(crate) async fn project_members(
    people: &[&str],
) -> (
    JetStreamTestServer,
    impl AdminAuthorizer + ConnectionAuthorizer + 'static,
) {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let bucket = js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: PROJECT_MEMBERSHIP_BUCKET.to_owned(),
            history: 5,
            ..Default::default()
        })
        .await
        .unwrap();
    let mut readers = Readers::default()
        .with_tenant("tenant")
        .with_project("tenant", "project");
    for person in people {
        readers = readers.with_principal("tenant", person);
        bucket
            .put(membership_key_for("project", person), "member".into())
            .await
            .unwrap();
    }
    let admission = OperatorAdmission::open_project_memberships(
        &js,
        "connector",
        readers.clone(),
        readers.clone(),
        readers,
        Default::default(),
    )
    .await
    .unwrap();
    for person in people {
        let subject = subject(
            "tenant",
            "person",
            person,
            "ConnectionControlService",
            "GetConnectionStatus",
        );
        let context = admission
            .authenticate(RequestMetadata {
                subject: &subject,
                reply: None,
            })
            .unwrap();
        admission
            .authorize(&context, AdminAction::ReadConnection, &connection_parent("project"))
            .unwrap();
    }
    (server, admission)
}

#[test]
fn live_authority_admits_and_authorizes_from_authoritative_readers() {
    let readers = Readers::default()
        .with_tenant(TENANT)
        .with_principal(TENANT, "alice")
        .with_project(TENANT, PROJECT)
        .with_grants([AuthorityGrant::ProjectAccess {
            tenant: TENANT.to_owned(),
            project: PROJECT.to_owned(),
        }]);
    let admission = admission(readers.clone());

    let context = authenticate(
        &admission,
        &subject(
            TENANT,
            "person",
            "alice",
            "ConnectionControlService",
            "GetConnectionStatus",
        ),
    )
    .expect("admitted");
    assert_eq!(context, tenant_context("alice"));
    assert_eq!(
        admission.authorize(&context, AdminAction::ReadConnection, &connection_parent(PROJECT)),
        Ok(())
    );
    assert_eq!(
        readers.reads(),
        vec!["tenant", "principal", "tenant", "principal", "project", "roles"]
    );
}

#[test]
fn from_readers_wires_subject_admission_and_live_authority() {
    let readers = Readers::default()
        .with_tenant(TENANT)
        .with_principal(TENANT, "alice")
        .with_project(TENANT, PROJECT)
        .with_grants([AuthorityGrant::ProjectAccess {
            tenant: TENANT.to_owned(),
            project: PROJECT.to_owned(),
        }]);
    let admission = OperatorAdmission::from_readers(
        "connector",
        TenantBinding::Subject,
        readers.clone(),
        readers.clone(),
        readers.clone(),
        readers,
    )
    .expect("admission");

    let context = authenticate(
        &admission,
        &subject(
            TENANT,
            "person",
            "alice",
            "ConnectionControlService",
            "GetConnectionStatus",
        ),
    )
    .expect("admitted");
    assert_eq!(
        admission.authorize(&context, AdminAction::ReadConnection, &connection_parent(PROJECT)),
        Ok(())
    );
}

#[test]
fn action_denies_before_project_and_role_reads_when_principal_is_not_live() {
    let readers = Readers::default()
        .with_tenant(TENANT)
        .with_principal(TENANT, "alice")
        .with_project(TENANT, PROJECT)
        .with_grants([AuthorityGrant::ProjectAccess {
            tenant: TENANT.to_owned(),
            project: PROJECT.to_owned(),
        }]);
    readers
        .principals
        .lock()
        .expect("principals")
        .get_mut("alice")
        .expect("principal")
        .active = false;
    let admission = admission(readers.clone());

    assert_eq!(
        admission.authorize(
            &tenant_context("alice"),
            AdminAction::ReadConnection,
            &connection_parent(PROJECT)
        ),
        Err(AdminError::PermissionDenied)
    );
    assert_eq!(readers.reads(), vec!["tenant", "principal"]);
}

#[test]
fn action_denies_before_principal_read_when_tenant_is_not_live() {
    let readers = Readers::default()
        .with_tenant(TENANT)
        .with_principal(TENANT, "alice")
        .with_project(TENANT, PROJECT)
        .with_grants([AuthorityGrant::ProjectAccess {
            tenant: TENANT.to_owned(),
            project: PROJECT.to_owned(),
        }]);
    readers
        .tenants
        .lock()
        .expect("tenants")
        .get_mut(TENANT)
        .expect("tenant")
        .active = false;
    let admission = admission(readers.clone());

    assert_eq!(
        admission.authorize(
            &tenant_context("alice"),
            AdminAction::ReadConnection,
            &connection_parent(PROJECT)
        ),
        Err(AdminError::PermissionDenied)
    );
    assert_eq!(readers.reads(), vec!["tenant"]);
}

#[test]
fn action_denies_a_malformed_parent_before_project_or_role_reads() {
    let readers = Readers::default()
        .with_tenant(TENANT)
        .with_principal(TENANT, "alice")
        .with_grants([AuthorityGrant::ProjectAccess {
            tenant: TENANT.to_owned(),
            project: PROJECT.to_owned(),
        }]);
    let admission = admission(readers.clone());

    assert_eq!(
        admission.authorize(
            &tenant_context("alice"),
            AdminAction::ReadConnection,
            &connection_parent("")
        ),
        Err(AdminError::PermissionDenied)
    );
    assert_eq!(readers.reads(), vec!["tenant", "principal"]);
}

#[test]
fn action_denies_before_role_read_when_project_is_not_live() {
    let readers = Readers::default()
        .with_tenant(TENANT)
        .with_principal(TENANT, "alice")
        .with_grants([AuthorityGrant::ProjectAccess {
            tenant: TENANT.to_owned(),
            project: PROJECT.to_owned(),
        }]);
    let admission = admission(readers.clone());

    assert_eq!(
        admission.authorize(
            &tenant_context("alice"),
            AdminAction::ReadConnection,
            &connection_parent(PROJECT)
        ),
        Err(AdminError::PermissionDenied)
    );
    assert_eq!(readers.reads(), vec!["tenant", "principal", "project"]);
}

#[test]
fn action_does_not_reuse_roles_between_calls() {
    let readers = Readers::default()
        .with_tenant(TENANT)
        .with_principal(TENANT, "alice")
        .with_project(TENANT, PROJECT)
        .with_grants([AuthorityGrant::ProjectAccess {
            tenant: TENANT.to_owned(),
            project: PROJECT.to_owned(),
        }]);
    let admission = admission(readers.clone());
    let context = tenant_context("alice");

    assert_eq!(
        admission.authorize(&context, AdminAction::ReadConnection, &connection_parent(PROJECT)),
        Ok(())
    );
    readers.grants.lock().expect("grants").clear();
    assert_eq!(
        admission.authorize(&context, AdminAction::ReadConnection, &connection_parent(PROJECT)),
        Err(AdminError::PermissionDenied)
    );
    assert_eq!(readers.reads().into_iter().filter(|read| *read == "roles").count(), 2);
}

#[test]
fn action_does_not_reuse_admission_facts_between_calls() {
    let readers = Readers::default()
        .with_tenant(TENANT)
        .with_principal(TENANT, "alice")
        .with_project(TENANT, PROJECT)
        .with_grants([AuthorityGrant::ProjectAccess {
            tenant: TENANT.to_owned(),
            project: PROJECT.to_owned(),
        }]);
    let admission = admission(readers.clone());
    let context = tenant_context("alice");
    assert_eq!(
        admission.authorize(&context, AdminAction::ReadConnection, &connection_parent(PROJECT)),
        Ok(())
    );

    readers
        .principals
        .lock()
        .expect("principals")
        .get_mut("alice")
        .expect("principal")
        .tenant = Some("tenant-b".to_owned());

    assert_eq!(
        admission.authorize(&context, AdminAction::ReadConnection, &connection_parent(PROJECT)),
        Err(AdminError::PermissionDenied)
    );
    assert_eq!(
        readers.reads(),
        vec!["tenant", "principal", "project", "roles", "tenant", "principal"]
    );
}

#[test]
fn service_principal_is_refused_before_role_read() {
    let readers = Readers::default()
        .with_tenant(TENANT)
        .with_project(TENANT, PROJECT)
        .with_grants([AuthorityGrant::ProjectAccess {
            tenant: TENANT.to_owned(),
            project: PROJECT.to_owned(),
        }]);
    readers.principals.lock().expect("principals").insert(
        "gateway".to_owned(),
        PrincipalFact {
            kind: PrincipalKind::Service,
            id: "gateway".to_owned(),
            tenant: Some(TENANT.to_owned()),
            active: true,
        },
    );
    let admission = admission(readers.clone());

    assert_eq!(
        admission.authorize(
            &tenant_context("gateway"),
            AdminAction::ReadConnection,
            &connection_parent(PROJECT)
        ),
        Err(AdminError::PermissionDenied)
    );
    assert_eq!(readers.reads(), vec!["tenant", "principal"]);
}

#[test]
fn fixed_tenant_binding_reads_the_configured_tenant() {
    let readers = Readers::default()
        .with_tenant(TENANT)
        .with_principal(TENANT, "alice")
        .with_project(TENANT, PROJECT)
        .with_grants([AuthorityGrant::ProjectAccess {
            tenant: TENANT.to_owned(),
            project: PROJECT.to_owned(),
        }]);
    let authority = LiveControlAuthority::new(
        TenantBinding::Fixed(TENANT.to_owned()),
        readers.clone(),
        readers.clone(),
        readers.clone(),
        readers.clone(),
    )
    .expect("authority");
    let admission =
        OperatorAdmission::new("connector", TenantBinding::Fixed(TENANT.to_owned()), authority).expect("admission");

    let context = authenticate(
        &admission,
        &subject(
            TENANT,
            "person",
            "alice",
            "ConnectionControlService",
            "GetConnectionStatus",
        )
        .replacen(&format!("{TENANT}."), "", 1),
    )
    .expect("admitted");
    assert_eq!(context, tenant_context("alice"));
    assert_eq!(readers.reads(), vec!["tenant", "principal"]);
}

#[test]
fn platform_binding_does_not_read_a_tenant() {
    let readers = Readers::default()
        .with_principal(TENANT, "alice")
        .with_grants([AuthorityGrant::PlatformOperator]);
    readers
        .principals
        .lock()
        .expect("principals")
        .get_mut("alice")
        .expect("principal")
        .tenant = None;
    let authority = LiveControlAuthority::new(
        TenantBinding::Platform,
        readers.clone(),
        readers.clone(),
        readers.clone(),
        readers.clone(),
    )
    .expect("authority");
    let admission = OperatorAdmission::new("connector", TenantBinding::Platform, authority).expect("admission");

    let context = authenticate(
        &admission,
        "connector.person.alice.ProviderConfigurationService.PublishConnectorRelease",
    )
    .expect("admitted");
    assert_eq!(
        admission.authorize(&context, AdminAction::PublishRelease, &catalog_parent()),
        Err(AdminError::PermissionDenied)
    );
    assert_eq!(readers.reads(), vec!["principal", "principal", "roles"]);
}

#[test]
fn connection_owner_reauthorizes_the_live_project_role() {
    let readers = Readers::default()
        .with_tenant(TENANT)
        .with_principal(TENANT, "alice")
        .with_project(TENANT, PROJECT)
        .with_grants([AuthorityGrant::ProjectAccess {
            tenant: TENANT.to_owned(),
            project: PROJECT.to_owned(),
        }]);
    let admission = admission(readers.clone());
    let authority = ConnectionAuthority {
        resource_parent: project_parent(PROJECT),
        owner: types::ConnectionOwner {
            owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
                project_id: ProjectId {
                    value: PROJECT.to_owned(),
                }
                .into(),
            }))),
        },
    };
    let context = tenant_context("alice");

    assert_eq!(
        admission.authorize_owner(&context, ConnectionAction::ReadStatus, &authority),
        Ok(())
    );
    readers.grants.lock().expect("grants").clear();
    assert_eq!(
        admission.authorize_owner(&context, ConnectionAction::Disconnect, &authority),
        Err(ConnectionControlError::PermissionDenied)
    );
}

fn catalog_parent() -> AdminParent {
    AdminParent::Catalog(types::ConnectorReleaseParent {
        connector_id: types::ConnectorId {
            value: "linear".to_owned(),
        }
        .into(),
    })
}
