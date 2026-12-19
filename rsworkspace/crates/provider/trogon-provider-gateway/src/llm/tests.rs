use super::*;
use axum::{Router, http::HeaderMap, routing::post};
use uuid::Uuid;

#[tokio::test]
async fn native_sender_preserves_wire_bytes_and_invocation_identity() {
    trogon_std::tls::install_default_crypto_provider();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = NonZeroU16::new(listener.local_addr().unwrap().port()).unwrap();
    let key = Uuid::new_v4();
    let bearer = Uuid::new_v4().to_string();
    let pin = "a".repeat(64);
    let body =
        Bytes::from_static(br#" { "model":"gpt-6", "stream":true, "input":"\u0061", "tools":[], "future":1.00 } "#);
    let expected_pin = pin.clone();
    let expected_auth = format!("Bearer {bearer}");
    let app = Router::new().route(
        "/v1/responses",
        post(move |headers: HeaderMap, bytes: Bytes| async move {
            let value = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
            if value("idempotency-key") != Some(key.to_string().as_str())
                || value("content-type") != Some("application/json")
                || value("accept") != Some("text/event-stream")
                || value("x-trogonai-connection-sha256") != Some(expected_pin.as_str())
                || value("authorization") != Some(expected_auth.as_str())
            {
                return Err(axum::http::StatusCode::BAD_REQUEST);
            }
            Ok(bytes)
        }),
    );
    tokio::select! {
        result = axum::serve(listener, app) => panic!("unexpected listener termination: {result:?}"),
        result = async {
            let reply = send_native_responses(port, &bearer, &pin, key, body.clone()).await.unwrap();
            (reply.status(), reply.bytes().await.unwrap())
        } => {
            assert_eq!(result.0, reqwest::StatusCode::OK);
            assert_eq!(result.1, body);
        }
    }
}
