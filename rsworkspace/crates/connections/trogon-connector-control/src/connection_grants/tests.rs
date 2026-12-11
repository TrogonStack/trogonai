use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogon_decider::{EventData, EventDecode as _, EventDecodeOutcome, EventEncode as _, EventType as _, Evolve as _};
use trogonai_proto::agents::agents::v1alpha1::AgentRevisionRef;
use trogonai_proto::connections::grants::v1alpha1 as v1;
use trogonai_proto::connections::types::v1alpha1::{
    self as types, ConnectionUseMode, ProviderAccountRef, provider_account_ref,
};
use trogonai_proto::platform::workload_identity::v1alpha1::{WorkloadPrincipal, WorkloadRole};
use trogonai_proto::policy::connection_permissions::v1alpha1::WorkloadPurpose;
use trogonai_proto::policy::subjects::v1alpha1::{PolicyRuleKind, PolicyRuleRef, PolicySubject, policy_subject};
use trogonai_proto::projects::projects::v1alpha1::ProjectId;
use trogonai_proto::session::sessions::v1alpha1::SessionId;

use super::{ConnectionGrantEvent, ConnectionGrantEvolveError, ConnectionGrantState};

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
                    trogonai_proto::hierarchy::v1alpha1::NodeId {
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
    let state = replay(&[
        prepared(&parent, 100),
        activated(&parent),
        renewed(&parent, 200),
        revoked(&parent),
    ])
    .expect("valid history");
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
        let EventDecodeOutcome::Decoded(decoded) = decoded else {
            panic!("owned event was skipped")
        };
        assert_eq!(decoded, event);
    }
    let decoded = ConnectionGrantEvent::decode(EventData::new("example.Unknown", &[])).expect("unknown decodes");
    assert_eq!(decoded, EventDecodeOutcome::Skipped);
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
