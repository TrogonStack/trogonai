use super::vercel_schemas_tests::Fixture;
use anyhow::Context;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{Client, StatusCode};
use serde_json::json;
use sha2::{Digest as _, Sha256};

/// The test authority resolves a session whose id is the SHA-256 of a test token to that token's caller.
fn session_id(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}

fn session_cookie(token: &str) -> String {
    format!("__Host-board_session={}", session_id(token))
}

/// The tag `/auth/session` reports for a session: the first eight bytes of its SHA-256, in hex.
fn session_tag(token: &str) -> String {
    Sha256::digest(session_id(token).as_bytes())[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn native_origin(fixture: &Fixture) -> anyhow::Result<&str> {
    fixture.mount.strip_suffix("/compat/vercel").context("native origin")
}

#[tokio::test]
async fn a_browser_session_cannot_issue_a_handle() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let response = Client::new()
        .post(format!("{}/v1/boards/{}/handles:narrow", native_origin(&fixture)?, fixture.board))
        .header("cookie", session_cookie(&fixture.auth.owner))
        .json(&json!({"profile":"reviewer","can":["PERMISSION_READ"],"ttlSeconds":60}))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn a_page_acting_for_a_replaced_session_is_refused() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let url = format!("{}/v1/boards/{}", native_origin(&fixture)?, fixture.board);
    let read = |tag: Option<String>| {
        let request = Client::new()
            .get(&url)
            .header("cookie", session_cookie(&fixture.auth.owner));
        match tag {
            Some(tag) => request.header("board-session", tag),
            None => request,
        }
        .send()
    };
    assert_eq!(read(None).await?.status(), StatusCode::OK);
    assert_eq!(read(Some(session_tag(&fixture.auth.owner))).await?.status(), StatusCode::OK);
    // Another tab signed the browser in as someone else after this page showed the owner.
    assert_eq!(
        read(Some(session_tag(&fixture.auth.observer))).await?.status(),
        StatusCode::CONFLICT
    );
    Ok(())
}
