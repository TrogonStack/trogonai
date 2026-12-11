use buffa::MessageField;
use trogonai_proto::connections::types::v1alpha1::{ApiDestinationId, ProxyBindingId};
use trogonai_proto::platform::workload_identity::v1alpha1::WorkloadRole;
use trogonai_proto::policy::connection_permissions::v1alpha1::ConnectionCeiling;
use trogonai_proto::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_proto::policy::subjects::v1alpha1::{PolicyRuleKind, PolicyRuleRef, policy_subject};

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

fn account(value: &str) -> ProviderIdentityComponent {
    ProviderIdentityComponent {
        value: value.to_owned(),
    }
}

fn parent() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: trogonai_proto::projects::projects::v1alpha1::ProjectId {
            value: "custody-project".to_owned(),
        }
        .into(),
    }
}

fn registration() -> RegistrationBinding {
    RegistrationBinding {
        spiffe_id: "spiffe://example.test/ns/files/sa/worker".to_owned(),
        tenant: "tenant-a".to_owned(),
        project: "files-project".to_owned(),
        role: WorkloadRole::Files.into(),
        application_id: None,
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

fn upstream() -> EgressHost {
    EgressHost {
        host: "slack.com".to_owned(),
        port: 443,
    }
}

fn release_rule(path_prefix: &str) -> types::HttpRequestRule {
    types::HttpRequestRule {
        host: MessageField::some(upstream()),
        methods: vec![HttpMethod::Get.into()],
        path_prefix: path_prefix.to_owned(),
    }
}

fn base_permit() -> WorkloadPermitFacts {
    WorkloadPermitFacts {
        subject: PolicySubject {
            subject: Some(policy_subject::Subject::WorkloadRole(WorkloadRole::Files.into())),
        },
        purposes: vec![WorkloadPurpose::FileImport],
        ceiling: None,
        rule_ref: PolicyRuleRef {
            kind: PolicyRuleKind::ConnectionPermission.into(),
            subject: MessageField::some(PolicySubject {
                subject: Some(policy_subject::Subject::WorkloadRole(WorkloadRole::Files.into())),
            }),
            stream_revision: 7,
        },
    }
}

fn base_facts() -> WorkloadGrantFacts {
    WorkloadGrantFacts {
        tenant_id: "tenant-a".to_owned(),
        resource_parent: parent(),
        registration: registration(),
        registration_expires_at: timestamp(10_000),
        connection: WorkloadConnectionFacts {
            connection_ref: types::ConnectionRef::default(),
            authorization_generation: 3,
            active: true,
            anonymous: false,
            provider_account: Some(account("T123")),
            file_import_rules: vec![release_rule("/api/files.info")],
        },
        permit: Some(base_permit()),
        scopes: Vec::new(),
        proxy_binding: proxy_binding(),
        confirmation_key_thumbprint: digest(9),
    }
}

fn base_request() -> FileImportGrantRequest {
    FileImportGrantRequest {
        grant_id: types::ConnectionGrantId {
            value: "grant-1".to_owned(),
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
fn issuance_builds_a_workload_held_grant_from_release_rules() {
    let terms = decide_file_import_grant(&base_facts(), &base_request(), &now()).unwrap();
    let holder = terms.workload_holder().unwrap();
    assert_eq!(holder.workload.as_option(), Some(&registration()));
    assert_eq!(holder.purpose.as_known(), Some(WorkloadPurpose::FileImport));
    assert_eq!(holder.provider_account.as_option(), Some(&account("T123")));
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
fn renewal_extends_expiry_and_reruns_the_issuance_checks() {
    let existing = decide_file_import_grant(&base_facts(), &base_request(), &now()).unwrap();
    let renewal = FileImportGrantRequest {
        expires_at: timestamp(1_400),
        ..base_request()
    };
    let renewed = renew_file_import_grant(&existing, &base_facts(), &renewal, &timestamp(1_100)).unwrap();
    assert_eq!(renewed.expires_at.as_option(), Some(&timestamp(1_400)));

    let other_account = FileImportGrantRequest {
        provider_account: Some(account("T999")),
        ..renewal
    };
    assert_eq!(
        renew_file_import_grant(&existing, &base_facts(), &other_account, &timestamp(1_100)),
        Err(WorkloadGrantError::ProviderAccountMismatch)
    );
}

#[test]
fn refuses_the_wrong_purpose() {
    let request = FileImportGrantRequest {
        purpose: WorkloadPurpose::Unspecified,
        ..base_request()
    };
    assert_eq!(
        decide_file_import_grant(&base_facts(), &request, &now()),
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
        decide_file_import_grant(&base_facts(), &request, &now()),
        Err(WorkloadGrantError::ProviderAccountMismatch)
    );
}

#[test]
fn anonymous_connections_carry_no_provider_account() {
    let mut facts = base_facts();
    facts.connection.anonymous = true;
    facts.connection.provider_account = None;
    let request = FileImportGrantRequest {
        provider_account: None,
        ..base_request()
    };
    let terms = decide_file_import_grant(&facts, &request, &now()).unwrap();
    assert!(terms.workload_holder().unwrap().provider_account.is_unset());
}

#[test]
fn refuses_a_missing_or_mismatched_permit() {
    let mut facts = base_facts();
    facts.permit = None;
    assert_eq!(
        decide_file_import_grant(&facts, &base_request(), &now()),
        Err(WorkloadGrantError::PermitMissing)
    );

    let mut facts = base_facts();
    let mut permit = base_permit();
    permit.subject = PolicySubject {
        subject: Some(policy_subject::Subject::WorkloadRole(WorkloadRole::Agent.into())),
    };
    facts.permit = Some(permit);
    assert_eq!(
        decide_file_import_grant(&facts, &base_request(), &now()),
        Err(WorkloadGrantError::PermitSubjectMismatch)
    );

    let mut facts = base_facts();
    let mut permit = base_permit();
    permit.purposes = vec![WorkloadPurpose::Unspecified];
    facts.permit = Some(permit);
    assert_eq!(
        decide_file_import_grant(&facts, &base_request(), &now()),
        Err(WorkloadGrantError::PermitPurposeMissing)
    );
}

#[test]
fn refuses_missing_or_invalid_release_rules() {
    let mut facts = base_facts();
    facts.connection.file_import_rules = Vec::new();
    assert_eq!(
        decide_file_import_grant(&facts, &base_request(), &now()),
        Err(WorkloadGrantError::ReleaseRuleMissing)
    );

    let mut facts = base_facts();
    facts.connection.file_import_rules = vec![types::HttpRequestRule {
        methods: vec![HttpMethod::Post.into()],
        ..release_rule("/api/files.info")
    }];
    assert_eq!(
        decide_file_import_grant(&facts, &base_request(), &now()),
        Err(WorkloadGrantError::ReleaseRuleInvalid)
    );

    let mut facts = base_facts();
    facts.connection.file_import_rules = vec![types::HttpRequestRule {
        host: MessageField::some(EgressHost {
            host: "evil.example.test".to_owned(),
            port: 443,
        }),
        ..release_rule("/api/files.info")
    }];
    assert_eq!(
        decide_file_import_grant(&facts, &base_request(), &now()),
        Err(WorkloadGrantError::ReleaseRuleInvalid)
    );
}

#[test]
fn the_permit_ceiling_narrows_the_release_rules() {
    let mut facts = base_facts();
    facts.connection.file_import_rules = vec![
        release_rule("/api/files.info"),
        release_rule("/api/conversations.history"),
    ];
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
    let terms = decide_file_import_grant(&facts, &base_request(), &now()).unwrap();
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
        decide_file_import_grant(&facts, &base_request(), &now()),
        Err(WorkloadGrantError::AuthorityCeilingEmpty)
    );
}

#[test]
fn expiry_is_bounded_by_five_minutes_and_the_registration() {
    let mut request = base_request();
    request.expires_at = timestamp(1_301);
    assert_eq!(
        decide_file_import_grant(&base_facts(), &request, &now()),
        Err(WorkloadGrantError::ExpiryOutOfBounds)
    );

    let mut facts = base_facts();
    facts.registration_expires_at = timestamp(1_200);
    assert_eq!(
        decide_file_import_grant(&facts, &base_request(), &now()),
        Err(WorkloadGrantError::ExpiryOutOfBounds)
    );
}

#[test]
fn validation_detects_a_changed_connection_reference() {
    let existing = decide_file_import_grant(&base_facts(), &base_request(), &now()).unwrap();
    let mut facts = base_facts();
    facts.connection.authorization_generation = 4;
    assert_eq!(
        validate_file_import_grant(&existing, &facts, &now()),
        Err(WorkloadGrantError::RenewalChangedTerms)
    );
}

#[test]
fn only_registration_end_revokes_a_workload_grant() {
    assert_eq!(
        validate_workload_revocation(v1::ConnectionGrantRevocationReason::WorkloadRegistrationEnded),
        Ok(())
    );
    assert_eq!(
        validate_workload_revocation(v1::ConnectionGrantRevocationReason::Orphaned),
        Err(WorkloadGrantError::InvalidRevocationReason)
    );
}
