use super::*;
use twilight_http::request::TryIntoRequest;

#[tokio::test]
async fn a_reply_pings_nobody_it_mentions() {
    trogon_std::install_default_crypto_provider();
    let http = Client::new("token".to_string());
    let request = reply(&http, Id::new(1), "@everyone @here <@&2> <@3>")
        .try_into_request()
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(request.body().unwrap()).unwrap();

    assert_eq!(body["content"], "@everyone @here <@&2> <@3>");
    assert_eq!(body["allowed_mentions"], serde_json::json!({ "parse": [] }));
}

#[tokio::test]
async fn an_edit_replaces_the_text_and_still_pings_nobody() {
    trogon_std::install_default_crypto_provider();
    let http = Client::new("token".to_string());
    let sent: Message = serde_json::from_value(serde_json::json!({
        "id": "10", "channel_id": "1", "author": { "id": "2", "username": "bot", "discriminator": "0", "avatar": null },
        "content": "@every", "timestamp": "2026-01-01T00:00:00+00:00", "edited_timestamp": null, "tts": false,
        "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [], "embeds": [],
        "pinned": false, "type": 0
    }))
    .unwrap();
    let request = edit(&http, &sent, "@everyone").try_into_request().unwrap();
    assert!(
        request.path().to_string().ends_with("channels/1/messages/10"),
        "{}",
        request.path()
    );
    let body: serde_json::Value = serde_json::from_slice(request.body().unwrap()).unwrap();

    assert_eq!(body["content"], "@everyone");
    assert_eq!(body["allowed_mentions"], serde_json::json!({ "parse": [] }));
}
