use super::{Gateway, Protocol, Store, TestAuthority, api, common};
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::sync::Arc;
use ulid::Ulid;

#[tokio::test]
async fn vercel_channel_creation_is_idempotent_and_requires_read_and_post() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let gateway = Gateway {
        store: Store::open(broker.jetstream().await).await?,
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let mount = format!("{endpoint}/compat/vercel");
    let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
    let router = gateway.router_with_vercel_reads(&board, mount.parse()?, "test-audience")?;
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let native = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    native
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Channels".into())),
            ..Default::default()
        })
        .await?;

    let http = reqwest::Client::new();
    let request = |token: &str, body: Value| {
        http.post(format!("{mount}/channels"))
            .bearer_auth(token)
            .json(&body)
            .send()
    };
    let channel = json!({"path": "ops/releases"});
    let (first, second) = tokio::try_join!(
        request(&auth.owner, channel.clone()),
        request(&auth.owner, channel.clone()),
    )?;
    let mut statuses = [first.status(), second.status()];
    statuses.sort_unstable();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CREATED]);
    for response in [first, second] {
        let status = response.status();
        let body: Value = response.json().await?;
        assert_eq!(
            body,
            json!({"channel":channel, "created":status == StatusCode::CREATED})
        );
    }

    for body in [
        json!({"path": "Ops/invalid"}),
        json!({"path":"ops/private", "private":true}),
    ] {
        let invalid = request(&auth.owner, body).await?;
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
        assert_eq!(invalid.json::<Value>().await?["error"]["code"], "invalid_request");
    }
    let listed: Value = http
        .get(format!("{mount}/channels"))
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(listed["channels"], json!([channel]));

    http.post(format!("{endpoint}/v1alpha1/boards/{board}:mutate"))
        .bearer_auth(&auth.owner)
        .json(&json!({
            "grant": {
                "id": "post-only",
                "pattern": "ops/",
                "grantee": {"person": "observer"},
                "permissions": ["PERMISSION_POST"]
            }
        }))
        .send()
        .await?
        .error_for_status()?;
    let denied = request(&auth.observer, channel).await?;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let denied_new = request(&auth.observer, json!({"path":"ops/hidden"})).await?;
    assert_eq!(denied_new.status(), StatusCode::FORBIDDEN);
    http.post(format!("{endpoint}/v1alpha1/boards/{board}:mutate"))
        .bearer_auth(&auth.owner)
        .json(&json!({
            "grant": {
                "id": "owner-ops",
                "pattern": "ops/",
                "grantee": {"person": "owner"},
                "permissions": ["PERMISSION_READ", "PERMISSION_POST"]
            }
        }))
        .send()
        .await?
        .error_for_status()?;
    let scoped = |token: &str, path: &str, scope: &str| {
        http.post(format!("{mount}/channels"))
            .bearer_auth(token)
            .header("x-board-can", scope)
            .json(&json!({"path":path}))
            .send()
    };
    let available = "ops/scoped";
    assert_eq!(
        scoped(&auth.owner, available, "ops/=read,post;ops/scoped=read")
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        scoped(&auth.observer, available, "ops/=read,post").await?.status(),
        StatusCode::FORBIDDEN
    );
    for expected in [StatusCode::CREATED, StatusCode::OK] {
        let response = scoped(&auth.owner, available, "ops/=read,post").await?;
        assert_eq!(response.status(), expected);
        assert_eq!(
            response.json::<Value>().await?,
            json!({"channel":{"path":available},"created":expected == StatusCode::CREATED})
        );
    }
    server.abort();
    Ok(())
}
