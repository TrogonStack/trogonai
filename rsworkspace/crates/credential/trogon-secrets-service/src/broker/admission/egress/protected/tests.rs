use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_nats::jetstream::{kv, stream};
use trogon_decider_runtime::{CommandId, StreamPosition};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_policy_eval::egress_history::{ChangeEgressHistory, InitializeEgressHistory};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::{
    ClearEgressPermission, EgressDestination, EgressPermissionPolicy, InitializeEgressPermission,
};
use trogonai_connections_proto::grants::v1alpha1::{
    ConnectionGrantTerms, SessionAttemptHolder, connection_grant_terms,
};
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::{
    AgentConfigurationRef, Digest as ConfigurationDigest,
};

use crate::broker::admission::tests::{FakeFacts, connection_ref, context, destination, fixture, node, request};
use crate::broker::admission::{EgressPolicySource, NativeAdmission, ScopedEgressPolicy};
use crate::broker::ports::BrokerAdmission;

use super::*;

#[derive(Clone)]
struct SessionAuthority(Arc<Mutex<SessionEgressContext>>);

impl SessionEgressContextSource for SessionAuthority {
    async fn context(&self, _query: &SessionEgressQuery) -> Result<SessionEgressContext, AdmissionError> {
        Ok(self.0.lock().unwrap().clone())
    }
}

struct ClearDuringObservation {
    authority: SessionAuthority,
    reads: AtomicU32,
    permissions: JetStreamEgressPermissions,
    clear: ChangeEgressHistory,
    revision: StreamPosition,
}

impl SessionEgressContextSource for ClearDuringObservation {
    async fn context(&self, query: &SessionEgressQuery) -> Result<SessionEgressContext, AdmissionError> {
        if self.reads.fetch_add(1, Ordering::Relaxed) == 1 {
            self.permissions
                .update(
                    &self.clear,
                    command_id("14022dcd-316d-474a-8911-7f40997150a6"),
                    self.revision,
                )
                .await
                .unwrap();
        }
        self.authority.context(query).await
    }
}

fn query() -> EgressQuery {
    let mut grant = fixture().grant.terms;
    session_holder_mut(&mut grant).agent_revision_ref = MessageField::some(AgentRevisionRef {
        agent_id: "agent-1".to_owned(),
        revision_number: 3,
        configuration: MessageField::some(AgentConfigurationRef {
            configuration_digest: MessageField::some(ConfigurationDigest {
                algorithm: "sha256".to_owned(),
                value: vec![5; 32],
            }),
        }),
    });
    EgressQuery {
        tenant_id: node("tenant-node"),
        grant,
        connection_ref: connection_ref(),
        destination: destination(),
    }
}

fn session_holder_mut(terms: &mut ConnectionGrantTerms) -> &mut SessionAttemptHolder {
    match terms.holder.as_mut() {
        Some(connection_grant_terms::Holder::SessionAttempt(holder)) => holder,
        _ => panic!("expected SessionAttempt holder"),
    }
}

fn policy_subject(node: NodeId) -> PolicySubject {
    PolicySubject {
        subject: Some(node.into()),
    }
}

fn command_id(value: &str) -> CommandId {
    value.parse().unwrap()
}

async fn permissions(server: &JetStreamTestServer) -> JetStreamEgressPermissions {
    let js = server.jetstream().await;
    let events = js
        .create_stream(stream::Config {
            name: "SESSION_EGRESS".to_owned(),
            subjects: vec!["session.egress.>".to_owned()],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "SESSION_EGRESS_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    JetStreamEgressPermissions::new(js, events, snapshots, "session.egress").unwrap()
}

async fn allow(
    permissions: &JetStreamEgressPermissions,
    subject: &PolicySubject,
    destination: EgressHost,
) -> StreamPosition {
    let initialize = InitializeEgressHistory::new(InitializeEgressPermission {
        subject: MessageField::some(subject.clone()),
        policy: MessageField::some(EgressPermissionPolicy {
            permitted: vec![EgressDestination {
                destination: destination.into(),
            }],
        }),
        provisioning_id: None,
    })
    .unwrap();
    permissions
        .initialize(&initialize, command_id("fbd2108e-b721-476e-813c-e097bc5323b9"))
        .await
        .unwrap()
}

fn session_authority(query: &EgressQuery, ancestor: NodeId) -> SessionAuthority {
    SessionAuthority(Arc::new(Mutex::new(SessionEgressContext {
        query: session_query(query).unwrap(),
        ancestors: vec![ancestor, query.tenant_id.clone()],
        destination_allowed: true,
    })))
}

#[tokio::test]
async fn broker_admission_observes_live_ancestor_permission_and_withdrawal() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let permissions = permissions(&server).await;
    let query = query();
    let ancestor = node("execution-node");
    let subject = policy_subject(ancestor.clone());
    let revision = allow(&permissions, &subject, query.destination.clone()).await;

    let mut state = fixture();
    state.grant.terms = query.grant.clone();
    let facts = FakeFacts::new(state);
    let authority = session_authority(&query, ancestor);
    let admission = NativeAdmission::new(
        facts.clone(),
        facts.clone(),
        facts.clone(),
        facts.clone(),
        ScopedEgressPolicy::new(ProtectedSessionEgress::new(authority.clone(), permissions.clone())),
        facts,
    );
    let context = context();
    let admitted = admission.admit(&context, &request()).await.expect("ancestor policy");
    let rule = admitted.acceptance.egress_policy_ref.as_option().unwrap();
    assert_eq!(rule.subject.as_option(), Some(&subject));
    assert_eq!(rule.stream_revision, revision.as_u64());

    authority.0.lock().unwrap().destination_allowed = false;
    assert_eq!(
        admission
            .reauthorize(&context, &admitted.lease, &admitted.acceptance)
            .await,
        Err(AdmissionError::Denied("egress evaluation restriction"))
    );
    authority.0.lock().unwrap().destination_allowed = true;
    let clear = ChangeEgressHistory::clear(ClearEgressPermission {
        subject: MessageField::some(subject),
    })
    .unwrap();
    permissions
        .update(&clear, command_id("fd4a173f-0cc5-4230-9f4e-133cd34ce238"), revision)
        .await
        .unwrap();
    assert_eq!(
        admission
            .reauthorize(&context, &admitted.lease, &admitted.acceptance)
            .await,
        Err(AdmissionError::Denied("egress destination"))
    );
}

#[tokio::test]
async fn refuses_scope_mismatch_or_withdrawal_during_observation() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let permissions = permissions(&server).await;
    let query = query();
    let ancestor = node("execution-node");
    let subject = policy_subject(ancestor.clone());
    let revision = allow(&permissions, &subject, query.destination.clone()).await;
    let authority = session_authority(&query, ancestor);
    let egress = ScopedEgressPolicy::new(ProtectedSessionEgress::new(authority.clone(), permissions.clone()));

    let mut foreign = query.clone();
    session_holder_mut(&mut foreign.grant).execution_attempt_id = "other-attempt".to_owned();
    assert_eq!(
        egress.effective_egress(foreign).await,
        Err(AdmissionError::Denied("egress context scope"))
    );
    let mut foreign = query.clone();
    foreign.destination.port += 1;
    assert_eq!(
        egress.effective_egress(foreign).await,
        Err(AdmissionError::Denied("egress context scope"))
    );
    let race = ClearDuringObservation {
        authority,
        reads: AtomicU32::new(0),
        permissions: permissions.clone(),
        clear: ChangeEgressHistory::clear(ClearEgressPermission {
            subject: MessageField::some(subject),
        })
        .unwrap(),
        revision,
    };
    let egress = ScopedEgressPolicy::new(ProtectedSessionEgress::new(race, permissions));
    assert_eq!(egress.effective_egress(query).await, Err(AdmissionError::Stale));
}

#[tokio::test]
async fn gateway_uses_only_its_own_protected_egress_policy_without_a_session() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let permissions = permissions(&server).await;
    let state = crate::broker::admission::tests::gateway_tests::gateway_fixture();
    let subject = state.egress.policy_ref.subject.as_option().unwrap().clone();
    let facts = FakeFacts::new(state);
    let gateway_only = crate::secrets_service::NoSessionAuthority;
    assert!(gateway_only.context(&session_query(&query()).unwrap()).await.is_err());
    let admission = NativeAdmission::new(
        facts.clone(),
        facts.clone(),
        facts.clone(),
        facts.clone(),
        ScopedEgressPolicy::new(ProtectedSessionEgress::new(gateway_only, permissions.clone())),
        facts,
    );
    let context = context();
    assert!(admission.admit(&context, &request()).await.is_err());
    let revision = allow(&permissions, &subject, destination()).await;
    let admitted = admission.admit(&context, &request()).await.unwrap();
    assert_eq!(
        admitted.acceptance.egress_policy_ref.subject.as_option(),
        Some(&subject)
    );
    let clear = ChangeEgressHistory::clear(ClearEgressPermission {
        subject: MessageField::some(subject),
    })
    .unwrap();
    permissions
        .update(&clear, command_id("fd4a173f-0cc5-4230-9f4e-133cd34ce238"), revision)
        .await
        .unwrap();
    assert!(
        admission
            .reauthorize(&context, &admitted.lease, &admitted.acceptance)
            .await
            .is_err()
    );
}
