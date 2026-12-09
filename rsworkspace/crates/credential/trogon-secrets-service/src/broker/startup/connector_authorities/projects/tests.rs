use trogon_connection_audit::relay_journal::protected_relay_stream_config;
use trogon_decider_runtime::{
    AppendStreamRequest, Event as StreamEvent, EventId, Headers, StreamAppend, StreamWritePrecondition,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_proto::connections::types::v1alpha1::{
    ConnectionOwner, ConnectionRef, ProjectOwner, ProjectResourceParent,
};
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::projects::projects::v1alpha1::{
    ProjectAccessPreset, ProjectArchived, ProjectCreated, ProjectUnarchived,
};
use uuid::Uuid;

use super::*;

#[tokio::test]
async fn project_owned_connection_observes_archive_and_unarchive_in_its_exact_tenant() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    js.create_stream(protected_relay_stream_config("PROJECT_HISTORY", "project-history").unwrap())
        .await
        .unwrap();
    js.create_key_value(jetstream::kv::Config {
        bucket: "PROJECT_HISTORY_SNAPSHOTS".to_owned(),
        ..Default::default()
    })
    .await
    .unwrap();
    let authority = NativeProjectStanding::open(
        &js,
        HistoryLocation {
            events_stream: "PROJECT_HISTORY".to_owned(),
            snapshots_bucket: "PROJECT_HISTORY_SNAPSHOTS".to_owned(),
            subject_prefix: "project-history".to_owned(),
        },
    )
    .await
    .unwrap();

    let project = ProjectId {
        value: "custody-project".to_owned(),
    };
    let tenant = NodeId {
        value: "tenant".to_owned(),
    };
    let mut query = OwnerQuery {
        tenant_id: tenant.clone(),
        connection_ref: ConnectionRef {
            resource_parent: Some(ProjectResourceParent {
                project_id: Some(project.clone()).into(),
            })
            .into(),
            ..Default::default()
        },
        owner: ConnectionOwner {
            owner: Some(Owner::Project(Box::new(ProjectOwner {
                project_id: Some(project.clone()).into(),
            }))),
        },
        provider_account: None,
        account_claim_id: None,
    };
    let stream_id = format!("{}.{}", hex(tenant.value.as_bytes()), hex(project.value.as_bytes()));
    let store = authority.0.as_ref().unwrap();
    let mut tip = None;
    let events = [
        (
            Event::ProjectCreated(Box::new(ProjectCreated {
                project_id: Some(project.clone()).into(),
                display_name: "Custody project".to_owned(),
                goal: String::new(),
                parent: Some(NodeId {
                    value: "creation-node".to_owned(),
                })
                .into(),
                initial_access_preset: ProjectAccessPreset::MembersOnly.into(),
            })),
            true,
        ),
        (
            Event::ProjectArchived(Box::new(ProjectArchived {
                project_id: Some(project.clone()).into(),
            })),
            false,
        ),
        (
            Event::ProjectUnarchived(Box::new(ProjectUnarchived {
                project_id: Some(project.clone()).into(),
            })),
            true,
        ),
    ];
    for (event, active) in events {
        let append = store
            .append_stream(AppendStreamRequest {
                stream_id: &stream_id,
                stream_write_precondition: StreamWritePrecondition::from(tip),
                events: vec![StreamEvent {
                    id: EventId::new(Uuid::now_v7()),
                    r#type: ProjectEvent::FULL_NAME.to_owned(),
                    content: ProjectEvent { event: Some(event) }.encode_to_vec(),
                    headers: Headers::empty(),
                }],
            })
            .await
            .unwrap();
        tip = Some(append.stream_position);
        assert_eq!(
            authority.project_standing(&query).await,
            Ok(ProjectStanding {
                project_active: active,
                owner_access: active
            })
        );
    }

    query.tenant_id.value = "other-tenant".to_owned();
    assert_eq!(
        authority.project_standing(&query).await,
        Err(AdmissionError::Denied("project missing"))
    );

    query.tenant_id = tenant;
    query.owner.owner = Some(Owner::Project(Box::new(ProjectOwner {
        project_id: Some(ProjectId {
            value: "different-project".to_owned(),
        })
        .into(),
    })));
    assert_eq!(
        authority.project_standing(&query).await,
        Err(AdmissionError::Denied("project owner"))
    );
}
