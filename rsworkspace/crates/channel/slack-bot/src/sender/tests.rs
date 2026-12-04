use super::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn channel(id: &str) -> SlackChannelId {
    SlackChannelId(id.to_string())
}

// ── extract_upload_filename ───────────────────────────────────────────────

#[test]
fn filename_basic_path() {
    assert_eq!(extract_upload_filename("https://example.com/foo/bar.png"), "bar.png");
}

#[test]
fn filename_strips_query() {
    assert_eq!(
        extract_upload_filename("https://cdn.example.com/image.jpg?X-Amz-Expires=300"),
        "image.jpg"
    );
}

#[test]
fn filename_trailing_slash_falls_back() {
    assert_eq!(extract_upload_filename("https://example.com/path/"), "file");
}

#[test]
fn filename_no_path_falls_back() {
    assert_eq!(extract_upload_filename("https://example.com"), "example.com");
}

// ── upload_file_to_slack (wiremock) ───────────────────────────────────────

#[tokio::test]
async fn upload_success() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/media/photo.png"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(b"PNGDATA".as_ref())
                .insert_header("content-type", "image/png"),
        )
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/files.getUploadURLExternal"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "upload_url": format!("{}/upload-slot", server.uri()),
            "file_id": "FTEST"
        })))
        .mount(&server)
        .await;

    Mock::given(method("PUT"))
        .and(path("/upload-slot"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/files.completeUploadExternal"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"ok": true})))
        .mount(&server)
        .await;

    let result = upload_file_to_slack(
        &HttpClient::new(),
        "xoxb-test",
        &channel("C123"),
        None,
        "look at this",
        &format!("{}/media/photo.png", server.uri()),
        &server.uri(),
        &RateLimiter::new(100.0),
    )
    .await;

    assert!(result.is_ok(), "{result:?}");
}

#[tokio::test]
async fn upload_with_thread_ts_and_empty_text() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/f.txt"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"hello".as_ref()))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/files.getUploadURLExternal"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "upload_url": format!("{}/slot", server.uri()),
            "file_id": "F2"
        })))
        .mount(&server)
        .await;

    Mock::given(method("PUT"))
        .and(path("/slot"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/files.completeUploadExternal"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"ok": true})))
        .mount(&server)
        .await;

    let ts = SlackTs("1234567890.000100".to_string());
    let result = upload_file_to_slack(
        &HttpClient::new(),
        "xoxb-test",
        &channel("C456"),
        Some(&ts),
        "",
        &format!("{}/f.txt", server.uri()),
        &server.uri(),
        &RateLimiter::new(100.0),
    )
    .await;

    assert!(result.is_ok(), "{result:?}");
}

#[tokio::test]
async fn upload_geturl_error_propagated() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/file.bin"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"data".as_ref()))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/files.getUploadURLExternal"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"ok": false, "error": "not_allowed"})),
        )
        .mount(&server)
        .await;

    let result = upload_file_to_slack(
        &HttpClient::new(),
        "xoxb-test",
        &channel("C123"),
        None,
        "",
        &format!("{}/file.bin", server.uri()),
        &server.uri(),
        &RateLimiter::new(100.0),
    )
    .await;

    assert!(result.is_err());
    assert!(
        result.unwrap_err().contains("not_allowed"),
        "expected not_allowed in error"
    );
}

#[tokio::test]
async fn upload_complete_error_propagated() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/f.bin"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"x".as_ref()))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/files.getUploadURLExternal"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "upload_url": format!("{}/slot", server.uri()),
            "file_id": "F3"
        })))
        .mount(&server)
        .await;

    Mock::given(method("PUT"))
        .and(path("/slot"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/files.completeUploadExternal"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"ok": false, "error": "invalid_auth"})),
        )
        .mount(&server)
        .await;

    let result = upload_file_to_slack(
        &HttpClient::new(),
        "xoxb-test",
        &channel("C123"),
        None,
        "",
        &format!("{}/f.bin", server.uri()),
        &server.uri(),
        &RateLimiter::new(100.0),
    )
    .await;

    assert!(result.is_err());
    assert!(
        result.unwrap_err().contains("invalid_auth"),
        "expected invalid_auth in error"
    );
}

#[test]
fn delete_message_roundtrip() {
    let msg = SlackDeleteMessage {
        channel: "C123".into(),
        ts: "1234567890.001".into(),
    };
    let json = serde_json::to_string(&msg).unwrap();
    let decoded: SlackDeleteMessage = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.channel, "C123");
    assert_eq!(decoded.ts, "1234567890.001");
}

#[test]
fn update_message_roundtrip() {
    let msg = SlackUpdateMessage {
        channel: "C456".into(),
        ts: "1234567890.002".into(),
        text: "updated text".into(),
        blocks: Some(serde_json::json!([{"type": "section"}])),
    };
    let json = serde_json::to_string(&msg).unwrap();
    let decoded: SlackUpdateMessage = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.channel, "C456");
    assert_eq!(decoded.ts, "1234567890.002");
    assert_eq!(decoded.text, "updated text");
    assert!(decoded.blocks.is_some());
}
