use super::*;
use anyhow::{Context, Result};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use trogon_std::env::{ReadEnv, SystemEnv};

async fn body(request: RequestBuilder, status: StatusCode) -> Result<Value> {
    let response = request.send().await?;
    let actual = response.status();
    let text = response.text().await?;
    assert_eq!(actual, status, "{text}");
    Ok(serde_json::from_str(&text)?)
}

#[tokio::test]
async fn vercel_message_writes_guard_the_content_revision_and_reply_target() -> Result<()> {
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
    let http = Client::new();
    let board_url = format!("{endpoint}/v1alpha1/boards/{board}");
    let native = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    native
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName(
                "Vercel message writes".into(),
            )),
            ..Default::default()
        })
        .await?;

    let post = |path: &str, params: Value| {
        http.post(format!("{mount}/messages{path}"))
            .bearer_auth(&auth.owner)
            .json(&params)
    };
    for invalid in [
        json!({"channel":"general/support","text":"Attachment","attachments":["placeholder"]}),
        json!({"channel":"Bad Channel","text":"New root"}),
        json!({"channel":"general/support","text":"Unknown field","private":true}),
        json!({"channel":"general/support","text":"Malformed ref","re":null}),
        json!({"channel":"general/support","text":"No anchor here","after":"other"}),
    ] {
        assert_eq!(
            body(post("", invalid), StatusCode::BAD_REQUEST).await?["error"]["code"],
            "invalid_request"
        );
    }
    for unsupported in [json!({"channel":"general/support","text":"External","sync":["slack:test"]})] {
        assert_eq!(
            body(post("", unsupported), StatusCode::NOT_IMPLEMENTED).await?["error"]["code"],
            "not_supported"
        );
    }
    assert_eq!(
        body(
            post(
                "",
                json!({"channel":"general/support","text":"```json#some-schema@1\n{}\n```"})
            ),
            StatusCode::BAD_REQUEST,
        )
        .await?["error"]["code"],
        "schema_not_found",
    );
    assert_eq!(
        body(
            post("", json!({"channel":"general/support","text":"Cannot ignore a scope"}))
                .header("x-board-can", "general/support=read"),
            StatusCode::FORBIDDEN,
        )
        .await?["error"]["code"],
        "forbidden"
    );
    body(
        http.post(format!("{mount}/schemas"))
            .bearer_auth(&auth.owner)
            .json(&json!({
                "name":"notice","version":1,
                "schema":{"type":"object","required":["title"],"properties":{"title":{"type":"string"}}},
            })),
        StatusCode::OK,
    )
    .await?;
    for text in ["~~~json#notice@1\n[]\n~~~", "~~~json#notice@1\n{}\n~~~"] {
        let failed = body(
            post("", json!({"channel":"general/support","text":text,"id":"notice"})),
            StatusCode::BAD_REQUEST,
        )
        .await?;
        assert_eq!(failed["error"]["code"], "invalid_block");
    }
    let notice = body(
        post(
            "",
            json!({"channel":"general/schema","text":"~~~json#notice@1\n{\"title\":\"Ready\"}\n~~~","id":"notice"}),
        ),
        StatusCode::CREATED,
    )
    .await?;
    assert_eq!(
        notice["message"]["blocks"],
        json!([
            {"schema":"notice","version":1,"data":{"title":"Ready"}},
        ])
    );
    let root_input =
        json!({"channel":"general/support","text":"Open incident","labels":{"priority":"high"},"id":"create-root"});
    let created = body(post("", root_input.clone()), StatusCode::CREATED).await?;
    let root = created["message"]["id"].as_str().context("root id")?;
    assert_eq!(created["message"]["thread"], root);
    assert_eq!(created["message"]["labels"]["priority"], "high");
    assert_eq!(
        body(post("", root_input), StatusCode::CREATED).await?["message"]["id"],
        root
    );
    let retried = body(
        post(
            "",
            json!({"channel":"general/support","text":"Different retry text","id":"create-root"}),
        ),
        StatusCode::CREATED,
    )
    .await?;
    assert_eq!(retried["message"]["id"], root);
    assert_eq!(retried["message"]["text"], "Open incident");
    let replied = body(
        post("", json!({"re":root,"after":root,"text":"First reply"})),
        StatusCode::CREATED,
    )
    .await?;
    let reply = replied["message"]["id"].as_str().context("reply id")?;
    assert_eq!(replied["message"]["re"], root);
    assert_eq!(replied["message"]["replyTo"], Value::Null);
    let nested_input = json!({"re":reply,"after":reply,"text":"Reply to reply","id":"create-reply"});
    let nested = body(post("", nested_input.clone()), StatusCode::CREATED).await?;
    let nested_id = nested["message"]["id"].as_str().context("nested reply id")?;
    assert_eq!(nested["message"]["re"], root);
    assert_eq!(nested["message"]["replyTo"], reply);
    assert_eq!(
        body(post("", nested_input), StatusCode::CREATED).await?["message"]["id"],
        nested_id
    );
    assert_eq!(
        body(
            post("", json!({"re":root,"after":reply,"text":"Stale reply"})),
            StatusCode::CONFLICT
        )
        .await?["error"]["code"],
        "newer_message"
    );
    assert_eq!(
        body(
            post("", json!({"re":root,"after":"unrelated","text":"Foreign anchor"})),
            StatusCode::BAD_REQUEST
        )
        .await?["error"]["code"],
        "invalid_after"
    );

    let retried = body(
        post(
            "",
            json!({"re":reply,"after":root,"text":"Changed text and stale anchor","id":"create-reply"}),
        ),
        StatusCode::CREATED,
    )
    .await?;
    assert_eq!(retried["message"]["id"], nested_id);
    assert_eq!(retried["message"]["text"], "Reply to reply");

    let revision = nested["message"]["revision"].clone();
    let version = nested["message"]["version"].as_u64().context("initial version")?;
    http.post(format!("{board_url}/threads/{root}/messages/{nested_id}/reactions"))
        .bearer_auth(&auth.owner)
        .json(&json!({"emoji":"eyes"}))
        .send()
        .await?
        .error_for_status()?;
    http.post(format!("{board_url}/threads/{root}/messages:write"))
        .bearer_auth(&auth.owner)
        .json(&json!({"labels":{"messageId":nested_id,"changes":[{"key":"state","value":"reviewed","any":{}}]}}))
        .send()
        .await?
        .error_for_status()?;
    let view = || {
        http.get(format!("{mount}/messages/{nested_id}"))
            .bearer_auth(&auth.owner)
    };
    let before_edit = body(view(), StatusCode::OK).await?;
    let before_edit = &before_edit["replies"][1];
    assert_eq!(before_edit["revision"], revision);
    assert!(before_edit["version"].as_u64().context("updated version")? > version);
    assert_eq!(before_edit["reactions"]["eyes"], json!(["owner"]));
    assert_eq!(before_edit["labels"]["state"], "reviewed");

    let edit = format!("/{nested_id}/edit");
    let delete = format!("/{nested_id}/delete");
    let (first, second) = tokio::join!(
        post(&edit, json!({"text":"Ready A","revision":revision})).send(),
        post(&edit, json!({"text":"Ready B","revision":revision})).send(),
    );
    let (first, second) = (first?, second?);
    let (accepted, refused) = if first.status() == StatusCode::OK {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(accepted.status(), StatusCode::OK);
    assert_eq!(accepted.json::<Value>().await?, json!({"ok":true}));
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert_eq!(refused.json::<Value>().await?["error"]["code"], "revision_conflict");
    assert_eq!(
        body(post(&delete, json!({"revision":revision})), StatusCode::CONFLICT).await?["error"]["code"],
        "revision_conflict"
    );
    let after_edit = body(view(), StatusCode::OK).await?;
    let edited_revision = &after_edit["replies"][1]["revision"];
    assert_ne!(edited_revision, &revision);
    assert_eq!(
        body(post(&delete, json!({"revision":edited_revision})), StatusCode::OK).await?,
        json!({"ok":true})
    );
    let deleted = body(view(), StatusCode::OK).await?;
    assert_eq!(deleted["replies"][1]["deleted"], true);
    assert_eq!(deleted["replies"][1]["text"], "");
    assert_eq!(
        body(
            post(&edit, json!({"text":"Too late","revision":edited_revision})),
            StatusCode::CONFLICT
        )
        .await?["error"]["code"],
        "revision_conflict"
    );
    assert_eq!(
        body(post(&delete, json!({})), StatusCode::OK).await?,
        json!({"ok":true})
    );

    let late = body(
        post(
            "",
            json!({"re":root,"after":reply,"text":"The deleted reply still counts"}),
        ),
        StatusCode::CONFLICT,
    )
    .await?;
    assert_eq!(late["error"]["code"], "newer_message");
    let left = post("", json!({"re":root,"after":nested_id,"text":"Competing reply A"}));
    let right = post("", json!({"re":root,"after":nested_id,"text":"Competing reply B"}));
    let (left, right) = tokio::join!(left.send(), right.send());
    let (left, right) = (left?, right?);
    let (accepted, rejected) = if left.status() == StatusCode::CREATED {
        (left, right)
    } else {
        (right, left)
    };
    assert_eq!(accepted.status(), StatusCode::CREATED);
    assert_eq!(rejected.status(), StatusCode::CONFLICT);
    assert_eq!(rejected.json::<Value>().await?["error"]["code"], "newer_message");

    let observer_post = |path: &str, params: Value| {
        http.post(format!("{mount}/messages{path}"))
            .bearer_auth(&auth.observer)
            .json(&params)
    };
    assert_eq!(
        body(
            observer_post("", json!({"re":root,"text":"Hidden reply"})),
            StatusCode::NOT_FOUND,
        )
        .await?["error"]["code"],
        "message_not_found",
    );
    body(
        http.post(format!("{board_url}:mutate"))
            .bearer_auth(&auth.owner)
            .json(&json!({"grant":{
                "id":"observer-post", "pattern":"*", "grantee":{"person":"observer"},
                "permissions":["PERMISSION_READ","PERMISSION_POST","PERMISSION_MANAGE"]
            }})),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        body(
            observer_post(
                "",
                json!({"re":root,"text":"Unauthorized label","labels":{"priority":"low"}})
            ),
            StatusCode::FORBIDDEN,
        )
        .await?["error"]["code"],
        "forbidden",
    );
    assert_eq!(
        body(
            observer_post(&format!("/{root}/delete"), json!({})),
            StatusCode::FORBIDDEN,
        )
        .await?["error"]["code"],
        "forbidden",
    );
    assert_eq!(
        body(
            observer_post(
                "",
                json!({"channel":"general/support","text":"Reused key","id":"create-root"})
            ),
            StatusCode::CONFLICT,
        )
        .await?["error"]["code"],
        "duplicate_id",
    );
    let observer_reply = body(
        observer_post("", json!({"re":root,"text":"Unlabeled observer reply"})),
        StatusCode::CREATED,
    )
    .await?;
    assert_eq!(observer_reply["message"]["by"]["actor"], "observer");

    if let Some(cli) = SystemEnv.var_os("BOARD_TEST_VERCEL_CLIENT") {
        let run = |args: &[&str]| {
            let mut command = tokio::process::Command::new("node");
            command
                .arg(&cli)
                .args(args)
                .args(["--url", &mount, "--json"])
                .env("BOARD_TOKEN", &auth.owner);
            async move {
                let output = command.output().await?;
                assert!(output.status.success(), "upstream vb exited with {}", output.status);
                Ok::<Value, anyhow::Error>(serde_json::from_slice(&output.stdout)?)
            }
        };
        let stock_root = run(&["post", "general/support", "Root from vb"]).await?;
        assert_eq!(stock_root["outcome"], "posted");
        let root_id = stock_root["message"]["id"].as_str().context("stock root id")?;
        let target = format!("#{root_id}");
        let stock_reply = run(&["reply", &target, "Reply from vb", "--after", &target]).await?;
        let reply_id = stock_reply["message"]["id"].as_str().context("stock reply id")?;
        let target = format!("#{reply_id}");
        let before = stock_reply["message"]["revision"]
            .as_u64()
            .context("stock revision")?
            .to_string();
        http.post(format!("{board_url}/threads/{root_id}/messages/{reply_id}/reactions"))
            .bearer_auth(&auth.owner)
            .json(&json!({"emoji":"eyes"}))
            .send()
            .await?
            .error_for_status()?;
        http.post(format!("{board_url}/threads/{root_id}/messages:write"))
            .bearer_auth(&auth.owner)
            .json(&json!({"labels":{"messageId":reply_id,"changes":[{"key":"state","value":"ready","any":{}}]}}))
            .send()
            .await?
            .error_for_status()?;
        let changed = run(&["read", &target]).await?;
        assert_eq!(changed["replies"][0]["revision"], stock_reply["message"]["revision"]);
        assert!(changed["replies"][0]["version"].as_u64() > stock_reply["message"]["version"].as_u64());
        let edited = run(&["edit", &target, "Edited by vb", "--if-revision", &before]).await?;
        assert_eq!(edited["outcome"], "edited");
        let thread = run(&["read", &target]).await?;
        assert_eq!(thread["replies"][0]["text"], "Edited by vb");
        let after = thread["replies"][0]["revision"]
            .as_u64()
            .context("stock edited revision")?
            .to_string();
        let deleted = run(&["delete", &target, "--if-revision", &after]).await?;
        assert_eq!(deleted["outcome"], "deleted");
    }

    server.abort();
    Ok(())
}
