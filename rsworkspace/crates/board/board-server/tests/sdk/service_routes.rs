use super::vercel_schemas_tests::Fixture;
use anyhow::Context;
use reqwest::{Client, Method, StatusCode};

#[tokio::test]
async fn gateway_serves_health_and_authenticated_apis_but_no_browser_page() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let origin = fixture.mount.strip_suffix("/compat/vercel").context("native origin")?;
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
        (Method::GET, "/healthz"),
        (Method::GET, "/-/startup"),
        (Method::GET, "/board"),
        (Method::GET, "/board/inspect"),
        (Method::GET, "/board.js"),
        (Method::POST, "/board/markdown"),
        (Method::GET, "/api/capabilities"),
        (Method::GET, "/auth/session"),
        (Method::GET, "/auth/login"),
    ] {
        let response = http.request(method.clone(), format!("{origin}{path}")).send().await?;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {path}");
    }
    Ok(())
}
