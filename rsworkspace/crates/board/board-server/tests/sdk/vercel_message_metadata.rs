use super::*;
use anyhow::{Context, Result};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use trogon_std::env::{ReadEnv, SystemEnv};

async fn response(req: RequestBuilder, status: StatusCode) -> Result<Value> {
    let response = req.send().await?;
    let actual = response.status();
    let text = response.text().await?;
    assert_eq!(actual, status, "{text}");
    Ok(serde_json::from_str(&text)?)
}

#[tokio::test]
async fn vercel_message_metadata_uses_actor_scoped_receipts_and_atomic_labels() -> Result<()> {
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
    let mutate = format!("{endpoint}/v1alpha1/boards/{board}:mutate");
    response(
        http.post(&mutate)
            .bearer_auth(&auth.owner)
            .json(&json!({"createName":"Vercel metadata"})),
        StatusCode::OK,
    )
    .await?;
    let post = |route: &str, value: Value| {
        http.post(format!("{mount}{route}"))
            .bearer_auth(&auth.owner)
            .json(&value)
    };
    let read = |route: &str| http.get(format!("{mount}{route}")).bearer_auth(&auth.owner);
    let created = response(
        post("/messages", json!({"channel":"general/status","text":"Message with receipt","labels":{"phase":"ready"},"id":"client-id"})),
        StatusCode::CREATED,
    ).await?;
    let id = created["message"]["id"].as_str().context("message id")?;
    let message = format!("/messages/{id}");
    let receipt = "/posts/client-id";
    assert_eq!(response(read(receipt), StatusCode::OK).await?, created);
    assert_eq!(
        response(read("/posts/absent"), StatusCode::NOT_FOUND).await?["error"]["code"],
        "post_not_found"
    );
    for (grant, permissions) in [
        ("reader", json!(["PERMISSION_READ"])),
        (
            "reactor",
            json!(["PERMISSION_READ", "PERMISSION_REACT", "PERMISSION_LABEL"]),
        ),
    ] {
        response(
            http.post(&mutate).bearer_auth(&auth.owner).json(&json!({"grant":{
                "id":grant,"pattern":"*","grantee":{"person":"observer"},"permissions":permissions
            }})),
            StatusCode::OK,
        )
        .await?;
        assert_eq!(
            response(
                http.get(format!("{mount}{receipt}")).bearer_auth(&auth.observer),
                StatusCode::NOT_FOUND
            )
            .await?["error"]["code"],
            "post_not_found"
        );
        let status = if grant == "reader" {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::OK
        };
        response(
            http.post(format!("{mount}{message}/reactions"))
                .bearer_auth(&auth.observer)
                .json(&json!({"emoji":"eyes"})),
            status,
        )
        .await?;
    }

    let react = format!("{message}/reactions");
    assert_eq!(
        response(post(&react, json!({"emoji":"+1"})), StatusCode::OK).await?,
        json!({"ok":true})
    );
    let with_reaction = response(read(&message), StatusCode::OK).await?;
    assert_eq!(with_reaction["message"]["revision"], created["message"]["revision"]);
    assert!(with_reaction["message"]["version"].as_u64() > created["message"]["version"].as_u64());
    assert_eq!(with_reaction["message"]["reactions"]["eyes"], json!(["observer"]));
    assert_eq!(with_reaction["message"]["reactions"]["thumbs_up"], json!(["owner"]));
    response(post(&react, json!({"emoji":"thumbs_up"})), StatusCode::OK).await?;
    let unchanged = response(read(&message), StatusCode::OK).await?;
    assert_eq!(unchanged["message"]["version"], with_reaction["message"]["version"]);
    for emoji in ["constructor", ":eyes:", " EYES", "💯"] {
        assert_eq!(
            response(post(&react, json!({"emoji":emoji})), StatusCode::BAD_REQUEST).await?["error"]["code"],
            "invalid_request"
        );
    }

    let labels = format!("{message}/labels");
    let left = post(
        &labels,
        json!({"set":{"owner":"alpha","phase":"done"},"if":{"owner":null,"phase":"ready"}}),
    );
    let right = post(
        &labels,
        json!({"set":{"owner":"beta","phase":"done"},"if":{"owner":null,"phase":"ready"}}),
    );
    let (left, right) = tokio::join!(left.send(), right.send());
    let (left, right) = (left?, right?);
    let (accepted, refused) = if left.status() == StatusCode::OK {
        (left, right)
    } else {
        (right, left)
    };
    assert_eq!(accepted.status(), StatusCode::OK);
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert_eq!(refused.json::<Value>().await?["error"]["code"], "label_conflict");
    let claimed = response(read(receipt), StatusCode::OK).await?;
    assert_eq!(claimed["message"]["revision"], created["message"]["revision"]);
    assert!(claimed["message"]["version"].as_u64() > with_reaction["message"]["version"].as_u64());
    assert_eq!(claimed["message"]["labels"]["phase"], "done");
    assert!(matches!(
        claimed["message"]["labels"]["owner"].as_str(),
        Some("alpha" | "beta")
    ));
    assert_eq!(
        response(
            post(&labels, json!({"set":{"extra":"never"},"if":{"phase":"ready"}})),
            StatusCode::CONFLICT
        )
        .await?["error"]["code"],
        "label_conflict"
    );
    let view = response(read(&message), StatusCode::OK).await?;
    assert_eq!(view["message"]["version"], claimed["message"]["version"]);
    assert!(view["message"]["labels"]["extra"].is_null());
    response(
        post(
            &labels,
            json!({"set":{"owner":"will be removed"},"unset":["owner"],"if":{"phase":"done"}}),
        ),
        StatusCode::OK,
    )
    .await?;
    assert!(response(read(&message), StatusCode::OK).await?["message"]["labels"]["owner"].is_null());
    let long_guards: serde_json::Map<String, Value> = (0..17).map(|n| (format!("key{n}"), Value::Null)).collect();
    for invalid in [
        json!({"if":{"phase":"done"}}),
        json!({"set":null}),
        json!({"unset":["board.task"]}),
        json!({"set":{"constructor":"reserved"}}),
        json!({"set":{},"if":long_guards}),
    ] {
        assert_eq!(
            response(post(&labels, invalid), StatusCode::BAD_REQUEST).await?["error"]["code"],
            "invalid_request"
        );
    }

    if let Some(cli) = SystemEnv.var_os("BOARD_TEST_VERCEL_CLIENT") {
        let target = format!("#{id}");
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
        assert_eq!(
            run(&["react", &target, "👍", "--remove"]).await?["outcome"],
            "unreacted"
        );
        assert_eq!(
            run(&[
                "label",
                &target,
                "owner=vb",
                "--if-unset",
                "owner",
                "--if",
                "phase=done"
            ])
            .await?["outcome"],
            "labeled"
        );
        let from_cli = run(&["read", &target]).await?;
        assert!(from_cli["message"]["reactions"]["thumbs_up"].is_null());
        assert_eq!(from_cli["message"]["labels"]["owner"], "vb");
        assert_eq!(from_cli["message"]["revision"], created["message"]["revision"]);
    }

    response(post(&format!("{message}/delete"), json!({})), StatusCode::OK).await?;
    assert_eq!(
        response(read(receipt), StatusCode::OK).await?["message"]["deleted"],
        true
    );
    for (route, params) in [
        (&react, json!({"emoji":"eyes"})),
        (&labels, json!({"set":{"phase":"no"}})),
    ] {
        assert_eq!(
            response(post(route, params), StatusCode::BAD_REQUEST).await?["error"]["code"],
            "message_deleted"
        );
    }
    server.abort();
    Ok(())
}
