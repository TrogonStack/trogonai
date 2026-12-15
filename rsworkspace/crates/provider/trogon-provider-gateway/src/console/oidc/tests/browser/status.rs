use super::*;
use crate::connection_status::{self, PREFIX, STREAM};
use trogon_decider_runtime::CommandId;
use trogon_provider_gateway::provider_connection::commands::{
    RegisterProviderConnection, RevokeProviderConnection, domain::ProviderConnectionId,
};
use trogon_provider_gateway::provider_connection::management::ProviderConnectionManagement;
use trogonai_proto::model_access::provider_connections::v1alpha1::{self, ProviderConnectionLifecycle as Lifecycle};
use trogonai_proto::model_access::provider_management::v1alpha1::{
    GetConnectionStatusRequest as Query, GetConnectionStatusResponse as View,
};

fn request(cookie: &str, project: &str, connection: &str) -> Request<Body> {
    let query = Query {
        parent_node_id: project.into(),
        connection_id: connection.into(),
    };
    Request::post(
        "/trogonai.model_access.provider_management.v1alpha1.ProviderConnectionStatusService/GetConnectionStatus",
    )
    .header(header::ORIGIN, CONSOLE)
    .header(header::COOKIE, cookie)
    .header(header::CONTENT_TYPE, "application/proto")
    .header("connect-protocol-version", "1")
    .body(Body::from(query.encode_to_vec()))
    .unwrap()
}

pub(super) async fn check_history(
    app: &Router,
    client: &async_nats::Client,
    active: &str,
    tenant: &TenantAccount,
    person: &SubjectPrincipal,
) {
    let js = jetstream::new(client.clone());
    js.create_stream(jetstream::stream::Config {
        name: STREAM.into(),
        subjects: vec![format!("{PREFIX}.*.*")],
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let management = ProviderConnectionManagement::open(js, STREAM, PREFIX).await.unwrap();
    let access = tempfile::NamedTempFile::new().unwrap();
    let grant = |project: &str| {
        format!(
            "[[connections]]\ntenant = '{tenant}'\nperson = '{}'\nproject = '{project}'\nconnection_id = 'connection-1'\n",
            person.id()
        )
    };
    std::fs::write(access.path(), grant("node_1")).unwrap();
    let service = connection_status::serve(client, access.path().to_owned())
        .await
        .unwrap();
    let query = || request(active, "node_1", "connection-1");
    send(
        app,
        request("other=1", "node_1", "connection-1"),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let mut foreign = query();
    foreign.headers_mut().remove(header::ORIGIN);
    send(app, foreign, StatusCode::FORBIDDEN).await;
    for connection in ["", "a.b", "*", ">", "a b", &"x".repeat(257)] {
        send(app, request(active, "node_1", connection), StatusCode::BAD_REQUEST).await;
    }
    send(app, request(active, "node_1", "other"), StatusCode::FORBIDDEN).await;
    send(app, query(), StatusCode::NOT_FOUND).await;

    let command = RegisterProviderConnection::try_from(v1alpha1::RegisterProviderConnection {
        registration: crate::test_registration::registration().into(),
    })
    .unwrap();
    let command_id = || CommandId::new(uuid::Uuid::new_v4());
    let position = management.register(tenant, command_id(), command).await.unwrap();
    let check = async |lifecycle: Lifecycle, revision: u64| {
        let response = send(app, query(), StatusCode::OK).await;
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(
            View::decode_from_slice(&bytes).unwrap(),
            View {
                parent_node_id: "node_1".into(),
                connection_id: "connection-1".into(),
                revision,
                lifecycle: lifecycle.into()
            }
        );
    };
    check(Lifecycle::Pending, position.as_u64()).await;
    std::fs::write(access.path(), grant("node_2")).unwrap();
    send(app, query(), StatusCode::FORBIDDEN).await;
    send(app, request(active, "node_2", "connection-1"), StatusCode::NOT_FOUND).await;
    let revoke = RevokeProviderConnection::new(ProviderConnectionId::parse("connection-1").unwrap());
    let revoked = management.revoke(tenant, command_id(), position, revoke).await.unwrap();
    std::fs::write(access.path(), grant("node_1")).unwrap();
    check(Lifecycle::Revoked, revoked.as_u64()).await;
    std::fs::write(access.path(), "connections = []").unwrap();
    send(app, query(), StatusCode::FORBIDDEN).await;
    for wrong_grant in [
        grant("node_1").replace(person.id().as_str(), "other"),
        grant("node_1").replace(tenant.as_str(), &KeyPair::new_account().public_key()),
    ] {
        std::fs::write(access.path(), wrong_grant).unwrap();
        send(app, query(), StatusCode::FORBIDDEN).await;
    }
    std::fs::write(access.path(), grant("node_1").replace("connection-1", "*")).unwrap();
    send(app, query(), StatusCode::SERVICE_UNAVAILABLE).await;
    service.stop().await.unwrap();
}

#[test]
fn relay_only_accepts_the_requested_connection_and_a_known_positive_revision() {
    let query = Query {
        parent_node_id: "a".repeat(256),
        connection_id: "b".repeat(256),
    };
    assert!(connection_status::valid_scope(
        &query.parent_node_id,
        &query.connection_id
    ));
    assert!(!connection_status::valid_scope(&"é".repeat(129), &query.connection_id));
    let view = View {
        parent_node_id: query.parent_node_id.clone(),
        connection_id: query.connection_id.clone(),
        lifecycle: Lifecycle::Active.into(),
        revision: u64::MAX,
    };
    assert!(connection_status::matches(&query, &view));
    for wrong in [
        View {
            parent_node_id: "other".into(),
            ..view.clone()
        },
        View {
            connection_id: "other".into(),
            ..view.clone()
        },
        View {
            revision: 0,
            ..view.clone()
        },
        View {
            lifecycle: Lifecycle::Unspecified.into(),
            ..view.clone()
        },
        View {
            lifecycle: 99.into(),
            ..view.clone()
        },
    ] {
        assert!(!connection_status::matches(&query, &wrong));
    }
}
