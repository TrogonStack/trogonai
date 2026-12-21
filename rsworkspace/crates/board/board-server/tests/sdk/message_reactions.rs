use super::{Gateway, Store, TestAuthority, api, common};
use anyhow::Result;
use connectrpc::Protocol;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::sync::Arc;
use ulid::Ulid;

#[tokio::test]
async fn general_message_reactions_are_normalized_authorized_and_replayable() -> Result<()> {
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
    let server = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
    let board = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
    let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    owner
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Reactions".into())),
            ..Default::default()
        })
        .await?;

    let http = Client::new();
    let base = format!("{endpoint}/v1alpha1/boards/{board}");
    let root = http
        .post(format!("{base}/messages:write"))
        .bearer_auth(&auth.owner)
        .json(&json!({"post":{"channel":"shared","content":{"markdown":"Ordinary thread"}}}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let thread = root["threadId"].as_str().unwrap();
    let reply = http
        .post(format!("{base}/threads/{thread}/messages:write"))
        .bearer_auth(&auth.owner)
        .json(&json!({"reply":{"content":{"markdown":"Ordinary reply"}}}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let message = reply["messageId"].as_str().unwrap();
    let url = format!("{base}/threads/{thread}/messages/{message}/reactions");
    let react = |token: &str, emoji: &str, remove: bool| {
        http.post(&url)
            .bearer_auth(token)
            .json(&json!({"emoji":emoji,"remove":remove}))
            .send()
    };
    let grant = |permissions: &[&str]| {
        http.post(format!("{base}:mutate"))
            .bearer_auth(&auth.owner)
            .json(&json!({
                "grant":{
                    "id":if permissions.len() == 1 {"reader"} else {"reactor"},"pattern":"*","grantee":{"person":"observer"},
                    "permissions":permissions
                }
            }))
            .send()
    };

    let added = react(&auth.owner, ":+1:", false)
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(
        added["reactions"],
        json!([{"emoji":"thumbs_up","count":1,"viewerReacted":true}])
    );
    assert_eq!(added["revision"], reply["revision"]);
    assert_eq!(
        react(&auth.owner, "👍", false)
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?,
        added
    );
    grant(&["PERMISSION_READ"]).await?.error_for_status()?;
    assert_eq!(
        react(&auth.observer, "thumbs_up", false).await?.status(),
        StatusCode::FORBIDDEN
    );
    grant(&["PERMISSION_READ", "PERMISSION_REACT"])
        .await?
        .error_for_status()?;
    let view = http
        .get(format!("{base}/threads/{thread}"))
        .bearer_auth(&auth.observer)
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(
        view["messages"][1]["reactions"],
        json!([{"emoji":"thumbs_up","count":1}])
    );
    let combined = react(&auth.observer, "thumbsup", false)
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(
        combined["reactions"],
        json!([{"emoji":"thumbs_up","count":2,"viewerReacted":true}])
    );
    let removed = react(&auth.owner, "thumbs_up", true)
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(removed["reactions"], json!([{"emoji":"thumbs_up","count":1}]));
    let feed = owner
        .read_events(serde_json::from_value(json!({
            "boardId":board,"after":reply["cursor"],"filter":{"thread":thread}
        }))?)
        .await?
        .into_owned();
    let reactions: Vec<_> = feed
        .events
        .iter()
        .filter(|event| event.kind.starts_with("reaction."))
        .collect();
    assert_eq!(
        reactions.iter().map(|event| event.kind.as_str()).collect::<Vec<_>>(),
        ["reaction.added", "reaction.added", "reaction.removed"]
    );
    for event in reactions {
        assert_eq!(serde_json::to_value(event)?["reactionEmoji"], "thumbs_up");
    }
    http.post(format!("{base}/threads/{thread}/messages:write"))
        .bearer_auth(&auth.owner)
        .json(&json!({"delete":{"messageId":message,"ifRevision":reply["revision"]}}))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        react(&auth.owner, "thumbs_up", false).await?.status(),
        StatusCode::NOT_FOUND
    );
    let deleted = http
        .get(format!("{base}/threads/{thread}"))
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert!(deleted["messages"][1]["reactions"].is_null());
    server.abort();
    Ok(())
}
