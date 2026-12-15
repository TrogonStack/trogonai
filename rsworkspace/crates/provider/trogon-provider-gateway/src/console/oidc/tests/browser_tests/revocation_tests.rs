use super::*;
use crate::connection_status::{PREFIX, STREAM};
use trogonai_proto::model_access::provider_management::v1alpha1::{
    RevokeConnectionRequest as Command, RevokeConnectionResponse as Confirmation,
};

fn post_revoke(cookie: &str, command: &Command) -> Request<Body> {
    Request::post("/trogonai.model_access.provider_management.v1alpha1.ProviderRevocationService/RevokeConnection")
        .header(header::ORIGIN, CONSOLE)
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/proto")
        .header("connect-protocol-version", "1")
        .body(Body::from(command.encode_to_vec()))
        .unwrap()
}

fn command(revision: u64) -> Command {
    Command {
        parent_node_id: "project-a".into(),
        connection_id: "connection-1".into(),
        expected_revision: revision,
        command_id: uuid::Uuid::new_v4().to_string(),
    }
}

pub(super) async fn check_revoke(
    app: &Router,
    client: &async_nats::Client,
    active: &str,
    tenant: &TenantAccount,
    person: &SubjectPrincipal,
    expected: u64,
) -> u64 {
    let grant = format!(
        "[[revocations]]\ntenant = '{tenant}'\nperson = '{}'\nproject = 'project-a'\nconnection_id = 'connection-1'\n",
        person.id()
    );
    let access = tempfile::NamedTempFile::new().unwrap();
    let write = |policy: &str| std::fs::write(access.path(), policy).unwrap();
    write(&grant.replace("revocations", "connections"));
    assert!(
        crate::revocation::serve(client, access.path().to_owned())
            .await
            .is_err()
    );
    write(&grant);
    let worker = crate::revocation::serve(client, access.path().to_owned())
        .await
        .unwrap();
    let request = command(expected);
    let revoke = || post_revoke(active, &request);
    let stream = jetstream::new(client.clone()).get_stream(STREAM).await.unwrap();
    let count = async || stream.get_info().await.unwrap().state.messages;
    let initial = count().await;
    send(app, post_revoke("other=1", &request), StatusCode::UNAUTHORIZED).await;
    let mut foreign = revoke();
    foreign.headers_mut().remove(header::ORIGIN);
    send(app, foreign, StatusCode::FORBIDDEN).await;
    for denied in [
        "revocations = []".to_owned(),
        grant.replace(person.id().as_str(), "another"),
        grant.replace(tenant.as_str(), &KeyPair::new_account().public_key()),
        grant.replace("connection-1", "other"),
        grant.replace("project-a", "other"),
    ] {
        write(&denied);
        send(app, revoke(), StatusCode::FORBIDDEN).await;
    }
    // Even an explicit grant cannot authorize a connection under the wrong parent.
    let mut wrong = request.clone();
    wrong.parent_node_id = "other".into();
    send(app, post_revoke(active, &wrong), StatusCode::FORBIDDEN).await;
    write(&grant);
    send(app, post_revoke(active, &command(0)), StatusCode::BAD_REQUEST).await;
    send(app, post_revoke(active, &command(expected + 1)), StatusCode::CONFLICT).await;
    assert_eq!(count().await, initial);

    // Discard the first response as if it was lost. The retry must recover
    // the first transition, including its exact committed position.
    drop(send(app, revoke(), StatusCode::OK).await);
    let stored = stream
        .get_last_raw_message_by_subject(&format!("{PREFIX}.{tenant}.connection-1"))
        .await
        .unwrap();
    let response = send(app, revoke(), StatusCode::OK).await;
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    assert_eq!(
        Confirmation::decode_from_slice(&body).unwrap(),
        Confirmation {
            command_id: request.command_id.clone(),
            connection_id: request.connection_id.clone(),
            parent_node_id: request.parent_node_id.clone(),
            revision: stored.sequence,
        }
    );
    let mut changed = request.clone();
    changed.expected_revision = stored.sequence;
    send(app, post_revoke(active, &changed), StatusCode::CONFLICT).await;
    send(app, post_revoke(active, &command(expected)), StatusCode::CONFLICT).await;
    write("revocations = []");
    send(app, revoke(), StatusCode::FORBIDDEN).await;
    assert_eq!(count().await, initial + 1);
    worker.stop().await.unwrap();
    stored.sequence
}

#[test]
fn revocation_requires_a_canonical_command_and_exact_receipt() {
    let request = command(7);
    for id in [
        uuid::Uuid::nil().to_string(),
        uuid::Uuid::from_u128(255).to_string().to_uppercase(),
        uuid::Uuid::new_v4().simple().to_string(),
    ] {
        assert!(
            crate::revocation::parse(&Command {
                command_id: id,
                ..request.clone()
            })
            .is_none()
        );
    }
    let reply = Confirmation {
        parent_node_id: request.parent_node_id.clone(),
        connection_id: request.connection_id.clone(),
        command_id: request.command_id.clone(),
        revision: u64::MAX,
    };
    assert!(crate::revocation::matches(&request, &reply));
    for wrong in [
        Confirmation {
            parent_node_id: "other".into(),
            ..reply.clone()
        },
        Confirmation {
            connection_id: "other".into(),
            ..reply.clone()
        },
        Confirmation {
            command_id: uuid::Uuid::new_v4().to_string(),
            ..reply.clone()
        },
        Confirmation {
            revision: 7,
            ..reply.clone()
        },
        Confirmation {
            revision: 0,
            ..reply.clone()
        },
    ] {
        assert!(!crate::revocation::matches(&request, &wrong));
    }
}
