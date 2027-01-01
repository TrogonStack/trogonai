use buffa::MessageField;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ApiDestinationId, ProjectOwner, ProxyBindingId,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadRole;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{PolicyRuleKind, PolicyRuleRef, policy_subject};
use trogonai_policy_proto::connection_permissions::v1alpha1::{ConnectionCeiling, WorkloadPurpose, connection_target};

use super::*;

fn timestamp(seconds: i64) -> Timestamp {
    Timestamp {
        seconds,
        ..Default::default()
    }
}

fn digest(byte: u8) -> types::Digest {
    types::Digest {
        algorithm: "sha256".to_owned(),
        value: vec![byte; 32],
    }
}

fn account(value: &str) -> ProviderAccountRef {
    ProviderAccountRef {
        account: Some(types::provider_account_ref::Account::SlackTeamId(value.to_owned())),
    }
}

fn parent() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId {
            value: "custody-project".to_owned(),
        }
        .into(),
    }
}

fn principal() -> WorkloadPrincipal {
    WorkloadPrincipal {
        spiffe_id: "spiffe://example.test/ns/files/sa/worker".to_owned(),
        tenant: "tenant-a".to_owned(),
        project: "files-project".to_owned(),
        role: WorkloadRole::Files.into(),
        application_id: None,
    }
}

fn caller() -> WorkloadCaller {
    WorkloadCaller {
        principal: principal(),
        registration_expires_at: timestamp(10_000),
        confirmation_key_thumbprint: digest(9),
    }
}

fn upstream() -> EgressHost {
    EgressHost {
        host: "slack.com".to_owned(),
        port: 443,
    }
}

fn release_ref() -> types::ConnectorReleaseRef {
    types::ConnectorReleaseRef {
        release_id: MessageField::some(types::ConnectorReleaseId {
            value: "release-1".to_owned(),
        }),
        definition_digest: MessageField::some(digest(4)),
        resource_parent: MessageField::some(types::ConnectorReleaseParent {
            connector_id: MessageField::some(types::ConnectorId {
                value: "slack".to_owned(),
            }),
        }),
    }
}

fn connection_ref() -> types::ConnectionRef {
    types::ConnectionRef {
        connection_id: MessageField::some(types::ConnectionId {
            value: "connection-1".to_owned(),
        }),
        configuration_digest: MessageField::some(digest(3)),
        connector_release_ref: MessageField::some(release_ref()),
        resource_parent: MessageField::some(parent()),
    }
}

fn proxy_binding() -> types::ProxyBinding {
    types::ProxyBinding {
        binding_id: MessageField::some(ProxyBindingId {
            value: "slack-api".to_owned(),
        }),
        relay_origin: "https://relay.example.test".to_owned(),
        upstream: MessageField::some(upstream()),
        credential_role: MessageField::some(types::CredentialRoleName {
            value: "bot".to_owned(),
        }),
        api_destination_id: MessageField::some(ApiDestinationId {
            value: "slack-api".to_owned(),
        }),
        transport_profile: types::HttpTransportProfile::FiniteBufferedHttpsV1.into(),
    }
}

fn release_rule(path_prefix: &str) -> types::HttpRequestRule {
    types::HttpRequestRule {
        host: MessageField::some(upstream()),
        methods: vec![types::HttpMethod::Get.into()],
        path_prefix: path_prefix.to_owned(),
    }
}

fn release() -> WorkloadReleaseFacts {
    WorkloadReleaseFacts {
        connector_release_ref: release_ref(),
        connector_id: types::ConnectorId {
            value: "slack".to_owned(),
        },
        api_destination_id: ApiDestinationId {
            value: "slack-api".to_owned(),
        },
        transport_profile: types::HttpTransportProfile::FiniteBufferedHttpsV1,
        model: None,
        file_import_rules: vec![release_rule("/api/files.info")],
    }
}

fn project_owner() -> ConnectionOwner {
    ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Project(Box::new(ProjectOwner {
            project_id: parent().project_id,
        }))),
    }
}

fn person_owner() -> ConnectionOwner {
    ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
            principal_id: types::PrincipalId {
                value: "person-1".to_owned(),
            }
            .into(),
        }))),
    }
}

fn base_permit() -> WorkloadPermitFacts {
    WorkloadPermitFacts {
        subject: PolicySubject {
            subject: Some(policy_subject::Subject::Workload(WorkloadRole::Files.into())),
        },
        target: ConnectionTarget {
            target: Some(connection_target::Target::ConnectionId(Box::new(types::ConnectionId {
                value: "connection-1".to_owned(),
            }))),
        },
        modes: vec![ConnectionUseMode::HttpProxy],
        purposes: vec![WorkloadPurpose::FileImport],
        ceiling: None,
        rule_ref: PolicyRuleRef {
            kind: PolicyRuleKind::ConnectionPermission.into(),
            subject: MessageField::some(PolicySubject {
                subject: Some(policy_subject::Subject::Workload(WorkloadRole::Files.into())),
            }),
            stream_revision: 7,
        },
        grantor: None,
    }
}

fn base_facts() -> WorkloadGrantFacts {
    WorkloadGrantFacts {
        tenant_id: "tenant-a".to_owned(),
        resource_parent: parent(),
        workload_project: "files-project".to_owned(),
        connection: WorkloadConnectionFacts {
            connection_ref: connection_ref(),
            authorization_generation: 3,
            active: true,
            anonymous: false,
            provider_account: Some(account("T123")),
            granted_scopes: vec![types::ProviderScope {
                value: "files:read".to_owned(),
            }],
        },
        owner: project_owner(),
        release: release(),
        permit: Some(base_permit()),
        proxy_binding: proxy_binding(),
    }
}

fn base_request() -> FileImportGrantRequest {
    FileImportGrantRequest {
        grant_id: types::ConnectionGrantId {
            value: "grant-1".to_owned(),
        },
        connection_ref: connection_ref(),
        proxy_binding_id: ProxyBindingId {
            value: "slack-api".to_owned(),
        },
        purpose: WorkloadPurpose::FileImport,
        provider_account: Some(account("T123")),
        expires_at: timestamp(1_300),
    }
}

fn now() -> Timestamp {
    timestamp(1_000)
}

#[test]
fn issuance_binds_the_caller_and_release_rules() {
    let terms = decide_file_import_grant(&base_facts(), &caller(), &base_request(), &now()).unwrap();
    let holder = workload_holder(&terms).unwrap();
    assert_eq!(holder.principal.as_option(), Some(&principal()));
    assert_eq!(holder.purpose.as_known(), Some(WorkloadPurpose::FileImport));
    assert_eq!(holder.provider_account.as_option(), Some(&account("T123")));
    assert_eq!(terms.confirmation_key_thumbprint.as_option(), Some(&digest(9)));
    assert_eq!(terms.mode.as_known(), Some(ConnectionUseMode::HttpProxy));
    assert_eq!(terms.audience.as_known(), Some(v1::ConnectionGrantAudience::HttpProxy));
    assert_eq!(terms.authorization_generation, 3);
    assert_eq!(
        terms
            .authority_ceiling
            .as_option()
            .and_then(|ceiling| ceiling.http_requests.as_option())
            .map(|restrictions| restrictions.rules.as_slice()),
        Some(&[release_rule("/api/files.info")][..])
    );
}

#[test]
fn issuance_refuses_mismatched_connection_and_binding_targets() {
    let mut request = base_request();
    request.connection_ref.configuration_digest = MessageField::some(digest(8));
    assert_eq!(
        decide_file_import_grant(&base_facts(), &caller(), &request, &now()),
        Err(WorkloadGrantError::ConnectionTargetMismatch)
    );

    let mut request = base_request();
    request.proxy_binding_id.value = "other-binding".to_owned();
    assert_eq!(
        decide_file_import_grant(&base_facts(), &caller(), &request, &now()),
        Err(WorkloadGrantError::BindingTargetMismatch)
    );
}

#[test]
fn renewal_extends_expiry_and_refuses_another_replica() {
    let existing = decide_file_import_grant(&base_facts(), &caller(), &base_request(), &now()).unwrap();
    let renewal = FileImportGrantRequest {
        expires_at: timestamp(1_400),
        ..base_request()
    };
    let renewed = renew_file_import_grant(&existing, &base_facts(), &caller(), &renewal, &timestamp(1_100)).unwrap();
    assert_eq!(renewed.expires_at.as_option(), Some(&timestamp(1_400)));

    let mut other = caller();
    other.principal.spiffe_id = "spiffe://example.test/ns/files/sa/worker-2".to_owned();
    assert_eq!(
        renew_file_import_grant(&existing, &base_facts(), &other, &renewal, &timestamp(1_100)),
        Err(WorkloadGrantError::CallerMismatch)
    );

    let mut other_key = caller();
    other_key.confirmation_key_thumbprint = digest(8);
    assert_eq!(
        renew_file_import_grant(&existing, &base_facts(), &other_key, &renewal, &timestamp(1_100)),
        Err(WorkloadGrantError::CallerMismatch)
    );
}

#[test]
fn renewal_is_refused_at_or_after_current_expiry() {
    let existing = decide_file_import_grant(&base_facts(), &caller(), &base_request(), &now()).unwrap();
    let renewal = FileImportGrantRequest {
        expires_at: timestamp(1_400),
        ..base_request()
    };
    assert_eq!(
        renew_file_import_grant(&existing, &base_facts(), &caller(), &renewal, &timestamp(1_300)),
        Err(WorkloadGrantError::RenewalAfterExpiry)
    );
}

#[test]
fn refuses_the_wrong_purpose() {
    let request = FileImportGrantRequest {
        purpose: WorkloadPurpose::Unspecified,
        ..base_request()
    };
    assert_eq!(
        decide_file_import_grant(&base_facts(), &caller(), &request, &now()),
        Err(WorkloadGrantError::WrongPurpose)
    );
}

#[test]
fn refuses_a_provider_account_mismatch() {
    let request = FileImportGrantRequest {
        provider_account: Some(account("T999")),
        ..base_request()
    };
    assert_eq!(
        decide_file_import_grant(&base_facts(), &caller(), &request, &now()),
        Err(WorkloadGrantError::ProviderAccountMismatch)
    );
}

#[test]
fn anonymous_connections_carry_no_provider_account() {
    let mut facts = base_facts();
    facts.connection.anonymous = true;
    facts.connection.provider_account = None;
    facts.proxy_binding.credential_role = MessageField::none();
    let request = FileImportGrantRequest {
        provider_account: None,
        ..base_request()
    };
    let terms = decide_file_import_grant(&facts, &caller(), &request, &now()).unwrap();
    assert!(workload_holder(&terms).unwrap().provider_account.is_unset());

    facts.connection.provider_account = Some(account("T123"));
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &request, &now()),
        Err(WorkloadGrantError::ProviderAccountMismatch)
    );

    facts.connection.provider_account = None;
    facts.proxy_binding.credential_role = MessageField::some(types::CredentialRoleName {
        value: "bot".to_owned(),
    });
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &request, &now()),
        Err(WorkloadGrantError::BindingMismatch)
    );
}

#[test]
fn refuses_a_missing_or_mismatched_permit() {
    let mut facts = base_facts();
    facts.permit = None;
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::PermitMissing)
    );

    let mut facts = base_facts();
    let mut permit = base_permit();
    permit.subject = PolicySubject {
        subject: Some(policy_subject::Subject::Workload(WorkloadRole::Agent.into())),
    };
    facts.permit = Some(permit);
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::PermitSubjectMismatch)
    );

    let mut facts = base_facts();
    let mut permit = base_permit();
    permit.purposes = vec![WorkloadPurpose::Unspecified];
    facts.permit = Some(permit);
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::PermitPurposeMissing)
    );

    let mut facts = base_facts();
    let mut permit = base_permit();
    permit.modes = vec![ConnectionUseMode::McpSession];
    facts.permit = Some(permit);
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::PermitModeMissing)
    );

    let mut facts = base_facts();
    let mut permit = base_permit();
    permit.modes = Vec::new();
    facts.permit = Some(permit);
    assert!(decide_file_import_grant(&facts, &caller(), &base_request(), &now()).is_ok());

    let mut facts = base_facts();
    let mut permit = base_permit();
    permit.rule_ref.subject = MessageField::some(PolicySubject {
        subject: Some(policy_subject::Subject::Workload(WorkloadRole::Agent.into())),
    });
    facts.permit = Some(permit);
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::PermitSubjectMismatch)
    );
}

#[test]
fn permit_targets_match_the_exact_connection_or_custody_project() {
    let mut facts = base_facts();
    let mut permit = base_permit();
    permit.target = ConnectionTarget {
        target: Some(connection_target::Target::Under(Box::new(
            trogonai_policy_proto::connection_permissions::v1alpha1::ConnectionsUnder {
                project_id: MessageField::some(parent().project_id.as_option().unwrap().clone()),
            },
        ))),
    };
    facts.permit = Some(permit);
    assert!(decide_file_import_grant(&facts, &caller(), &base_request(), &now()).is_ok());

    let mut facts = base_facts();
    let mut permit = base_permit();
    permit.target = ConnectionTarget {
        target: Some(connection_target::Target::ConnectionId(Box::new(types::ConnectionId {
            value: "connection-2".to_owned(),
        }))),
    };
    facts.permit = Some(permit);
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::PermitTargetMismatch)
    );

    let mut facts = base_facts();
    let mut permit = base_permit();
    permit.target = ConnectionTarget {
        target: Some(connection_target::Target::Under(Box::new(
            trogonai_policy_proto::connection_permissions::v1alpha1::ConnectionsUnder {
                project_id: MessageField::some(
                    trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId {
                        value: "other-project".to_owned(),
                    },
                ),
            },
        ))),
    };
    facts.permit = Some(permit);
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::PermitTargetMismatch)
    );

    let mut facts = base_facts();
    facts.owner = person_owner();
    let mut permit = base_permit();
    permit.target = ConnectionTarget {
        target: Some(connection_target::Target::Under(Box::new(
            trogonai_policy_proto::connection_permissions::v1alpha1::ConnectionsUnder {
                project_id: MessageField::some(parent().project_id.as_option().unwrap().clone()),
            },
        ))),
    };
    facts.permit = Some(permit);
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::PermitOwnerMismatch)
    );

    let mut facts = base_facts();
    facts.owner = person_owner();
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::PermitOwnerMismatch)
    );
    let mut permit = base_permit();
    permit.grantor = Some(types::PrincipalId {
        value: "person-1".to_owned(),
    });
    facts.permit = Some(permit);
    assert!(decide_file_import_grant(&facts, &caller(), &base_request(), &now()).is_ok());
}

#[test]
fn permit_connector_and_scopes_must_match() {
    let mut facts = base_facts();
    let mut permit = base_permit();
    permit.ceiling = Some(ConnectionCeiling {
        connector_id: MessageField::some(types::ConnectorId {
            value: "other".to_owned(),
        }),
        scopes: Vec::new(),
        mcp_tools: Vec::new(),
        http_requests: MessageField::none(),
    });
    facts.permit = Some(permit);
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::PermitConnectorMismatch)
    );

    let mut facts = base_facts();
    let mut permit = base_permit();
    permit.ceiling = Some(ConnectionCeiling {
        connector_id: MessageField::some(types::ConnectorId {
            value: "slack".to_owned(),
        }),
        scopes: vec![types::ProviderScope {
            value: "files:read".to_owned(),
        }],
        mcp_tools: Vec::new(),
        http_requests: MessageField::none(),
    });
    facts.connection.granted_scopes = vec![
        types::ProviderScope {
            value: "files:read".to_owned(),
        },
        types::ProviderScope {
            value: "files:write".to_owned(),
        },
    ];
    facts.permit = Some(permit);
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::PermitScopeExceeded)
    );

    let mut facts = base_facts();
    facts.connection.granted_scopes = vec![types::ProviderScope {
        value: "files:read".to_owned(),
    }];
    let mut permit = base_permit();
    permit.ceiling = Some(ConnectionCeiling {
        connector_id: MessageField::some(types::ConnectorId {
            value: "slack".to_owned(),
        }),
        scopes: vec![
            types::ProviderScope {
                value: "files:read".to_owned(),
            },
            types::ProviderScope {
                value: "files:write".to_owned(),
            },
        ],
        mcp_tools: Vec::new(),
        http_requests: MessageField::none(),
    });
    facts.permit = Some(permit);
    assert!(decide_file_import_grant(&facts, &caller(), &base_request(), &now()).is_ok());
}

#[test]
fn permit_ceiling_must_apply_to_http_proxy() {
    let mut facts = base_facts();
    let mut permit = base_permit();
    permit.modes = vec![ConnectionUseMode::HttpProxy, ConnectionUseMode::McpSession];
    permit.ceiling = Some(ConnectionCeiling {
        connector_id: MessageField::some(types::ConnectorId {
            value: "slack".to_owned(),
        }),
        scopes: Vec::new(),
        mcp_tools: vec![types::McpToolName {
            value: "conversations.history".to_owned(),
        }],
        http_requests: MessageField::none(),
    });
    facts.permit = Some(permit);
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::PermitCeilingModeMissing)
    );
}

#[test]
fn owner_facts_must_be_present_and_match_the_custody_project() {
    let mut facts = base_facts();
    facts.owner.owner = None;
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::PermitOwnerMismatch)
    );

    let mut facts = base_facts();
    facts.owner = ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
            project_id: MessageField::some(
                trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId {
                    value: "other-project".to_owned(),
                },
            ),
        }))),
    };
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::PermitOwnerMismatch)
    );

    let mut facts = base_facts();
    facts.owner = ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Workspace(Box::new(
            types::WorkspaceOwner {
                workspace: MessageField::some(trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId {
                    value: "workspace-1".to_owned(),
                }),
            },
        ))),
    };
    assert!(decide_file_import_grant(&facts, &caller(), &base_request(), &now()).is_ok());
}

#[test]
fn refuses_missing_or_invalid_release_rules() {
    let mut facts = base_facts();
    facts.release.file_import_rules = Vec::new();
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::ReleaseRuleMissing)
    );

    let mut facts = base_facts();
    facts.release.file_import_rules = vec![types::HttpRequestRule {
        methods: vec![types::HttpMethod::Post.into()],
        ..release_rule("/api/files.info")
    }];
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::ReleaseRuleInvalid)
    );

    let mut facts = base_facts();
    facts.release.file_import_rules = vec![types::HttpRequestRule {
        host: MessageField::some(EgressHost {
            host: "evil.example.test".to_owned(),
            port: 443,
        }),
        ..release_rule("/api/files.info")
    }];
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::ReleaseRuleInvalid)
    );

    let mut facts = base_facts();
    facts.release.file_import_rules = vec![types::HttpRequestRule {
        path_prefix: "/api/files.info?download=1".to_owned(),
        ..release_rule("/api/files.info")
    }];
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::ReleaseRuleInvalid)
    );
}

#[test]
fn refuses_mismatched_connection_release_and_binding() {
    let mut facts = base_facts();
    facts.connection.connection_ref.resource_parent = MessageField::some(types::ProjectResourceParent {
        project_id: MessageField::some(
            trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId {
                value: "other-project".to_owned(),
            },
        ),
    });
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::ConnectionParentMismatch)
    );

    let mut facts = base_facts();
    facts.connection.connection_ref.connector_release_ref = MessageField::some(types::ConnectorReleaseRef {
        release_id: MessageField::some(types::ConnectorReleaseId {
            value: "release-2".to_owned(),
        }),
        ..release_ref()
    });
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::ReleaseMismatch)
    );

    let mut facts = base_facts();
    facts.release.api_destination_id = ApiDestinationId {
        value: "other-destination".to_owned(),
    };
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::BindingMismatch)
    );

    let mut facts = base_facts();
    facts.proxy_binding.transport_profile = types::HttpTransportProfile::Unspecified.into();
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::BindingMismatch)
    );
}

#[test]
fn the_permit_ceiling_narrows_the_release_rules() {
    let mut facts = base_facts();
    facts.release.file_import_rules = vec![release_rule("/api/"), release_rule("/api/conversations.history")];
    let mut permit = base_permit();
    permit.ceiling = Some(ConnectionCeiling {
        connector_id: MessageField::some(types::ConnectorId {
            value: "slack".to_owned(),
        }),
        scopes: Vec::new(),
        mcp_tools: Vec::new(),
        http_requests: MessageField::some(types::HttpRequestRestrictions {
            rules: vec![release_rule("/api/files.info")],
        }),
    });
    facts.permit = Some(permit);
    let terms = decide_file_import_grant(&facts, &caller(), &base_request(), &now()).unwrap();
    assert_eq!(
        terms
            .authority_ceiling
            .as_option()
            .and_then(|ceiling| ceiling.http_requests.as_option())
            .map(|restrictions| restrictions.rules.as_slice()),
        Some(&[release_rule("/api/files.info")][..])
    );
}

#[test]
fn a_permit_ceiling_without_overlap_refuses_issuance() {
    let mut facts = base_facts();
    let mut permit = base_permit();
    permit.ceiling = Some(ConnectionCeiling {
        connector_id: MessageField::some(types::ConnectorId {
            value: "slack".to_owned(),
        }),
        scopes: Vec::new(),
        mcp_tools: Vec::new(),
        http_requests: MessageField::some(types::HttpRequestRestrictions {
            rules: vec![release_rule("/api/conversations.history")],
        }),
    });
    facts.permit = Some(permit);
    assert_eq!(
        decide_file_import_grant(&facts, &caller(), &base_request(), &now()),
        Err(WorkloadGrantError::AuthorityCeilingEmpty)
    );
}

#[test]
fn expiry_is_bounded_by_five_minutes_and_the_principal() {
    let mut request = base_request();
    request.expires_at = timestamp(1_301);
    assert_eq!(
        decide_file_import_grant(&base_facts(), &caller(), &request, &now()),
        Err(WorkloadGrantError::ExpiryOutOfBounds)
    );

    let mut caller = caller();
    caller.registration_expires_at = timestamp(1_200);
    assert_eq!(
        decide_file_import_grant(&base_facts(), &caller, &base_request(), &now()),
        Err(WorkloadGrantError::ExpiryOutOfBounds)
    );
}

#[test]
fn validation_detects_stale_connection_facts() {
    let existing = decide_file_import_grant(&base_facts(), &caller(), &base_request(), &now()).unwrap();
    let mut facts = base_facts();
    facts.connection.authorization_generation = 4;
    assert_eq!(
        validate_file_import_grant(&existing, &facts, &caller(), &now()),
        Err(WorkloadGrantError::RenewalChangedTerms)
    );
}

#[test]
fn validation_refuses_a_changed_proxy_binding() {
    let existing = decide_file_import_grant(&base_facts(), &caller(), &base_request(), &now()).unwrap();
    let mut facts = base_facts();
    facts.proxy_binding.binding_id = MessageField::some(ProxyBindingId {
        value: "other-binding".to_owned(),
    });
    assert_eq!(
        validate_file_import_grant(&existing, &facts, &caller(), &now()),
        Err(WorkloadGrantError::BindingTargetMismatch)
    );
}

#[test]
fn only_workload_reasons_revoke_a_workload_grant() {
    for reason in [
        v1::ConnectionGrantRevocationReason::ConnectionRevoked,
        v1::ConnectionGrantRevocationReason::PermitRemoved,
    ] {
        assert_eq!(validate_workload_revocation(reason), Ok(()));
    }
    assert_eq!(
        validate_workload_revocation(v1::ConnectionGrantRevocationReason::Orphaned),
        Err(WorkloadGrantError::InvalidRevocationReason)
    );
    assert_eq!(
        validate_workload_revocation(v1::ConnectionGrantRevocationReason::AttemptEnded),
        Err(WorkloadGrantError::InvalidRevocationReason)
    );
}
