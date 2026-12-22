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
        .post(format!(
            "{}/v1alpha1/boards/{}/handles:narrow",
            native_origin(&fixture)?,
            fixture.board
        ))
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
    let url = format!("{}/v1alpha1/boards/{}", native_origin(&fixture)?, fixture.board);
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
    assert_eq!(
        read(Some(session_tag(&fixture.auth.owner))).await?.status(),
        StatusCode::OK
    );
    // Another tab signed the browser in as someone else after this page showed the owner.
    assert_eq!(
        read(Some(session_tag(&fixture.auth.observer))).await?.status(),
        StatusCode::CONFLICT
    );
    Ok(())
}

#[tokio::test]
async fn service_only_gateway_keeps_health_and_authenticated_apis_without_dashboard_routes() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let origin = native_origin(&fixture)?;
    let http = Client::new();
    for path in ["/-/liveness", "/-/readiness"] {
        let response = http.get(format!("{origin}{path}")).send().await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.bytes().await?.is_empty());
    }
    let board = format!("{origin}/v1alpha1/boards/{}", fixture.board);
    assert_eq!(http.get(&board).send().await?.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        http.get(&board).bearer_auth(&fixture.auth.owner).send().await?.status(),
        StatusCode::OK
    );
    for (method, path) in [
        (reqwest::Method::GET, "/healthz"),
        (reqwest::Method::GET, "/-/startup"),
        (reqwest::Method::GET, "/board"),
        (reqwest::Method::GET, "/board/inspect"),
        (reqwest::Method::GET, "/board.js"),
        (reqwest::Method::POST, "/board/markdown"),
        (reqwest::Method::GET, "/api/capabilities"),
        (reqwest::Method::GET, "/auth/session"),
        (reqwest::Method::GET, "/auth/login"),
    ] {
        let response = http.request(method.clone(), format!("{origin}{path}")).send().await?;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {path}");
    }
    Ok(())
}

/// Every route a page can reach with its cookie runs the session-tag check, not only the board read: the page
/// attaches its tag to each request, and a tag for another session must be refused before anything is served.
#[tokio::test]
async fn every_cookie_route_refuses_a_page_acting_for_a_replaced_session() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let origin = native_origin(&fixture)?;
    let board = &fixture.board;
    let stale = session_tag(&fixture.auth.observer);
    let routes = [
        (
            "REST read",
            reqwest::Method::GET,
            format!("{origin}/v1alpha1/boards/{board}"),
            json!(null),
        ),
        (
            "REST mutation",
            reqwest::Method::POST,
            format!("{origin}/v1alpha1/boards/{board}:mutate"),
            json!({"createName": "Renamed"}),
        ),
        (
            "REST stream",
            reqwest::Method::POST,
            format!("{origin}/v1alpha1/boards/{board}/events:tail"),
            json!({"filter": {}}),
        ),
        (
            "attachment download",
            reqwest::Method::GET,
            format!("{origin}/v1alpha1/boards/{board}/attachments/none"),
            json!(null),
        ),
        (
            "attachment upload",
            reqwest::Method::POST,
            format!("{origin}/v1alpha1/boards/{board}/attachments"),
            json!(null),
        ),
        (
            "inspector sync read",
            reqwest::Method::GET,
            format!("{origin}/v1alpha1/boards/{board}/threads/none/external"),
            json!(null),
        ),
        (
            "Connect RPC",
            reqwest::Method::POST,
            format!("{origin}/trogonai.board.v1alpha1.BoardService/GetBoard"),
            json!({"boardId": board}),
        ),
        (
            "compat read",
            reqwest::Method::GET,
            format!("{}/channels", fixture.mount),
            json!(null),
        ),
    ];
    for (name, method, url, body) in routes {
        let request = |tag: Option<&str>| {
            let mut request = Client::new()
                .request(method.clone(), &url)
                .header("cookie", session_cookie(&fixture.auth.owner));
            if let Some(tag) = tag {
                request = request.header("board-session", tag);
            }
            if !body.is_null() {
                request = request.json(&body);
            }
            request
        };
        let refused = request(Some(&stale)).send().await?;
        let status = refused.status();
        assert!(
            status == StatusCode::CONFLICT || status == StatusCode::SERVICE_UNAVAILABLE,
            "{name}: a tag for another session got {status}"
        );
        // The same request with the right tag is not refused for its tag.
        let accepted = request(Some(&session_tag(&fixture.auth.owner))).send().await?;
        assert_ne!(
            accepted.status(),
            StatusCode::CONFLICT,
            "{name}: the matching tag was refused"
        );
    }
    Ok(())
}
