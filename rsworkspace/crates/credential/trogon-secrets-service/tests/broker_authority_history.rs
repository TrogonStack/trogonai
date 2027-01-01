#![cfg(feature = "connector-authority")]
#![allow(clippy::expect_used)]

use async_nats::jetstream;
use buffa::MessageName;
use trogon_connector_control::connection_permissions::{ConnectionPermissionReader, ConnectionPermissionStreamId};
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{Event, EventId, Headers};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_secrets_service::broker::admission::{AdmissionError, ConnectionPermissionHistory, PermitHistory};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionId;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{PolicySubject, policy_subject};
use trogonai_policy_proto::connection_permissions::v1alpha1 as permissions;

async fn append_event<T: buffa::Message + MessageName>(js: &jetstream::Context, subject: &str, event: T) {
    append_stream(
        js,
        StreamSubject::new(subject).expect("scoped subject"),
        None,
        &[Event {
            id: EventId::new(uuid::Uuid::new_v4()),
            r#type: T::FULL_NAME.to_owned(),
            content: event.encode_to_vec(),
            headers: Headers::new(),
        }],
    )
    .await
    .expect("append permission event");
}

#[tokio::test]
async fn a_broker_read_of_the_original_permit_ref_observes_live_withdrawal() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let events = js
        .create_stream(jetstream::stream::Config {
            name: "PERMISSION_EVENTS".to_owned(),
            subjects: vec!["authority.permissions.>".to_owned()],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .expect("protected policy history");
    let snapshots = js
        .create_key_value(jetstream::kv::Config {
            bucket: "PERMISSION_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("snapshots");
    let reader =
        ConnectionPermissionReader::new(js.clone(), events, snapshots, "authority.permissions").expect("permit reader");
    let subject = PolicySubject {
        subject: Some(policy_subject::Subject::Node(Box::new(NodeId {
            value: "execution-node".to_owned(),
        }))),
    };
    let stream_id = ConnectionPermissionStreamId::from_subject(&subject).expect("permission stream id");
    let event_subject = format!("authority.permissions.{stream_id}");
    let parent = permissions::ConnectionPermissionParent {
        subject: subject.clone().into(),
    };
    let policy = permissions::ConnectionPermissionPolicy {
        permitted: vec![permissions::ConnectionPermit {
            target: permissions::ConnectionTarget {
                target: Some(permissions::connection_target::Target::ConnectionId(Box::new(
                    ConnectionId {
                        value: "connection".to_owned(),
                    },
                ))),
            }
            .into(),
            ..Default::default()
        }],
    };

    append_event(
        &js,
        &event_subject,
        permissions::ConnectionPermissionInitialized {
            subject: subject.clone().into(),
            policy: policy.clone().into(),
            provisioning_id: Some("provisioning".to_owned()),
            resource_parent: parent.clone().into(),
        },
    )
    .await;
    let pinned = reader.load(&subject).await.expect("permit is initialized").policy_ref();
    let history = ConnectionPermissionHistory::new(reader);
    assert_eq!(history.permit(&pinned).await.expect("permit exists").policy, policy);

    append_event(
        &js,
        &event_subject,
        permissions::ConnectionPermissionCleared {
            subject: subject.into(),
            resource_parent: parent.into(),
        },
    )
    .await;
    assert!(matches!(
        history.permit(&pinned).await,
        Err(AdmissionError::Denied("permit cleared"))
    ));
}
