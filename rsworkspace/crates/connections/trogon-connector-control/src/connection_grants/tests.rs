use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogon_decider::{EventData, EventDecode as _, EventEncode as _, EventType as _, Evolve as _};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    self as types, ConnectionUseMode, ProviderAccountRef, provider_account_ref,
};
use trogonai_connections_proto::grants::v1alpha1 as v1;
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::AgentRevisionRef;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::{WorkloadPrincipal, WorkloadRole};
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{
    PolicyRuleKind, PolicyRuleRef, PolicySubject, policy_subject,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

use super::{ConnectionGrantEvent, ConnectionGrantEvolveError, ConnectionGrantState, ConnectionGrantTerminalReason};

fn project(value: &str) -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: value.to_owned(),
        }
        .into(),
    }
}

fn grant_id(value: &str) -> types::ConnectionGrantId {
    types::ConnectionGrantId {
        value: value.to_owned(),
    }
}

fn terms(parent: &types::ProjectResourceParent, expires_at: i64) -> v1::ConnectionGrantTerms {
    v1::ConnectionGrantTerms {
        connection_ref: MessageField::some(types::ConnectionRef::default()),
        authorization_generation: 1,
        authority_ceiling: MessageField::some(types::AuthorityCeiling::default()),
        mode: ConnectionUseMode::HttpProxy.into(),
        confirmation_key_thumbprint: MessageField::some(types::Digest::default()),
        audience: v1::ConnectionGrantAudience::HttpProxy.into(),
        admitting_permit_ref: MessageField::some(PolicyRuleRef {
            kind: PolicyRuleKind::ConnectionPermission.into(),
            subject: MessageField::some(PolicySubject {
                subject: Some(policy_subject::Subject::Node(Box::new(
                    trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId {
                        value: "node-1".to_owned(),
                    },
                ))),
            }),
            stream_revision: 1,
        }),
        expires_at: MessageField::some(Timestamp {
            seconds: expires_at,
            ..Default::default()
        }),
        resource_parent: MessageField::some(parent.clone()),
        holder: Some(v1::connection_grant_terms::Holder::SessionAttempt(Box::new(
            v1::SessionAttemptHolder {
                session_id: MessageField::some(SessionId {
                    value: "session-1".to_owned(),
                }),
                execution_attempt_id: "attempt-1".to_owned(),
                agent_revision_ref: MessageField::some(AgentRevisionRef::default()),
                plan_digest: MessageField::some(types::Digest::default()),
            },
        ))),
        ..Default::default()
    }
}

fn prepared(parent: &types::ProjectResourceParent, expires_at: i64) -> ConnectionGrantEvent {
    ConnectionGrantEvent(v1::ConnectionGrantEvent {
        event: Some(v1::connection_grant_event::Event::Prepared(Box::new(
            v1::ConnectionGrantPrepared {
                grant_id: MessageField::some(grant_id("grant-1")),
                terms: MessageField::some(terms(parent, expires_at)),
                resource_parent: MessageField::some(parent.clone()),
            },
        ))),
    })
}

fn workload_prepared(parent: &types::ProjectResourceParent, expires_at: i64) -> ConnectionGrantEvent {
    let mut terms = terms(parent, expires_at);
    terms.proxy_binding = MessageField::some(types::ProxyBinding {
        credential_role: MessageField::some(types::CredentialRoleName {
            value: "access".to_owned(),
        }),
        ..Default::default()
    });
    terms.holder = Some(v1::connection_grant_terms::Holder::Workload(Box::new(
        v1::WorkloadHolder {
            principal: MessageField::some(WorkloadPrincipal {
                spiffe_id: "spiffe://example.test/files/replica-1".to_owned(),
                tenant: "tenant-a".to_owned(),
                project: "custody-project".to_owned(),
                role: WorkloadRole::WORKLOAD_ROLE_FILES.into(),
                application_id: None,
            }),
            purpose: WorkloadPurpose::WORKLOAD_PURPOSE_FILE_IMPORT.into(),
            provider_account: MessageField::some(ProviderAccountRef {
                account: Some(provider_account_ref::Account::SlackTeamId("T123".to_owned())),
            }),
        },
    )));
    ConnectionGrantEvent(v1::ConnectionGrantEvent {
        event: Some(v1::connection_grant_event::Event::Prepared(Box::new(
            v1::ConnectionGrantPrepared {
                grant_id: MessageField::some(grant_id("grant-1")),
                terms: MessageField::some(terms),
                resource_parent: MessageField::some(parent.clone()),
            },
        ))),
    })
}

fn workload_terms_mut(event: &mut ConnectionGrantEvent) -> &mut v1::ConnectionGrantTerms {
    let v1::connection_grant_event::Event::Prepared(prepared) = event.0.event.as_mut().expect("event") else {
        unreachable!()
    };
    prepared.terms.as_option_mut().expect("terms")
}

fn workload_holder_mut(event: &mut ConnectionGrantEvent) -> &mut v1::WorkloadHolder {
    let Some(v1::connection_grant_terms::Holder::Workload(holder)) = workload_terms_mut(event).holder.as_mut() else {
        unreachable!()
    };
    holder
}

fn activated(parent: &types::ProjectResourceParent) -> ConnectionGrantEvent {
    ConnectionGrantEvent(v1::ConnectionGrantEvent {
        event: Some(v1::connection_grant_event::Event::Activated(Box::new(
            v1::ConnectionGrantActivated {
                grant_id: MessageField::some(grant_id("grant-1")),
                resource_parent: MessageField::some(parent.clone()),
            },
        ))),
    })
}

fn renewed(parent: &types::ProjectResourceParent, expires_at: i64) -> ConnectionGrantEvent {
    ConnectionGrantEvent(v1::ConnectionGrantEvent {
        event: Some(v1::connection_grant_event::Event::Renewed(Box::new(
            v1::ConnectionGrantRenewed {
                grant_id: MessageField::some(grant_id("grant-1")),
                expires_at: MessageField::some(Timestamp {
                    seconds: expires_at,
                    ..Default::default()
                }),
                resource_parent: MessageField::some(parent.clone()),
            },
        ))),
    })
}

fn revoked(parent: &types::ProjectResourceParent) -> ConnectionGrantEvent {
    ConnectionGrantEvent(v1::ConnectionGrantEvent {
        event: Some(v1::connection_grant_event::Event::Revoked(Box::new(
            v1::ConnectionGrantRevoked {
                grant_id: MessageField::some(grant_id("grant-1")),
                reason: v1::ConnectionGrantRevocationReason::AttemptEnded.into(),
                resource_parent: MessageField::some(parent.clone()),
            },
        ))),
    })
}

fn expired(parent: &types::ProjectResourceParent) -> ConnectionGrantEvent {
    ConnectionGrantEvent(v1::ConnectionGrantEvent {
        event: Some(v1::connection_grant_event::Event::Expired(Box::new(
            v1::ConnectionGrantExpired {
                grant_id: MessageField::some(grant_id("grant-1")),
                resource_parent: MessageField::some(parent.clone()),
            },
        ))),
    })
}

fn replay(events: &[ConnectionGrantEvent]) -> Result<ConnectionGrantState, ConnectionGrantEvolveError> {
    events
        .iter()
        .try_fold(ConnectionGrantState::default(), |state, event| state.evolve(event))
}

#[test]
fn folds_prepare_activate_renew_and_revoke() {
    let parent = project("session-project");
    let mut state = replay(&[prepared(&parent, 100)]).expect("prepared");
    let terms = std::ptr::from_ref(state.present().expect("prepared").terms.as_option().expect("terms"));
    for event in [activated(&parent), renewed(&parent, 200), revoked(&parent)] {
        state = state.evolve(&event).expect("valid history");
        let grant = state.present().expect("present grant");
        assert_eq!(std::ptr::from_ref(grant.terms.as_option().expect("terms")), terms);
    }
    assert_eq!(
        trogon_decider_testing::terminal_reason(&state),
        Some(ConnectionGrantTerminalReason::Revoked)
    );
    let grant = state.present().expect("present grant");
    assert_eq!(grant.lifecycle.as_known(), Some(v1::ConnectionGrantLifecycle::Revoked));
    assert_eq!(
        grant.revocation_reason.as_ref().and_then(|reason| reason.as_known()),
        Some(v1::ConnectionGrantRevocationReason::AttemptEnded)
    );
    assert_eq!(
        grant
            .terms
            .as_option()
            .and_then(|terms| terms.expires_at.as_option())
            .map(|time| time.seconds),
        Some(200)
    );
}

#[test]
fn folds_expiry_from_prepared_and_activated() {
    let parent = project("session-project");
    let prepared_expiry = replay(&[prepared(&parent, 100), expired(&parent)]).expect("prepared expiry");
    assert_eq!(
        trogon_decider_testing::terminal_reason(&prepared_expiry),
        Some(ConnectionGrantTerminalReason::Expired)
    );
    assert_eq!(
        prepared_expiry.present().and_then(|grant| grant.lifecycle.as_known()),
        Some(v1::ConnectionGrantLifecycle::Expired)
    );
    let activated_expiry =
        replay(&[prepared(&parent, 100), activated(&parent), expired(&parent)]).expect("activated expiry");
    assert_eq!(
        activated_expiry.present().and_then(|grant| grant.lifecycle.as_known()),
        Some(v1::ConnectionGrantLifecycle::Expired)
    );
}

#[test]
fn rejects_events_after_terminal_state() {
    let parent = project("session-project");
    let error = replay(&[prepared(&parent, 100), expired(&parent), activated(&parent)])
        .expect_err("terminal history must reject activation");
    assert_eq!(error, ConnectionGrantEvolveError::LifecycleConflict);
}

#[test]
fn rejects_renewal_that_does_not_move_expiry_later() {
    let parent = project("session-project");
    let error = replay(&[prepared(&parent, 100), activated(&parent), renewed(&parent, 100)])
        .expect_err("equal expiry must be rejected");
    assert_eq!(error, ConnectionGrantEvolveError::RenewalOutOfBounds);
}

#[test]
fn rejects_parent_and_identity_mismatches() {
    let parent = project("session-project");
    let other_parent = project("other-project");
    let error =
        replay(&[prepared(&parent, 100), activated(&other_parent)]).expect_err("parent mismatch must be rejected");
    assert_eq!(error, ConnectionGrantEvolveError::IdentityMismatch);

    let mut wrong_terms = prepared(&parent, 100);
    let v1::connection_grant_event::Event::Prepared(prepared) = wrong_terms.0.event.as_mut().expect("event") else {
        unreachable!()
    };
    prepared.terms = MessageField::some(terms(&other_parent, 100));
    let error = replay(&[wrong_terms]).expect_err("terms parent mismatch must be rejected");
    assert_eq!(error, ConnectionGrantEvolveError::ParentMismatch);
}

#[test]
fn codec_round_trips_each_event_and_rejects_unknown_types() {
    let parent = project("session-project");
    for event in [
        prepared(&parent, 100),
        activated(&parent),
        renewed(&parent, 200),
        revoked(&parent),
        expired(&parent),
    ] {
        let event_type = event.event_type().expect("event type");
        let payload = event.encode().expect("payload");
        let decoded = ConnectionGrantEvent::decode(EventData::new(event_type, &payload)).expect("decode");
        let Some(decoded) = decoded else {
            panic!("owned event was skipped")
        };
        assert_eq!(decoded, event);
    }
    let decoded = ConnectionGrantEvent::decode(EventData::new("example.Unknown", &[])).expect("unknown decodes");
    assert_eq!(decoded, None);
}

#[test]
fn workload_holder_replays_as_a_valid_prepared_grant() {
    let parent = project("custody-project");
    let state = replay(&[workload_prepared(&parent, 100)]).expect("workload grant");
    let grant = state.present().expect("prepared grant");
    let Some(v1::connection_grant_terms::Holder::Workload(holder)) =
        grant.terms.as_option().and_then(|terms| terms.holder.as_ref())
    else {
        panic!("expected workload holder")
    };
    assert_eq!(
        holder.purpose.as_known(),
        Some(WorkloadPurpose::WORKLOAD_PURPOSE_FILE_IMPORT)
    );
    assert_eq!(
        holder.principal.as_option().map(|principal| principal.role.as_known()),
        Some(Some(WorkloadRole::WORKLOAD_ROLE_FILES))
    );
}

#[test]
fn workload_holder_requires_files_role_without_application_identity() {
    let parent = project("custody-project");
    for role in [
        WorkloadRole::WORKLOAD_ROLE_EGRESS_PROXY,
        WorkloadRole::WORKLOAD_ROLE_AGENT,
        WorkloadRole::WORKLOAD_ROLE_SUPERVISOR,
    ] {
        let mut event = workload_prepared(&parent, 100);
        workload_holder_mut(&mut event)
            .principal
            .as_option_mut()
            .expect("principal")
            .role = role.into();
        assert_eq!(
            replay(&[event]).expect_err("non-Files workload role"),
            ConnectionGrantEvolveError::MissingField("holder")
        );
    }

    let mut event = workload_prepared(&parent, 100);
    workload_holder_mut(&mut event)
        .principal
        .as_option_mut()
        .expect("principal")
        .application_id = Some("agent-1".to_owned());
    assert_eq!(
        replay(&[event]).expect_err("Files principal application identity"),
        ConnectionGrantEvolveError::MissingField("holder")
    );
}

#[test]
fn workload_holder_requires_file_import_http_proxy_terms() {
    let parent = project("custody-project");
    let mut wrong_purpose = workload_prepared(&parent, 100);
    workload_holder_mut(&mut wrong_purpose).purpose = WorkloadPurpose::WORKLOAD_PURPOSE_UNSPECIFIED.into();
    assert_eq!(
        replay(&[wrong_purpose]).expect_err("unspecified workload purpose"),
        ConnectionGrantEvolveError::MissingField("holder")
    );

    let mut wrong_mode = workload_prepared(&parent, 100);
    let terms = workload_terms_mut(&mut wrong_mode);
    terms.mode = ConnectionUseMode::McpSession.into();
    terms.audience = v1::ConnectionGrantAudience::McpExecutor.into();
    assert_eq!(
        replay(&[wrong_mode]).expect_err("non-HTTP_PROXY workload grant"),
        ConnectionGrantEvolveError::MissingField("holder")
    );
}

#[test]
fn workload_provider_account_matches_the_binding_credential_role() {
    let parent = project("custody-project");
    let mut missing_account = workload_prepared(&parent, 100);
    workload_holder_mut(&mut missing_account).provider_account = MessageField::none();
    assert_eq!(
        replay(&[missing_account]).expect_err("credentialed binding without account"),
        ConnectionGrantEvolveError::MissingField("holder")
    );

    let mut unexpected_account = workload_prepared(&parent, 100);
    workload_terms_mut(&mut unexpected_account)
        .proxy_binding
        .as_option_mut()
        .expect("proxy binding")
        .credential_role = MessageField::none();
    assert_eq!(
        replay(&[unexpected_account]).expect_err("anonymous binding with account"),
        ConnectionGrantEvolveError::MissingField("holder")
    );

    let mut anonymous = workload_prepared(&parent, 100);
    let terms = workload_terms_mut(&mut anonymous);
    terms
        .proxy_binding
        .as_option_mut()
        .expect("proxy binding")
        .credential_role = MessageField::none();
    let Some(v1::connection_grant_terms::Holder::Workload(holder)) = terms.holder.as_mut() else {
        unreachable!()
    };
    holder.provider_account = MessageField::none();
    replay(&[anonymous]).expect("anonymous workload grant");

    let mut empty_slack = workload_prepared(&parent, 100);
    workload_holder_mut(&mut empty_slack).provider_account = MessageField::some(ProviderAccountRef {
        account: Some(provider_account_ref::Account::SlackTeamId(String::new())),
    });
    assert_eq!(
        replay(&[empty_slack]).expect_err("empty Slack team"),
        ConnectionGrantEvolveError::MissingField("holder")
    );

    let mut zero_github = workload_prepared(&parent, 100);
    workload_holder_mut(&mut zero_github).provider_account = MessageField::some(ProviderAccountRef {
        account: Some(provider_account_ref::Account::GithubInstallationId(0)),
    });
    assert_eq!(
        replay(&[zero_github]).expect_err("zero GitHub installation"),
        ConnectionGrantEvolveError::MissingField("holder")
    );
}
