use super::*;
use trogonai_proto::model_access::provider_management::v1alpha1::{
    EnrollApprovedCredentialRequest as Enrollment, EnrollApprovedCredentialResponse as Confirmation,
};

fn post_enrollment(cookie: &str, reference: &str) -> Request<Body> {
    let enrollment = Enrollment {
        parent_node_id: "project-a".into(),
        secret_ref: reference.to_owned(),
    };
    Request::post(
        "/trogonai.model_access.provider_management.v1alpha1.ProviderEnrollmentService/EnrollApprovedCredential",
    )
    .header(header::ORIGIN, CONSOLE)
    .header(header::COOKIE, cookie)
    .header("x-a2a-caller-id", "ignored")
    .header(header::CONTENT_TYPE, "application/proto")
    .header("connect-protocol-version", "1")
    .body(Body::from(enrollment.encode_to_vec()))
    .unwrap()
}

pub(super) async fn check_relay(
    app: &Router,
    client: &async_nats::Client,
    active: &str,
    tenant: &TenantAccount,
    person: &SubjectPrincipal,
    reference: &str,
) {
    let subject = format!("{tenant}.model_access.v1.{person}.ProviderEnrollmentService.EnrollApprovedCredential");
    let mut requests = client.subscribe(subject).await.unwrap();
    client.flush().await.unwrap();
    send(app, post_enrollment("other=1", reference), StatusCode::UNAUTHORIZED).await;
    let mut foreign = post_enrollment(active, reference);
    foreign.headers_mut().remove(header::ORIGIN);
    send(app, foreign, StatusCode::FORBIDDEN).await;
    send(app, post_enrollment(active, "invalid"), StatusCode::BAD_REQUEST).await;
    for (reply, status) in [
        ("B".repeat(43), StatusCode::INTERNAL_SERVER_ERROR),
        (reference.to_owned(), StatusCode::OK),
    ] {
        let (response, ()) = tokio::join!(send(app, post_enrollment(active, reference), status), async {
            let request = tokio::time::timeout(Duration::from_secs(5), requests.next())
                .await
                .unwrap()
                .unwrap();
            let inbox = request.reply.unwrap();
            assert!(inbox.as_str().starts_with(&format!("_INBOX.{tenant}.{person}.")));
            assert!(
                request
                    .headers
                    .as_ref()
                    .is_none_or(|headers| headers.get("x-a2a-caller-id").is_none())
            );
            let command = Enrollment::decode_from_slice(&request.payload).unwrap();
            assert_eq!(command.parent_node_id, "project-a");
            assert!(command.secret_ref == reference);
            client
                .publish(inbox, Confirmation { secret_ref: reply }.encode_to_vec().into())
                .await
                .unwrap();
        });
        if status == StatusCode::OK {
            let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
            assert!(Confirmation::decode_from_slice(&bytes).unwrap().secret_ref == reference);
        }
    }
}
