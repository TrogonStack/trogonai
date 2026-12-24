use super::{Gateway, Store, TestAuthority, common};
use serde_json::{Value, json};
use std::sync::Arc;
use ulid::Ulid;

#[tokio::test]
async fn searches_current_replies_across_readable_channels() -> anyhow::Result<()> {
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
    let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
    let base = format!("http://{}/v1alpha1/boards/{board}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
    let http = reqwest::Client::new();
    let mutate = |data: Value| {
        http.post(format!("{base}:mutate"))
            .bearer_auth(&auth.owner)
            .json(&data)
            .send()
    };
    mutate(json!({"createName":"Search"})).await?.error_for_status()?;
    mutate(json!({"grant":{"id":"reader","pattern":"work/","grantee":{"person":"observer"},"permissions":["PERMISSION_READ"]}}))
        .await?
        .error_for_status()?;
    mutate(json!({"grant":{"id":"owner-work","pattern":"work/","grantee":{"person":"owner"},"permissions":["PERMISSION_READ","PERMISSION_POST"]}}))
        .await?
        .error_for_status()?;
    let post = |channel: &'static str, markdown: &'static str| {
        http.post(format!("{base}/messages:write"))
            .bearer_auth(&auth.owner)
            .json(&json!({"post":{"channel":channel,"content":{"markdown":markdown}}}))
            .send()
    };
    post("work", "unrelated").await?.error_for_status()?;
    let target: Value = post("work/child", "root text")
        .await?
        .error_for_status()?
        .json()
        .await?;
    post("work/other", "CAPACITY AXB").await?.error_for_status()?;
    post("elsewhere", "CAPACITY A_B%").await?.error_for_status()?;
    let id = target["threadId"].as_str().unwrap();
    let write = |data: Value| {
        http.post(format!("{base}/threads/{id}/messages:write"))
            .bearer_auth(&auth.owner)
            .json(&data)
            .send()
    };
    let reply: Value = write(json!({"reply":{"content":{"markdown":"Capacity a_b% confirmed"}}}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let query = |channel: &'static str, text: &'static str| {
        http.get(format!("{base}/threads"))
            .bearer_auth(&auth.observer)
            .query(&[("channel", channel), ("text", text), ("limit", "1")])
            .send()
    };
    let result: Value = query("work/", "CAPACITY A_B%")
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(result["threads"].as_array().unwrap().len(), 1);
    assert_eq!(result["threads"][0]["threadId"], id);
    let across_board: Value = query("", "a_b%").await?.error_for_status()?.json().await?;
    assert_eq!(across_board["threads"][0]["threadId"], id);
    assert_eq!(across_board["threads"][0]["channel"], "work/child");
    write(json!({"edit":{"messageId":reply["messageId"],"ifRevision":"1","content":{"markdown":"capacity revised"}}}))
        .await?
        .error_for_status()?;
    let old: Value = query("work/", "a_b%").await?.error_for_status()?.json().await?;
    assert!(old.get("threads").is_none_or(|v| v.as_array().unwrap().is_empty()));
    let updated: Value = query("", "REVISED").await?.error_for_status()?.json().await?;
    assert_eq!(updated["threads"][0]["threadId"], id);
    write(json!({"delete":{"messageId":reply["messageId"],"ifRevision":"2"}}))
        .await?
        .error_for_status()?;
    let deleted: Value = query("*", "REVISED").await?.error_for_status()?.json().await?;
    assert!(deleted.get("threads").is_none_or(|v| v.as_array().unwrap().is_empty()));
    server.abort();
    Ok(())
}
