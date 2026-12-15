use super::*;
use crate::connection_status::{self, PREFIX, STREAM};
use trogonai_proto::model_access::provider_connections::v1alpha1::ProviderConnectionLifecycle as Lifecycle;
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
    credential: &str,
    provider: ProviderFixture,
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
    let access = tempfile::NamedTempFile::new().unwrap();
    let grant = |project: &str| {
        format!(
            "[[connections]]\ntenant = '{tenant}'\nperson = '{}'\nproject = '{project}'\nconnection_id = 'connection-1'\n",
            person.id()
        )
    };
    std::fs::write(access.path(), grant("project-a")).unwrap();
    let service = connection_status::serve(client, access.path().to_owned())
        .await
        .unwrap();
    let query = || request(active, "project-a", "connection-1");
    send(
        app,
        request("other=1", "project-a", "connection-1"),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let mut foreign = query();
    foreign.headers_mut().remove(header::ORIGIN);
    send(app, foreign, StatusCode::FORBIDDEN).await;
    for connection in ["", "a.b", "*", ">", "a b", &"x".repeat(257)] {
        send(app, request(active, "project-a", connection), StatusCode::BAD_REQUEST).await;
    }
    send(app, request(active, "project-a", "other"), StatusCode::FORBIDDEN).await;
    send(app, query(), StatusCode::NOT_FOUND).await;

    let registration = super::registration_tests::check_register(app, client, active, tenant, person, provider).await;
    let position = registration.revision;
    let check = async |lifecycle: Lifecycle, revision: u64| {
        let response = send(app, query(), StatusCode::OK).await;
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(
            View::decode_from_slice(&bytes).unwrap(),
            View {
                parent_node_id: "project-a".into(),
                connection_id: "connection-1".into(),
                revision,
                lifecycle: lifecycle.into()
            }
        );
    };
    check(Lifecycle::Pending, position).await;
    let activation =
        super::activation::check_activation(app, client, active, tenant, person, position, (credential, provider))
            .await;
    check(Lifecycle::Active, activation.revision).await;
    std::fs::write(access.path(), grant("project-b")).unwrap();
    send(app, query(), StatusCode::FORBIDDEN).await;
    send(app, request(active, "project-b", "connection-1"), StatusCode::NOT_FOUND).await;
    let revoked = super::revocation_tests::check_revoke(app, client, active, tenant, person, activation.revision).await;
    std::fs::write(access.path(), grant("project-a")).unwrap();
    registration.confirm_again(app, active).await;
    activation.retry_after_revocation(app, active).await;
    check(Lifecycle::Revoked, revoked).await;
    registration.worker.stop().await.unwrap();
    std::fs::write(access.path(), "connections = []").unwrap();
    send(app, query(), StatusCode::FORBIDDEN).await;
    for wrong_grant in [
        grant("project-a").replace(person.id().as_str(), "other"),
        grant("project-a").replace(tenant.as_str(), &KeyPair::new_account().public_key()),
    ] {
        std::fs::write(access.path(), wrong_grant).unwrap();
        send(app, query(), StatusCode::FORBIDDEN).await;
    }
    std::fs::write(access.path(), grant("project-a").replace("connection-1", "*")).unwrap();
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
