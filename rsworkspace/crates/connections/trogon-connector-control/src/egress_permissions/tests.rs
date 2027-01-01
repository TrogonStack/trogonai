use buffa::MessageField;
use trogon_decider::{EventEncode, EventType};
use trogon_decider_runtime::{AppendStreamRequest, Event, StreamAppend, StreamWritePrecondition};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::{
    ClearEgressPermission, EgressDestination, EgressHost, EgressPermissionInitialized, EgressPermissionPolicy,
    InitializeEgressPermission, SetEgressPermission,
};
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::AgentId;

use super::*;

const PREFIX: &str = "policy.egress";

fn subject(value: &str) -> PolicySubject {
    PolicySubject {
        subject: AgentId {
            value: value.to_owned(),
        }
        .into(),
    }
}

fn policy(host: &str) -> EgressPermissionPolicy {
    EgressPermissionPolicy {
        permitted: vec![EgressDestination {
            destination: EgressHost {
                host: host.to_owned(),
                port: 443,
            }
            .into(),
        }],
    }
}

fn id(value: &str) -> CommandId {
    value.parse().expect("command identity")
}

async fn open(js: &Context) -> JetStreamEgressPermissions {
    let events = js
        .create_stream(stream::Config {
            name: "EGRESS_PERMISSIONS".to_owned(),
            subjects: vec![format!("{PREFIX}.>")],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .expect("provision protected history");
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "EGRESS_PERMISSION_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("provision snapshots");
    assert!(matches!(
        JetStreamEgressPermissions::new(js.clone(), events.clone(), snapshots.clone(), "another.scope"),
        Err(EgressPermissionHistoryError::StreamScope)
    ));
    JetStreamEgressPermissions::new(js.clone(), events, snapshots, PREFIX).expect("open protected history")
}

#[tokio::test]
async fn live_read_observes_cas_updates_and_clear_from_protected_jetstream() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let reader = open(&server.jetstream().await).await;
    let agent = subject("agent-a");
    let initial = policy("first.example");
    let genesis = InitializeEgressHistory::new(InitializeEgressPermission {
        subject: MessageField::some(agent.clone()),
        policy: MessageField::some(initial.clone()),
        provisioning_id: Some("provisioning-42".to_owned()),
    })
    .expect("initialize");
    let first = reader
        .initialize(&genesis, id("5eb2edcd-873a-4a85-a56b-aaf58ea7db2a"))
        .await
        .expect("append genesis");
    let first_read = reader.load(&agent).await.expect("read genesis");
    assert_eq!(first_read.revision, Some(first));
    assert_eq!(first_read.state.policy(), Some(&initial));
    assert!(
        reader
            .load(&subject("agent-unrelated"))
            .await
            .unwrap()
            .revision
            .is_none()
    );

    let replacement = policy("second.example");
    let set = ChangeEgressHistory::replace(SetEgressPermission {
        subject: MessageField::some(agent.clone()),
        policy: MessageField::some(replacement.clone()),
    })
    .expect("replace");
    let second = reader
        .update(&set, id("d4a68a3d-5b4d-470a-a90a-74eb6acb8e34"), first)
        .await
        .expect("append replacement");
    assert!(matches!(
        reader
            .update(&set, id("1b7a6596-0c76-4779-904f-01a9460d41be"), first)
            .await,
        Err(EgressPermissionDispatchError::RevisionConflict)
    ));
    assert_eq!(reader.load(&agent).await.unwrap().state.policy(), Some(&replacement));

    let clear = ChangeEgressHistory::clear(ClearEgressPermission {
        subject: MessageField::some(agent.clone()),
    })
    .expect("clear");
    let third = reader
        .update(&clear, id("4cfc145f-9cc4-4095-af05-596630fd027c"), second)
        .await
        .expect("append clear");
    assert_eq!(
        reader
            .update(&clear, id("656eaaab-e1a9-4137-a0c6-5d4f465cb5f8"), third)
            .await
            .unwrap(),
        third
    );
    let cleared = reader.load(&agent).await.expect("read cleared history");
    assert_eq!(cleared.revision, Some(third));
    assert!(cleared.state.policy().is_none());
    assert_eq!(cleared.state.genesis().unwrap().policy.as_option(), Some(&initial));
}

#[tokio::test]
async fn rejects_a_genesis_copied_to_another_subject_stream() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let reader = open(&server.jetstream().await).await;
    let target = subject("agent-a");
    let foreign = EgressPermissionEvent::Initialized(EgressPermissionInitialized {
        subject: MessageField::some(subject("agent-b")),
        policy: MessageField::some(policy("first.example")),
        provisioning_id: None,
    });
    reader
        .store
        .append_stream(AppendStreamRequest {
            stream_id: &Subject::try_from(&target).unwrap(),
            events: vec![Event {
                id: id("755fe190-0814-436b-8f59-88550ae808f1").event_id(0),
                r#type: foreign.event_type().unwrap().to_owned(),
                content: foreign.encode().unwrap(),
                headers: Default::default(),
            }],
            stream_write_precondition: StreamWritePrecondition::NoStream,
        })
        .await
        .expect("inject mismatched stored event");
    assert!(matches!(
        reader.load(&target).await,
        Err(EgressPermissionHistoryError::HistoryScope)
    ));
}
