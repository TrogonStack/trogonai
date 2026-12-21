use super::{Gateway, Store, TestAuthority, api, common};
use connectrpc::Protocol;
use serde_json::{Value, json};
use std::sync::Arc;
use ulid::Ulid;

fn unread(value: &Value) -> u64 {
    value
        .get("unreadCount")
        .and_then(Value::as_str)
        .unwrap_or("0")
        .parse()
        .unwrap()
}

#[tokio::test]
async fn authenticated_inbox_rest_and_rpc_cover_read_rules() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let store = Store::open(broker.jetstream().await).await?;
    let gateway = Gateway {
        store,
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
    let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let observer_rpc = board_client::connect(&endpoint, Protocol::Grpc, Some(&auth.observer), None)?;
    let board = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
    owner
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Inbox".into())),
            ..Default::default()
        })
        .await?;
    let http = reqwest::Client::new();
    let mutate = format!("{endpoint}/v1alpha1/boards/{board}:mutate");
    http.post(&mutate)
        .bearer_auth(&auth.owner)
        .json(&json!({"grant":{"id":"observer","pattern":"*","grantee":{"person":"observer"},"permissions":["PERMISSION_READ","PERMISSION_POST"]}}))
        .send()
        .await?
        .error_for_status()?;
    let issue: Value = http
        .post(format!("{endpoint}/v1alpha1/boards/{board}/issues"))
        .bearer_auth(&auth.owner)
        .json(&json!({"channel":"eng","title":"Review the release"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let issue_id = issue["id"].as_str().unwrap().to_owned();
    let thread_id = issue["threadId"].as_str().unwrap();
    let subscription = format!("{endpoint}/v1alpha1/boards/{board}/issues/{issue_id}/subscription");
    http.put(&subscription)
        .bearer_auth(&auth.observer)
        .json(&json!({"subscribed":true}))
        .send()
        .await?
        .error_for_status()?;
    let comment = |key: &str, text: &str| {
        http.post(format!(
            "{endpoint}/v1alpha1/boards/{board}/threads/{thread_id}/messages:write"
        ))
        .bearer_auth(&auth.owner)
        .header("Idempotency-Key", key)
        .json(&json!({"reply":{"content":{"markdown":text}}}))
    };
    comment("one", "Please review @observer")
        .send()
        .await?
        .error_for_status()?;

    let inbox_url = format!("{endpoint}/v1alpha1/boards/{board}/inbox");
    let read = || http.get(&inbox_url).bearer_auth(&auth.observer);
    let first: Value = read().send().await?.error_for_status()?.json().await?;
    assert_eq!(first["unreadCount"], "1");
    assert_eq!(first["items"][0]["reasons"].as_array().unwrap().len(), 2);
    let replay: Value = read().send().await?.error_for_status()?.json().await?;
    assert_eq!(replay, first);

    let rpc = observer_rpc
        .read_inbox(api::ReadInboxRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(rpc.unread_count, 1);
    assert_eq!(rpc.items[0].reasons.len(), 2);

    let marked: Value = http
        .post(format!("{inbox_url}:markRead"))
        .bearer_auth(&auth.observer)
        .json(&json!({"issueId":issue_id,"throughRevision":1}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(unread(&marked), 0);
    for index in 1..=9 {
        comment(&format!("bulk-{index}"), &format!("@observer update {index}"))
            .send()
            .await?
            .error_for_status()?;
    }
    let nine: Value = read().send().await?.error_for_status()?.json().await?;
    assert_eq!(nine["items"][0]["revision"], "10");
    let ninth = nine["items"][0]["commentId"].as_str().unwrap().to_owned();
    let partial: Value = http
        .post(format!("{inbox_url}:acknowledge"))
        .bearer_auth(&auth.observer)
        .json(&json!({"issueId":issue_id,"throughRevision":9}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(unread(&partial), 1);
    assert_eq!(partial["items"][0]["revision"], "10");
    assert_eq!(partial["items"][0]["commentId"], ninth);

    let snoozed: Value = http
        .post(format!("{inbox_url}:snooze"))
        .bearer_auth(&auth.observer)
        .json(&json!({"issueId":issue_id,"untilMs":u64::MAX}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(unread(&snoozed), 0);
    comment("wake", "@observer direct mention")
        .send()
        .await?
        .error_for_status()?;
    let woken: Value = read().send().await?.error_for_status()?.json().await?;
    assert_eq!(unread(&woken), 1);

    http.post(format!("{inbox_url}:remind"))
        .bearer_auth(&auth.observer)
        .json(&json!({"issueId":issue_id,"remindAtMs":1}))
        .send()
        .await?
        .error_for_status()?;
    let reminded: Value = read().send().await?.error_for_status()?.json().await?;
    assert!(
        reminded["items"][0]["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason["kind"] == "reminder")
    );
    let before: Value = http
        .get(format!("{endpoint}/v1alpha1/boards/{board}/issues/{issue_id}"))
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    http.post(format!("{inbox_url}:dismiss"))
        .bearer_auth(&auth.observer)
        .json(&json!({"issueId":issue_id,"throughRevision":reminded["items"][0]["revision"]}))
        .send()
        .await?
        .error_for_status()?;
    let after: Value = http
        .get(format!("{endpoint}/v1alpha1/boards/{board}/issues/{issue_id}"))
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(before, after);

    http.post(&mutate)
        .bearer_auth(&auth.owner)
        .json(&json!({"revokeGrantId":"observer"}))
        .send()
        .await?
        .error_for_status()?;
    let revoked: Value = read().send().await?.error_for_status()?.json().await?;
    assert_eq!(unread(&revoked), 0);
    assert!(revoked.get("items").and_then(Value::as_array).is_none_or(Vec::is_empty));
    assert!(revoked.to_string().find("Review the release").is_none());

    let anonymous = http.get(&inbox_url).send().await?;
    assert_eq!(anonymous.status(), 401);
    server.abort();
    Ok(())
}
