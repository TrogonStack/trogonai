#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use async_nats::jetstream::{self, kv};
use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogon_connector_control::connection_grants::{
    ConnectionGrantEvent, ConnectionGrantReadError, ConnectionGrantReader,
};
use trogon_connector_control::connection_permissions::{
    ConnectionPermissionEvent, ConnectionPermissionReadError, ConnectionPermissionReader, ConnectionPermissionStreamId,
};
use trogon_decider::{EventData, EventDecode as _, EventEncode as _, EventType as _};
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{Event, EventId, Headers};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{self as types, ConnectionUseMode};
use trogonai_connections_proto::grants::v1alpha1 as grants_v1;
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::AgentId;
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::AgentRevisionRef;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{
    PolicyRuleKind, PolicyRuleRef, PolicySubject, policy_subject,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_policy_proto::connection_permissions::v1alpha1 as permissions_v1;
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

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

fn terms(parent: &types::ProjectResourceParent, expires_at: i64) -> grants_v1::ConnectionGrantTerms {
    grants_v1::ConnectionGrantTerms {
        connection_ref: MessageField::some(types::ConnectionRef::default()),
        authorization_generation: 1,
        authority_ceiling: MessageField::some(types::AuthorityCeiling::default()),
        mode: ConnectionUseMode::HttpProxy.into(),
        confirmation_key_thumbprint: MessageField::some(types::Digest::default()),
        audience: grants_v1::ConnectionGrantAudience::HttpProxy.into(),
        admitting_permit_ref: MessageField::some(PolicyRuleRef {
            kind: PolicyRuleKind::ConnectionPermission.into(),
            subject: MessageField::some(PolicySubject {
                subject: Some(policy_subject::Subject::Node(Box::new(NodeId {
                    value: "node-1".to_owned(),
                }))),
            }),
            stream_revision: 1,
        }),
        expires_at: MessageField::some(Timestamp {
            seconds: expires_at,
            ..Default::default()
        }),
        resource_parent: MessageField::some(parent.clone()),
        holder: Some(grants_v1::connection_grant_terms::Holder::SessionAttempt(Box::new(
            grants_v1::SessionAttemptHolder {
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
    ConnectionGrantEvent(grants_v1::ConnectionGrantEvent {
        event: Some(grants_v1::connection_grant_event::Event::Prepared(Box::new(
            grants_v1::ConnectionGrantPrepared {
                grant_id: MessageField::some(grant_id("grant-1")),
                terms: MessageField::some(terms(parent, expires_at)),
                resource_parent: MessageField::some(parent.clone()),
            },
        ))),
    })
}

fn activated(parent: &types::ProjectResourceParent) -> ConnectionGrantEvent {
    ConnectionGrantEvent(grants_v1::ConnectionGrantEvent {
        event: Some(grants_v1::connection_grant_event::Event::Activated(Box::new(
            grants_v1::ConnectionGrantActivated {
                grant_id: MessageField::some(grant_id("grant-1")),
                resource_parent: MessageField::some(parent.clone()),
            },
        ))),
    })
}

fn node(value: &str) -> NodeId {
    NodeId {
        value: value.to_owned(),
    }
}

fn node_subject(value: &str) -> PolicySubject {
    PolicySubject {
        subject: Some(policy_subject::Subject::Node(Box::new(node(value)))),
    }
}

fn agent_subject(value: &str) -> PolicySubject {
    PolicySubject {
        subject: Some(policy_subject::Subject::AgentId(Box::new(AgentId {
            value: value.to_owned(),
        }))),
    }
}

fn permission_parent(subject: &PolicySubject) -> permissions_v1::ConnectionPermissionParent {
    permissions_v1::ConnectionPermissionParent {
        subject: MessageField::some(subject.clone()),
    }
}

fn permission_policy() -> permissions_v1::ConnectionPermissionPolicy {
    permissions_v1::ConnectionPermissionPolicy {
        permitted: vec![permissions_v1::ConnectionPermit {
            target: MessageField::some(permissions_v1::ConnectionTarget {
                target: Some(permissions_v1::connection_target::Target::ConnectionId(Box::new(
                    types::ConnectionId {
                        value: "connection-1".to_owned(),
                    },
                ))),
            }),
            ..Default::default()
        }],
    }
}

fn permission_initialized(subject: &PolicySubject) -> ConnectionPermissionEvent {
    ConnectionPermissionEvent(permissions_v1::ConnectionPermissionEvent {
        event: Some(
            permissions_v1::connection_permission_event::Event::ConnectionPermissionInitialized(Box::new(
                permissions_v1::ConnectionPermissionInitialized {
                    subject: MessageField::some(subject.clone()),
                    policy: MessageField::some(permission_policy()),
                    provisioning_id: Some("provisioning-1".to_owned()),
                    resource_parent: MessageField::some(permission_parent(subject)),
                },
            )),
        ),
    })
}

fn permission_cleared(subject: &PolicySubject) -> ConnectionPermissionEvent {
    ConnectionPermissionEvent(permissions_v1::ConnectionPermissionEvent {
        event: Some(
            permissions_v1::connection_permission_event::Event::ConnectionPermissionCleared(Box::new(
                permissions_v1::ConnectionPermissionCleared {
                    subject: MessageField::some(subject.clone()),
                    resource_parent: MessageField::some(permission_parent(subject)),
                },
            )),
        ),
    })
}

async fn append_event(js: &jetstream::Context, subject: &str, event_type: &str, content: Vec<u8>) {
    let event = Event {
        id: EventId::new(uuid::Uuid::new_v4()),
        r#type: event_type.to_owned(),
        content,
        headers: Headers::new(),
    };
    append_stream(js, StreamSubject::new(subject).expect("subject"), None, &[event])
        .await
        .expect("append");
}

async fn append_grant(js: &jetstream::Context, subject: &str, event: &ConnectionGrantEvent) {
    append_event(
        js,
        subject,
        event.event_type().expect("event type"),
        event.encode().expect("payload"),
    )
    .await;
}

async fn append_permission(js: &jetstream::Context, subject: &str, event: &ConnectionPermissionEvent) {
    append_event(
        js,
        subject,
        event.event_type().expect("event type"),
        event.encode().expect("payload"),
    )
    .await;
}

async fn fixture() -> (
    JetStreamTestServer,
    jetstream::Context,
    jetstream::stream::Stream,
    kv::Store,
) {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let events = js
        .create_stream(jetstream::stream::Config {
            name: "AUTHORITY_EVENTS".to_owned(),
            subjects: vec!["authority.grants.>".to_owned(), "authority.permissions.>".to_owned()],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .expect("events stream");
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "AUTHORITY_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("snapshots");
    (server, js, events, snapshots)
}

#[tokio::test]
async fn grant_reads_are_subject_scoped_and_fail_closed() {
    let (_server, js, events, snapshots) = fixture().await;
    let reader = ConnectionGrantReader::new(js.clone(), events, snapshots, "authority.grants").expect("grant reader");
    let parent = project("session-a");

    append_grant(&js, "authority.grants.session-a.grant-1", &prepared(&parent, 100)).await;
    append_grant(&js, "authority.grants.session-a.grant-1", &activated(&parent)).await;

    let read = reader.load(&parent, "grant-1").await.expect("grant read");
    assert!(read.stream_revision > 0);
    let grant = read.present().expect("present grant");
    assert_eq!(
        grant.lifecycle.as_known(),
        Some(grants_v1::ConnectionGrantLifecycle::Activated)
    );
    assert_eq!(
        grant
            .terms
            .as_option()
            .and_then(|terms| terms.expires_at.as_option())
            .map(|time| time.seconds),
        Some(100)
    );

    let reference = types::ConnectionGrantRef {
        grant_id: MessageField::some(grant_id("grant-1")),
        resource_parent: MessageField::some(parent.clone()),
    };
    assert_eq!(
        reader
            .load_ref(&reference)
            .await
            .expect("reference read")
            .stream_revision,
        read.stream_revision
    );

    let other_project = project("session-b");
    let missing = reader.load(&other_project, "grant-1").await.expect("missing read");
    assert_eq!(missing.stream_revision, 0);
    assert!(missing.present().is_none());

    let unknown_parent = project("session-c");
    append_event(&js, "authority.grants.session-c.grant-2", "example.Unknown", Vec::new()).await;
    assert!(matches!(
        reader.load(&unknown_parent, "grant-2").await,
        Err(ConnectionGrantReadError::UnknownEvent(event_type)) if event_type == "example.Unknown"
    ));
}

#[tokio::test]
async fn permission_reads_resolve_subject_and_revision() {
    let (_server, js, events, snapshots) = fixture().await;
    let reader = ConnectionPermissionReader::new(js.clone(), events, snapshots, "authority.permissions")
        .expect("permission reader");
    let subject = node_subject("node-1");
    let stream_id = ConnectionPermissionStreamId::from_subject(&subject).expect("stream id");
    let subject_name = format!("authority.permissions.{stream_id}");

    append_permission(&js, &subject_name, &permission_initialized(&subject)).await;
    let read = reader.load(&subject).await.expect("permission read");
    assert!(read.stream_revision > 0);
    assert_eq!(read.permits().len(), 1);
    assert_eq!(read.policy_ref().stream_revision, read.stream_revision);

    let reference = PolicyRuleRef {
        kind: PolicyRuleKind::ConnectionPermission.into(),
        subject: MessageField::some(subject.clone()),
        stream_revision: read.stream_revision,
    };
    assert_eq!(
        reader.load_ref(&reference).await.expect("rule read").stream_revision,
        read.stream_revision
    );

    let future = PolicyRuleRef {
        stream_revision: read.stream_revision + 1,
        ..reference.clone()
    };
    assert!(matches!(
        reader.load_ref(&future).await,
        Err(ConnectionPermissionReadError::RevisionUnavailable { .. })
    ));

    let agent = agent_subject("node-1");
    let missing = reader.load(&agent).await.expect("agent history is separate");
    assert_eq!(missing.stream_revision, 0);
    assert!(missing.permits().is_empty());

    append_permission(&js, &subject_name, &permission_cleared(&subject)).await;
    let cleared = reader
        .load_ref(&reference)
        .await
        .expect("current read through admitted reference");
    assert!(cleared.stream_revision > reference.stream_revision);
    assert!(cleared.policy().is_none());
    assert!(cleared.permits().is_empty());
}

#[test]
fn unknown_event_decoder_input_is_not_an_owned_permission() {
    let decoded = ConnectionPermissionEvent::decode(EventData::new("example.Unknown", &[])).expect("unknown decodes");
    assert_eq!(decoded, trogon_decider::EventDecodeOutcome::Skipped);
}
