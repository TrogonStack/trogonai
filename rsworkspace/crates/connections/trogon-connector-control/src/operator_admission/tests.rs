use std::collections::BTreeSet;

use trogon_identity_types::{PrincipalId, PrincipalKind, SubjectPrincipalId};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::*;
use crate::authorization_attempts::ConsentAuthorizer as _;

const TENANT: &str = "tenant-a";
const PROJECT: &str = "project-1";

#[derive(Clone)]
struct FixtureAuthority {
    admission: Result<AdmissionFacts, AuthorityError>,
    action: Result<AuthorityFacts, AuthorityError>,
}

impl FixtureAuthority {
    fn new(admission: AdmissionFacts, action: AuthorityFacts) -> Self {
        Self {
            admission: Ok(admission),
            action: Ok(action),
        }
    }
}

impl AdmissionAuthority for FixtureAuthority {
    fn admission_facts(&self, _caller: &SubjectCaller) -> Result<AdmissionFacts, AuthorityError> {
        self.admission.clone()
    }
}

impl ActionAuthority for FixtureAuthority {
    fn action_facts(
        &self,
        _context: &AdminContext,
        _action: AdminAction,
        _parent: &AdminParent,
    ) -> Result<AuthorityFacts, AuthorityError> {
        self.action.clone()
    }
}

fn tenant_fact(tenant: &str) -> TenantFact {
    TenantFact {
        id: tenant.to_owned(),
        active: true,
    }
}

fn person_fact(tenant: &str, id: &str) -> PrincipalFact {
    PrincipalFact {
        kind: PrincipalKind::Person,
        id: id.to_owned(),
        tenant: Some(tenant.to_owned()),
        active: true,
    }
}

fn admission_facts(tenant: &str, principal: PrincipalFact) -> AdmissionFacts {
    AdmissionFacts {
        tenant: Some(tenant_fact(tenant)),
        principal: Some(principal),
    }
}

fn authority_facts(admission: AdmissionFacts) -> AuthorityFacts {
    AuthorityFacts {
        admission,
        grants: BTreeSet::new(),
        project: None,
    }
}

fn subject(tenant: &str, kind: &str, id: &str, service: &str, method: &str) -> String {
    format!("{tenant}.connector.{kind}.{id}.{service}.{method}")
}

fn admission(authority: FixtureAuthority) -> OperatorAdmission<FixtureAuthority> {
    OperatorAdmission::new("connector", TenantBinding::Subject, authority).expect("admission")
}

fn authenticate(admission: &OperatorAdmission<FixtureAuthority>, subject: &str) -> Result<AdminContext, ServiceFault> {
    admission.authenticate(RequestMetadata {
        subject,
        reply: Some("_INBOX.reply"),
    })
}

fn tenant_context(tenant: &str, principal: &str) -> AdminContext {
    AdminContext {
        namespace: AdminNamespace::Tenant(tenant.to_owned()),
        principal: principal.to_owned(),
    }
}

fn platform_context(principal: &str) -> AdminContext {
    AdminContext {
        namespace: AdminNamespace::Platform,
        principal: principal.to_owned(),
    }
}

fn catalog_parent() -> AdminParent {
    AdminParent::Catalog(types::ConnectorReleaseParent {
        connector_id: types::ConnectorId {
            value: "linear".to_owned(),
        }
        .into(),
    })
}

fn platform_app_parent() -> AdminParent {
    AdminParent::App(types::ProviderAppParent {
        scope: Some(types::provider_app_parent::Scope::Platform(Box::new(
            types::PlatformResourceParent {},
        ))),
    })
}

fn project_app_parent(project: &str) -> AdminParent {
    AdminParent::App(types::ProviderAppParent {
        scope: Some(types::provider_app_parent::Scope::Project(Box::new(
            types::ProjectResourceParent {
                project_id: ProjectId {
                    value: project.to_owned(),
                }
                .into(),
            },
        ))),
    })
}

fn project_fact(tenant: &str, project: &str) -> ProjectFact {
    ProjectFact {
        id: project.to_owned(),
        tenant: tenant.to_owned(),
        active: true,
    }
}

#[test]
fn admits_person_and_binds_exact_tenant() {
    let authority = FixtureAuthority::new(
        admission_facts(TENANT, person_fact(TENANT, "alice")),
        authority_facts(admission_facts(TENANT, person_fact(TENANT, "alice"))),
    );
    let admission = admission(authority);
    let context = authenticate(
        &admission,
        &subject(
            TENANT,
            "person",
            "alice",
            "ProviderConfigurationService",
            "PublishConnectorRelease",
        ),
    )
    .expect("admitted");

    assert_eq!(context, tenant_context(TENANT, "alice"));
}

#[test]
fn reply_subject_does_not_supply_identity() {
    let authority = FixtureAuthority::new(
        admission_facts(TENANT, person_fact(TENANT, "alice")),
        authority_facts(admission_facts(TENANT, person_fact(TENANT, "alice"))),
    );
    let admission = admission(authority);
    let subject = subject(
        TENANT,
        "person",
        "alice",
        "ProviderConfigurationService",
        "PublishConnectorRelease",
    );
    let context = admission
        .authenticate(RequestMetadata {
            subject: &subject,
            reply: Some("tenant-b.connector.person.mallory.ProviderConfigurationService.PublishConnectorRelease"),
        })
        .expect("admitted");

    assert_eq!(context, tenant_context(TENANT, "alice"));
}

#[test]
fn rejects_a_service_principal_as_an_operator() {
    let authority = FixtureAuthority::new(
        AdmissionFacts {
            tenant: Some(tenant_fact(TENANT)),
            principal: Some(PrincipalFact {
                kind: PrincipalKind::Service,
                id: "gateway".to_owned(),
                tenant: Some(TENANT.to_owned()),
                active: true,
            }),
        },
        AuthorityFacts::default(),
    );
    let admission = admission(authority);

    let result = authenticate(
        &admission,
        &subject(
            TENANT,
            "service",
            "gateway",
            "ProviderConfigurationService",
            "PublishConnectorRelease",
        ),
    );

    assert!(result.is_err());
}

#[test]
fn rejects_a_service_subject_whose_facts_claim_a_person() {
    let authority = FixtureAuthority::new(
        admission_facts(TENANT, person_fact(TENANT, "gateway")),
        AuthorityFacts::default(),
    );
    let admission = admission(authority);

    let result = authenticate(
        &admission,
        &subject(
            TENANT,
            "service",
            "gateway",
            "ProviderConfigurationService",
            "PublishConnectorRelease",
        ),
    );

    assert!(result.is_err());
}

#[test]
fn rejects_a_different_principal() {
    let authority = FixtureAuthority::new(
        admission_facts(TENANT, person_fact(TENANT, "bob")),
        AuthorityFacts::default(),
    );
    let admission = admission(authority);

    let result = authenticate(
        &admission,
        &subject(
            TENANT,
            "person",
            "alice",
            "ProviderConfigurationService",
            "PublishConnectorRelease",
        ),
    );

    assert!(result.is_err());
}

#[test]
fn rejects_a_different_tenant() {
    let authority = FixtureAuthority::new(
        admission_facts("tenant-b", person_fact("tenant-b", "alice")),
        AuthorityFacts::default(),
    );
    let admission = admission(authority);

    let result = authenticate(
        &admission,
        &subject(
            TENANT,
            "person",
            "alice",
            "ProviderConfigurationService",
            "PublishConnectorRelease",
        ),
    );

    assert!(result.is_err());
}

#[test]
fn rejects_missing_admission_facts() {
    let authority = FixtureAuthority::new(AdmissionFacts::default(), AuthorityFacts::default());
    let admission = admission(authority);

    let result = authenticate(
        &admission,
        &subject(
            TENANT,
            "person",
            "alice",
            "ProviderConfigurationService",
            "PublishConnectorRelease",
        ),
    );

    assert!(result.is_err());
}

#[test]
fn rejects_malformed_subjects() {
    let authority = FixtureAuthority::new(
        admission_facts(TENANT, person_fact(TENANT, "alice")),
        AuthorityFacts::default(),
    );
    let admission = admission(authority);
    let valid = subject(
        TENANT,
        "person",
        "alice",
        "ProviderConfigurationService",
        "PublishConnectorRelease",
    );
    let cases = [
        valid.replace("person.alice.", ""),
        valid.replace(".PublishConnectorRelease", ""),
        format!("{valid}.extra"),
        valid.replace("ProviderConfigurationService", "UnknownService"),
        valid.replace("PublishConnectorRelease", "UnknownMethod"),
        valid.replace(TENANT, "*"),
        valid.replace("person.alice", "person.*"),
        valid.replace("connector.", "other."),
    ];

    for subject in cases {
        assert!(
            authenticate(&admission, &subject).is_err(),
            "subject must be refused: {subject}"
        );
    }
}

#[test]
fn platform_binding_uses_platform_namespace() {
    let authority = FixtureAuthority::new(
        AdmissionFacts {
            tenant: None,
            principal: Some(PrincipalFact {
                kind: PrincipalKind::Person,
                id: "alice".to_owned(),
                tenant: None,
                active: true,
            }),
        },
        AuthorityFacts::default(),
    );
    let admission = OperatorAdmission::new("connector", TenantBinding::Platform, authority).expect("admission");

    let context = authenticate(
        &admission,
        "connector.person.alice.ProviderConfigurationService.PublishConnectorRelease",
    )
    .expect("admitted");

    assert_eq!(context, platform_context("alice"));
}

#[test]
fn action_requires_live_admission_facts() {
    let authority = FixtureAuthority::new(
        admission_facts(TENANT, person_fact(TENANT, "alice")),
        AuthorityFacts::default(),
    );
    let admission = admission(authority);

    let result = admission.authorize(
        &tenant_context(TENANT, "alice"),
        AdminAction::ReadApp,
        &project_app_parent(PROJECT),
    );

    assert_eq!(result, Err(AdminError::PermissionDenied));
}

#[test]
fn catalog_publish_requires_catalog_maintainer() {
    let base = authority_facts(AdmissionFacts {
        tenant: None,
        principal: Some(PrincipalFact {
            kind: PrincipalKind::Person,
            id: "alice".to_owned(),
            tenant: None,
            active: true,
        }),
    });
    let authority = FixtureAuthority::new(
        base.admission.clone(),
        AuthorityFacts {
            grants: BTreeSet::from([AuthorityGrant::CatalogMaintainer]),
            ..base.clone()
        },
    );
    let admission = OperatorAdmission::new("connector", TenantBinding::Platform, authority).expect("admission");

    assert_eq!(
        admission.authorize(
            &platform_context("alice"),
            AdminAction::PublishRelease,
            &catalog_parent()
        ),
        Ok(())
    );
}

#[test]
fn catalog_publish_denies_platform_operator_without_maintainer() {
    let base = authority_facts(AdmissionFacts {
        tenant: None,
        principal: Some(PrincipalFact {
            kind: PrincipalKind::Person,
            id: "alice".to_owned(),
            tenant: None,
            active: true,
        }),
    });
    let authority = FixtureAuthority::new(
        base.admission.clone(),
        AuthorityFacts {
            grants: BTreeSet::from([AuthorityGrant::PlatformOperator]),
            ..base
        },
    );
    let admission = OperatorAdmission::new("connector", TenantBinding::Platform, authority).expect("admission");

    assert_eq!(
        admission.authorize(
            &platform_context("alice"),
            AdminAction::PublishRelease,
            &catalog_parent()
        ),
        Err(AdminError::PermissionDenied)
    );
}

#[test]
fn catalog_read_allows_operator_or_maintainer() {
    for grant in [AuthorityGrant::PlatformOperator, AuthorityGrant::CatalogMaintainer] {
        let base = authority_facts(AdmissionFacts {
            tenant: None,
            principal: Some(PrincipalFact {
                kind: PrincipalKind::Person,
                id: "alice".to_owned(),
                tenant: None,
                active: true,
            }),
        });
        let authority = FixtureAuthority::new(
            base.admission.clone(),
            AuthorityFacts {
                grants: BTreeSet::from([grant]),
                ..base
            },
        );
        let admission = OperatorAdmission::new("connector", TenantBinding::Platform, authority).expect("admission");

        assert_eq!(
            admission.authorize(&platform_context("alice"), AdminAction::ReadRelease, &catalog_parent()),
            Ok(())
        );
    }
}

#[test]
fn release_standing_actions_require_their_own_catalog_grants() {
    let base = authority_facts(AdmissionFacts {
        tenant: None,
        principal: Some(PrincipalFact {
            kind: PrincipalKind::Person,
            id: "alice".to_owned(),
            tenant: None,
            active: true,
        }),
    });
    for (grant, allowed, denied) in [
        (
            AuthorityGrant::CatalogMaintainer,
            AdminAction::DeprecateRelease,
            AdminAction::BlockRelease,
        ),
        (
            AuthorityGrant::PlatformOperator,
            AdminAction::BlockRelease,
            AdminAction::DeprecateRelease,
        ),
    ] {
        let authority = FixtureAuthority::new(
            base.admission.clone(),
            AuthorityFacts {
                grants: BTreeSet::from([grant]),
                ..base.clone()
            },
        );
        let admission = OperatorAdmission::new("connector", TenantBinding::Platform, authority).expect("admission");
        assert_eq!(
            admission.authorize(&platform_context("alice"), allowed, &catalog_parent()),
            Ok(())
        );
        assert_eq!(
            admission.authorize(&platform_context("alice"), denied, &catalog_parent()),
            Err(AdminError::PermissionDenied)
        );
    }
}

#[test]
fn platform_app_requires_platform_operator() {
    let base = authority_facts(AdmissionFacts {
        tenant: None,
        principal: Some(PrincipalFact {
            kind: PrincipalKind::Person,
            id: "alice".to_owned(),
            tenant: None,
            active: true,
        }),
    });
    let authority = FixtureAuthority::new(
        base.admission.clone(),
        AuthorityFacts {
            grants: BTreeSet::from([AuthorityGrant::PlatformOperator]),
            ..base
        },
    );
    let admission = OperatorAdmission::new("connector", TenantBinding::Platform, authority).expect("admission");

    for action in [AdminAction::CreateApp, AdminAction::UpdateApp, AdminAction::ReadApp] {
        assert_eq!(
            admission.authorize(&platform_context("alice"), action, &platform_app_parent()),
            Ok(())
        );
    }
}

#[test]
fn platform_app_denies_tenant_context() {
    let base = authority_facts(admission_facts(TENANT, person_fact(TENANT, "alice")));
    let authority = FixtureAuthority::new(
        base.admission.clone(),
        AuthorityFacts {
            grants: BTreeSet::from([AuthorityGrant::PlatformOperator]),
            ..base
        },
    );
    let admission = admission(authority);

    assert_eq!(
        admission.authorize(
            &tenant_context(TENANT, "alice"),
            AdminAction::ReadApp,
            &platform_app_parent()
        ),
        Err(AdminError::PermissionDenied)
    );
}

#[test]
fn project_authority_cannot_perform_catalog_actions() {
    let base = authority_facts(admission_facts(TENANT, person_fact(TENANT, "alice")));
    let authority = FixtureAuthority::new(
        base.admission.clone(),
        AuthorityFacts {
            grants: BTreeSet::from([AuthorityGrant::ProjectAdmin {
                tenant: TENANT.to_owned(),
                project: PROJECT.to_owned(),
            }]),
            project: Some(project_fact(TENANT, PROJECT)),
            ..base
        },
    );
    let admission = admission(authority);

    assert_eq!(
        admission.authorize(
            &tenant_context(TENANT, "alice"),
            AdminAction::PublishRelease,
            &catalog_parent()
        ),
        Err(AdminError::PermissionDenied)
    );
}

#[test]
fn catalog_authority_cannot_administer_a_project_app() {
    let base = authority_facts(admission_facts(TENANT, person_fact(TENANT, "alice")));
    let authority = FixtureAuthority::new(
        base.admission.clone(),
        AuthorityFacts {
            grants: BTreeSet::from([AuthorityGrant::CatalogMaintainer]),
            project: Some(project_fact(TENANT, PROJECT)),
            ..base
        },
    );
    let admission = admission(authority);

    assert_eq!(
        admission.authorize(
            &tenant_context(TENANT, "alice"),
            AdminAction::ReadApp,
            &project_app_parent(PROJECT)
        ),
        Err(AdminError::PermissionDenied)
    );
}

#[test]
fn project_app_requires_exact_live_project_admin() {
    let base = authority_facts(admission_facts(TENANT, person_fact(TENANT, "alice")));
    let authority = FixtureAuthority::new(
        base.admission.clone(),
        AuthorityFacts {
            grants: BTreeSet::from([AuthorityGrant::ProjectAdmin {
                tenant: TENANT.to_owned(),
                project: PROJECT.to_owned(),
            }]),
            project: Some(project_fact(TENANT, PROJECT)),
            ..base
        },
    );
    let admission = admission(authority);

    for action in [AdminAction::CreateApp, AdminAction::UpdateApp, AdminAction::ReadApp] {
        assert_eq!(
            admission.authorize(&tenant_context(TENANT, "alice"), action, &project_app_parent(PROJECT)),
            Ok(())
        );
    }
}

#[test]
fn project_app_denies_wrong_project_tenant_and_grant() {
    let base = authority_facts(admission_facts(TENANT, person_fact(TENANT, "alice")));
    let cases = [
        AuthorityFacts {
            grants: BTreeSet::from([AuthorityGrant::ProjectAdmin {
                tenant: TENANT.to_owned(),
                project: "other-project".to_owned(),
            }]),
            project: Some(project_fact(TENANT, PROJECT)),
            ..base.clone()
        },
        AuthorityFacts {
            grants: BTreeSet::from([AuthorityGrant::ProjectAdmin {
                tenant: TENANT.to_owned(),
                project: PROJECT.to_owned(),
            }]),
            project: Some(project_fact("tenant-b", PROJECT)),
            ..base.clone()
        },
        AuthorityFacts {
            grants: BTreeSet::from([AuthorityGrant::ProjectAdmin {
                tenant: TENANT.to_owned(),
                project: PROJECT.to_owned(),
            }]),
            project: Some(ProjectFact {
                active: false,
                ..project_fact(TENANT, PROJECT)
            }),
            ..base.clone()
        },
        AuthorityFacts {
            grants: BTreeSet::from([AuthorityGrant::ProjectAdmin {
                tenant: TENANT.to_owned(),
                project: PROJECT.to_owned(),
            }]),
            project: None,
            ..base.clone()
        },
    ];

    for action_facts in cases {
        let authority = FixtureAuthority::new(base.admission.clone(), action_facts);
        let admission = admission(authority);
        assert_eq!(
            admission.authorize(
                &tenant_context(TENANT, "alice"),
                AdminAction::ReadApp,
                &project_app_parent(PROJECT)
            ),
            Err(AdminError::PermissionDenied)
        );
    }
}

#[test]
fn provision_grant_requires_project_access() {
    let base = authority_facts(admission_facts(TENANT, person_fact(TENANT, "alice")));
    let access = FixtureAuthority::new(
        base.admission.clone(),
        AuthorityFacts {
            grants: BTreeSet::from([AuthorityGrant::ProjectAccess {
                tenant: TENANT.to_owned(),
                project: PROJECT.to_owned(),
            }]),
            project: Some(project_fact(TENANT, PROJECT)),
            ..base.clone()
        },
    );
    let with_access = admission(access);
    assert_eq!(
        with_access.authorize(
            &tenant_context(TENANT, "alice"),
            AdminAction::ProvisionGrant,
            &project_app_parent(PROJECT)
        ),
        Ok(())
    );

    let admin_only = FixtureAuthority::new(
        base.admission.clone(),
        AuthorityFacts {
            grants: BTreeSet::from([AuthorityGrant::ProjectAdmin {
                tenant: TENANT.to_owned(),
                project: PROJECT.to_owned(),
            }]),
            project: Some(project_fact(TENANT, PROJECT)),
            ..base
        },
    );
    let with_admin = admission(admin_only);
    assert_eq!(
        with_admin.authorize(
            &tenant_context(TENANT, "alice"),
            AdminAction::ProvisionGrant,
            &project_app_parent(PROJECT)
        ),
        Err(AdminError::PermissionDenied)
    );
}

#[test]
fn connection_control_requires_live_membership_in_the_exact_owner_project() {
    let base = authority_facts(admission_facts(TENANT, person_fact(TENANT, "alice")));
    let parent = types::ProjectResourceParent {
        project_id: ProjectId {
            value: PROJECT.to_owned(),
        }
        .into(),
    };
    let owner = types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
            project_id: parent.project_id.clone(),
        }))),
    };
    let authority = ConnectionAuthority {
        resource_parent: parent,
        owner,
    };
    let context = tenant_context(TENANT, "alice");
    let live = admission(FixtureAuthority::new(
        base.admission.clone(),
        AuthorityFacts {
            project: Some(project_fact(TENANT, PROJECT)),
            grants: BTreeSet::from([AuthorityGrant::ProjectAccess {
                tenant: TENANT.to_owned(),
                project: PROJECT.to_owned(),
            }]),
            ..base.clone()
        },
    ));
    assert_eq!(
        live.authorize_owner(&context, ConnectionAction::ReadStatus, &authority),
        Ok(())
    );
    assert_eq!(
        live.authorize_owner(&context, ConnectionAction::Disconnect, &authority),
        Ok(())
    );

    let withdrawn = admission(FixtureAuthority::new(
        base.admission.clone(),
        AuthorityFacts {
            project: Some(project_fact(TENANT, PROJECT)),
            grants: BTreeSet::new(),
            ..base
        },
    ));
    assert_eq!(
        withdrawn.authorize_owner(&context, ConnectionAction::ReadStatus, &authority),
        Err(ConnectionControlError::PermissionDenied)
    );
}

#[test]
fn personal_owner_checks_keep_live_project_access_and_restrict_consent_actions() {
    let parent = types::ProjectResourceParent {
        project_id: ProjectId {
            value: PROJECT.to_owned(),
        }
        .into(),
    };
    let person = |id: &str| types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
            principal_id: types::PrincipalId { value: id.to_owned() }.into(),
        }))),
    };
    let context = tenant_context(TENANT, "alice");
    let consent = ConsentContext {
        tenant: TENANT.to_owned(),
        principal: context.principal.clone(),
    };
    let own = ConnectionAuthority {
        resource_parent: parent.clone(),
        owner: person("alice"),
    };
    let other = ConnectionAuthority {
        resource_parent: parent.clone(),
        owner: person("bob"),
    };
    let gate = |access: bool| {
        let facts = admission_facts(TENANT, person_fact(TENANT, "alice"));
        admission(FixtureAuthority::new(
            facts.clone(),
            AuthorityFacts {
                project: Some(project_fact(TENANT, PROJECT)),
                grants: if access {
                    BTreeSet::from([AuthorityGrant::ProjectAccess {
                        tenant: TENANT.to_owned(),
                        project: PROJECT.to_owned(),
                    }])
                } else {
                    BTreeSet::new()
                },
                admission: facts,
            },
        ))
    };
    for action in [ConnectionAction::ReadStatus, ConnectionAction::Disconnect] {
        assert_eq!(gate(true).authorize_owner(&context, action, &own), Ok(()));
        assert_eq!(
            gate(true).authorize_owner(&context, action, &other),
            Err(ConnectionControlError::PermissionDenied)
        );
        assert_eq!(
            gate(false).authorize_owner(&context, action, &own),
            Err(ConnectionControlError::PermissionDenied)
        );
    }
    let live = gate(true).personal_consent();
    let withdrawn = gate(false).personal_consent();
    for action in [ConsentAction::StartConnect, ConsentAction::Reconnect] {
        assert!(live.authorize(&consent, action, &parent, Some(&own.owner)).is_ok());
        assert!(matches!(
            live.authorize(&consent, action, &parent, Some(&other.owner)),
            Err(ConsentError::PermissionDenied)
        ));
        assert!(matches!(
            withdrawn.authorize(&consent, action, &parent, Some(&own.owner)),
            Err(ConsentError::PermissionDenied)
        ));
    }
    assert!(
        live.authorize(&consent, ConsentAction::Reconnect, &parent, None)
            .is_ok()
    );
    assert!(matches!(
        live.authorize(&consent, ConsentAction::StartConnect, &parent, None),
        Err(ConsentError::PermissionDenied)
    ));
    assert!(matches!(
        live.authorize(&consent, ConsentAction::CancelConnect, &parent, Some(&own.owner)),
        Err(ConsentError::PermissionDenied)
    ));
}

#[test]
fn dependency_failure_fails_closed() {
    let unavailable = FixtureAuthority {
        admission: Err(AuthorityError::Unavailable),
        action: Err(AuthorityError::Unavailable),
    };
    let unavailable_admission = admission(unavailable);
    assert!(
        authenticate(
            &unavailable_admission,
            &subject(
                TENANT,
                "person",
                "alice",
                "ProviderConfigurationService",
                "PublishConnectorRelease"
            )
        )
        .is_err()
    );
    assert_eq!(
        unavailable_admission.authorize(
            &tenant_context(TENANT, "alice"),
            AdminAction::ReadApp,
            &project_app_parent(PROJECT)
        ),
        Err(AdminError::Unavailable(
            "connector authority facts are unavailable".to_owned()
        ))
    );

    let denied = FixtureAuthority {
        admission: Err(AuthorityError::Denied),
        action: Err(AuthorityError::Denied),
    };
    let denied_admission = admission(denied);
    assert!(
        authenticate(
            &denied_admission,
            &subject(
                TENANT,
                "person",
                "alice",
                "ProviderConfigurationService",
                "PublishConnectorRelease"
            )
        )
        .is_err()
    );
    assert_eq!(
        denied_admission.authorize(
            &tenant_context(TENANT, "alice"),
            AdminAction::ReadApp,
            &project_app_parent(PROJECT)
        ),
        Err(AdminError::PermissionDenied)
    );
}

#[test]
fn hashed_subject_principal_id_is_compared_in_subject_form() {
    let token = SubjectPrincipalId::from(&PrincipalId::new("alice.smith").expect("principal id"));
    let authority = FixtureAuthority::new(
        admission_facts(TENANT, person_fact(TENANT, token.as_str())),
        AuthorityFacts::default(),
    );
    let admission = admission(authority);

    let context = authenticate(
        &admission,
        &subject(
            TENANT,
            "person",
            token.as_str(),
            "ProviderConfigurationService",
            "PublishConnectorRelease",
        ),
    )
    .expect("admitted");

    assert_eq!(context.principal, token.as_str());
}

#[test]
fn invalid_configuration_is_refused() {
    let authority = FixtureAuthority::new(AdmissionFacts::default(), AuthorityFacts::default());
    assert!(OperatorAdmission::new("bad prefix", TenantBinding::Subject, authority.clone()).is_err());
    assert!(OperatorAdmission::new("connector", TenantBinding::Fixed("bad tenant".to_owned()), authority).is_err());
}
