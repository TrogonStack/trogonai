use grpc_nats_micro::{
    ContentType,
    status_codec::{Outcome, encode_reply},
};
use trogonai_base_proto::google::rpc::Code;
use trogonai_model_access_proto::provider_management::v1alpha1::{RunSessionTurnRequest, RunSessionTurnResponse};

use super::*;

fn turn(cookie: &str, command: &RunSessionTurnRequest) -> Request<Body> {
    Request::post("/trogonai.model_access.provider_management.v1alpha1.ProviderSessionService/RunSessionTurn")
        .header(header::ORIGIN, CONSOLE)
        .header(header::COOKIE, cookie)
        .header("x-a2a-caller-id", "ignored")
        .header(header::CONTENT_TYPE, "application/proto")
        .header("connect-protocol-version", "1")
        .body(Body::from(command.encode_to_vec()))
        .unwrap()
}

#[tokio::test]
async fn signed_in_session_turn_checks_scope_reply_bounds_and_logout_before_returning_text() {
    let BrowserFixture {
        _server,
        issuer,
        tenant,
        client,
        sessions,
        app,
        ..
    } = browser_fixture().await;
    let active = login(&app, &issuer, "other=1", "person.example").await;
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, active.parse().unwrap());
    let person = sessions.authenticate(&headers).unwrap();
    let subject = format!("{tenant}.model_access.v1.{person}.ProviderSessionService.RunSessionTurn");
    let mut requests = client.subscribe(subject.clone()).await.unwrap();
    client.flush().await.unwrap();

    let command = RunSessionTurnRequest {
        parent_node_id: "project-a".into(),
        connection_id: "connection-1".into(),
        expected_revision: 3,
        turn_id: uuid::Uuid::new_v4().to_string(),
        prompt: "a".repeat(3072),
    };
    send(&app, turn("other=1", &command), StatusCode::UNAUTHORIZED).await;
    let mut foreign = turn(&active, &command);
    foreign.headers_mut().remove(header::ORIGIN);
    send(&app, foreign, StatusCode::FORBIDDEN).await;
    let invalid = RunSessionTurnRequest {
        prompt: "a".repeat(3073),
        ..command.clone()
    };
    send(&app, turn(&active, &invalid), StatusCode::BAD_REQUEST).await;
    let oversized = RunSessionTurnRequest {
        prompt: "a".repeat(4096),
        ..command.clone()
    };
    send(&app, turn(&active, &oversized), StatusCode::TOO_MANY_REQUESTS).await;

    let answer = RunSessionTurnResponse {
        parent_node_id: command.parent_node_id.clone(),
        connection_id: command.connection_id.clone(),
        expected_revision: command.expected_revision,
        turn_id: command.turn_id.clone(),
        model: format!("bedrock/{}", BEDROCK.model),
        text: "b".repeat(64 * 1024),
    };
    let stale = RunSessionTurnResponse {
        turn_id: uuid::Uuid::new_v4().to_string(),
        ..answer.clone()
    };
    let denied = crate::settings_rpc::fault(Code::PERMISSION_DENIED, "private denial details");
    let success = || Outcome::Success(answer.encode_to_vec().into());
    for (outcome, status) in [
        (Outcome::Error(denied), StatusCode::FORBIDDEN),
        (
            Outcome::Success(stale.encode_to_vec().into()),
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
        (
            Outcome::Success(vec![0; 68 * 1024 + 1].into()),
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
        (Outcome::Success(vec![255].into()), StatusCode::SERVICE_UNAVAILABLE),
        (success(), StatusCode::OK),
        (success(), StatusCode::UNAUTHORIZED),
    ] {
        let (response, ()) =
            tokio::join!(send(&app, turn(&active, &command), status), async {
                let message = tokio::time::timeout(Duration::from_secs(5), requests.next())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(message.subject.as_str(), subject);
                let inbox = message.reply.unwrap();
                assert!(inbox.as_str().starts_with(&format!("_INBOX.{tenant}.{person}.")));
                assert!(message.headers.as_ref().is_none_or(|headers| {
                    headers.get("x-a2a-caller-id").is_none() && headers.get("cookie").is_none()
                }));
                assert_eq!(
                    RunSessionTurnRequest::decode_from_slice(&message.payload).unwrap(),
                    command
                );
                if status == StatusCode::UNAUTHORIZED {
                    send(&app, post("/auth/logout", &active), StatusCode::NO_CONTENT).await;
                }
                let reply = encode_reply(outcome, ContentType::Protobuf).unwrap();
                client
                    .publish_with_headers(inbox, reply.headers, reply.body)
                    .await
                    .unwrap();
            });
        if status == StatusCode::OK {
            let bytes = to_bytes(response.into_body(), 68 * 1024).await.unwrap();
            assert_eq!(RunSessionTurnResponse::decode_from_slice(&bytes).unwrap(), answer);
        } else {
            let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
            let body = std::str::from_utf8(&bytes).unwrap();
            assert!(!body.contains("private denial details"));
            assert!(!body.contains(&answer.text[..16]));
        }
    }
    send(&app, turn(&active, &command), StatusCode::UNAUTHORIZED).await;
}
