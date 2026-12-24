use super::{Gateway, Store, TestAuthority, api, common};
use anyhow::Result;
use connectrpc::Protocol;
use reqwest::Client;
use serde_json::{Value, json};
use std::sync::Arc;
use ulid::Ulid;

#[tokio::test]
async fn thread_reports_native_task_actions_for_the_current_viewer() -> Result<()> {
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
    board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Task access".into())),
            ..Default::default()
        })
        .await?;

    let http = Client::new();
    let base = format!("{endpoint}/v1alpha1/boards/{board}");
    let grant = |id: &str, permissions: &[&str]| {
        http.post(format!("{base}:mutate"))
            .bearer_auth(&auth.owner)
            .json(&json!({"grant":{"id":id,"pattern":"*","grantee":{"person":"observer"},"permissions":permissions}}))
            .send()
    };
    grant("read", &["PERMISSION_READ", "PERMISSION_LABEL"])
        .await?
        .error_for_status()?;
    let task = http
        .post(format!("{base}/tasks:change"))
        .bearer_auth(&auth.owner)
        .json(
            &json!({"create":{"post":{"channel":"work","content":{"markdown":"Task to claim"}},"assignee":"observer"}}),
        )
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let thread_id = task["threadId"].as_str().unwrap();
    let task_id = task["taskId"].as_str().unwrap();
    assert!(thread_id.starts_with("thr_"));
    assert!(task_id.starts_with("tsk_"));
    let thread_url = format!("{base}/threads/{thread_id}");
    let change_url = format!("{base}/tasks/{task_id}:change");
    let wrong_kind = http
        .post(format!("{base}/tasks/{thread_id}:change"))
        .bearer_auth(&auth.owner)
        .json(&json!({"cancel":{}}))
        .send()
        .await?;
    assert_eq!(wrong_kind.status(), reqwest::StatusCode::BAD_REQUEST);
    let wrong_dependency = http
        .post(&change_url)
        .bearer_auth(&auth.owner)
        .json(&json!({"needs":{"needs":[thread_id]}}))
        .send()
        .await?;
    assert_eq!(wrong_dependency.status(), reqwest::StatusCode::BAD_REQUEST);
    let ordinary_view = http
        .get(&thread_url)
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert!(ordinary_view.get("taskAccess").is_none());
    assert_eq!(ordinary_view["task"]["id"], task_id);
    assert_eq!(ordinary_view["task"]["threadId"], thread_id);
    let view = |token: &str| {
        http.get(&thread_url)
            .query(&[("includeTaskAccess", true)])
            .bearer_auth(token)
            .send()
    };
    let observer = view(&auth.observer).await?.error_for_status()?.json::<Value>().await?;
    assert_eq!(
        observer["taskAccess"],
        json!({}),
        "label access alone does not authorize a native claim"
    );
    grant("post", &["PERMISSION_POST"]).await?.error_for_status()?;
    let owner = view(&auth.owner).await?.error_for_status()?.json::<Value>().await?;
    assert_eq!(
        owner["taskAccess"],
        json!({"canAssign":true,"canEditNeeds":true,"canBlock":true,"canCancel":true}),
        "the owner may configure a task assigned to another actor"
    );
    let observer = view(&auth.observer).await?.error_for_status()?.json::<Value>().await?;
    assert_eq!(observer["taskAccess"], json!({"canClaim":true,"canBlock":true}));

    http.post(&change_url)
        .bearer_auth(&auth.observer)
        .json(&json!({"claim":{"leaseMs":"60000"}}))
        .send()
        .await?
        .error_for_status()?;
    let observer = view(&auth.observer).await?.error_for_status()?.json::<Value>().await?;
    assert_eq!(
        observer["taskAccess"],
        json!({"canManageLease":true,"canComplete":true,"canBlock":true})
    );
    let mut tail = http
        .post(format!("{base}/events:tail"))
        .bearer_auth(&auth.owner)
        .json(&json!({"filter":{"threadId":task["threadId"],"kinds":["task.renewed"],"includeBookkeeping":true}}))
        .send()
        .await?
        .error_for_status()?;
    let renewed = http
        .post(&change_url)
        .bearer_auth(&auth.observer)
        .json(&json!({"renew":{"epoch":observer["task"]["lease"]["epoch"],"leaseMs":"120000"}}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let renewal_event = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut data = Vec::new();
        while let Some(chunk) = tail.chunk().await? {
            data.extend_from_slice(&chunk);
            if let Some(pos) = data.iter().position(|&byte| byte == b'\n') {
                return Ok::<_, anyhow::Error>(serde_json::from_slice::<Value>(&data[..pos])?);
            }
        }
        anyhow::bail!("event tail closed before renewal");
    })
    .await??;
    assert_eq!(renewal_event["kind"], "task.renewed");
    assert_eq!(renewal_event["task"]["lease"], renewed["lease"]);
    assert_eq!(renewal_event["task"]["id"], task_id);
    assert_eq!(renewed["taskId"], task_id);
    drop(tail);
    let owner = view(&auth.owner).await?.error_for_status()?.json::<Value>().await?;
    assert_eq!(
        owner["taskAccess"],
        json!({"canAssign":true,"canCancel":true}),
        "a manager may reassign a claimed task, but cannot edit needs or use another actor's lease"
    );
    http.post(format!("{base}:mutate"))
        .bearer_auth(&auth.owner)
        .json(&json!({"revokeGrantId":"post"}))
        .send()
        .await?
        .error_for_status()?;
    let observer = view(&auth.observer).await?.error_for_status()?.json::<Value>().await?;
    assert_eq!(
        observer["taskAccess"],
        json!({}),
        "revoked post access removes the lease actions"
    );
    http.post(&change_url)
        .bearer_auth(&auth.owner)
        .json(&json!({"cancel":{}}))
        .send()
        .await?
        .error_for_status()?;
    let canceled = view(&auth.owner).await?.error_for_status()?.json::<Value>().await?;
    assert_eq!(canceled["task"]["state"], "canceled");
    assert_eq!(canceled["taskAccess"], json!({"canReopen":true}));
    server.abort();
    Ok(())
}
