use super::*;
use axum::extract::State;
use axum::http::Uri;
use axum::{Json, Router};
use channel_acp_port::{EditText, SendText, SendTyping};
use serde_json::Value;
use tokio::sync::mpsc;

async fn reject_request(
    State(requests): State<mpsc::Sender<(String, Value)>>,
    uri: Uri,
    Json(body): Json<Value>,
) -> Json<Value> {
    requests.send((uri.path().to_owned(), body)).await.unwrap();
    Json(serde_json::from_str(r#"{"ok":false,"error_code":400,"description":"Bad Request: chat not found"}"#).unwrap())
}

#[tokio::test]
async fn outbound_adapters_forward_chat_and_text_and_preserve_api_errors() {
    let (sent, mut requests) = mpsc::channel(3);
    let app = Router::new().fallback(reject_request).with_state(sent);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                stopped.await.unwrap();
            })
            .await
            .unwrap();
    });
    let bot = Bot::new("fixture-token").set_api_url(format!("http://{address}").parse().unwrap());
    let outbound = TelegramOutbound::new(bot);
    assert!(matches!(outbound.typing(42).await, Err(teloxide::RequestError::Api(_))));
    assert!(matches!(
        outbound.send_text(-7, "hello").await,
        Err(teloxide::RequestError::Api(_))
    ));
    let (typing_path, typing) = requests.recv().await.unwrap();
    assert!(typing_path.ends_with("/SendChatAction"));
    assert_eq!(typing["chat_id"], 42);
    assert_eq!(typing["action"], "typing");
    let (text_path, text) = requests.recv().await.unwrap();
    assert!(text_path.ends_with("/SendMessage"));
    assert_eq!(text["chat_id"], -7);
    assert_eq!(text["text"], "hello");

    // Through bytes, not `Value`: teloxide's flattened types do not round-trip
    // through `Value` (see `parse/tests.rs`).
    let sent: Message = serde_json::from_slice(
        &serde_json::to_vec(&serde_json::json!({
            "message_id": 9, "date": 1_700_000_000,
            "chat": { "id": -7, "type": "private", "first_name": "Test" },
            "text": "hel"
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(matches!(
        outbound.edit_text(-7, &sent, "hello").await,
        Err(teloxide::RequestError::Api(_))
    ));
    let (edit_path, edit) = requests.recv().await.unwrap();
    assert!(edit_path.ends_with("/EditMessageText"));
    assert_eq!(edit["chat_id"], -7);
    assert_eq!(edit["message_id"], 9);
    assert_eq!(edit["text"], "hello");
    stop.send(()).unwrap();
    server.await.unwrap();
}

async fn not_modified() -> Json<Value> {
    Json(serde_json::json!({
        "ok": false,
        "error_code": 400,
        "description": "Bad Request: message is not modified: specified new message content and reply markup are exactly the same as a current content and reply markup of the message"
    }))
}

/// An edit to the text a message already shows has reached its goal, so it
/// succeeds; otherwise a reply whose last edit landed but whose response was
/// lost could never finish.
#[tokio::test]
async fn an_edit_to_the_text_already_shown_succeeds() {
    let app = Router::new().fallback(not_modified);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let bot = Bot::new("fixture-token").set_api_url(format!("http://{address}").parse().unwrap());
    let outbound = TelegramOutbound::new(bot);
    let sent: Message = serde_json::from_slice(
        &serde_json::to_vec(&serde_json::json!({
            "message_id": 9, "date": 1_700_000_000,
            "chat": { "id": -7, "type": "private", "first_name": "Test" },
            "text": "hello"
        }))
        .unwrap(),
    )
    .unwrap();

    outbound
        .edit_text(-7, &sent, "hello")
        .await
        .expect("an unchanged edit is not a failure");
    server.abort();
}
