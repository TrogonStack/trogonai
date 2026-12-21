use super::*;
use board_domain::board::{BoardAction, ChannelPattern, Grant, Grantee};
use board_domain::thread::{ActorProfile, Content, ThreadAction};

#[tokio::test]
async fn vercel_writes_settle_visible_mentions_and_leave_code_untouched() -> anyhow::Result<()> {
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
    let board = format!("brd-{}", Ulid::generate().to_string().to_ascii_lowercase());
    let router = gateway.router_with_vercel_reads(&board, mount.parse()?, "test-audience")?;
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let native = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    native
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Mention fixture".into())),
            ..Default::default()
        })
        .await?;

    let http = reqwest::Client::new();
    let messages = format!("{mount}/messages");
    let post = async |body: serde_json::Value, token: &str| -> anyhow::Result<serde_json::Value> {
        Ok(http
            .post(&messages)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    let root = post(
        serde_json::json!({"channel":"dev/mentions","text":"Owner is known"}),
        &auth.owner,
    )
    .await?;
    let root = root["message"]["id"].as_str().unwrap();
    let said = "Ask @OWNER: and @nobody; @owner. Keep \x60@owner\x60, someone@owner, @owner:remote, and @[owner].\n\x60\x60\x60text\n@owner\n\x60\x60\x60\n~~~text\n@owner\n~~~";
    let expected = "Ask @[owner]: and @nobody; @[owner]. Keep \x60@owner\x60, someone@owner, @owner:remote, and @[owner].\n\x60\x60\x60text\n@owner\n\x60\x60\x60\n~~~text\n@owner\n~~~";
    let reply = post(serde_json::json!({"re":root,"text":said}), &auth.owner).await?;
    assert_eq!(reply["message"]["text"], expected);
    assert_eq!(reply["mentions"].as_array().unwrap().len(), 2);
    assert_eq!(reply["mentions"][0]["written"], "@OWNER");
    assert_eq!(
        reply["mentions"][0]["actor"],
        serde_json::json!({"id": "owner", "handle": "owner", "name": "owner"})
    );
    assert_eq!(reply["mentions"][0]["candidates"], serde_json::json!([]));
    assert_eq!(
        reply["mentions"][1],
        serde_json::json!({"written": "@nobody", "actor": null, "candidates": []})
    );
    let reply_id = reply["message"]["id"].as_str().unwrap();

    let edited: serde_json::Value = http
        .post(format!("{messages}/{reply_id}/edit"))
        .bearer_auth(&auth.owner)
        .json(&serde_json::json!({"text":"Edited @owner."}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(edited["ok"], true);
    assert_eq!(edited["mentions"][0]["actor"]["id"], "owner");
    let view: serde_json::Value = http
        .get(format!("{messages}/{reply_id}"))
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(view["replies"][0]["text"], "Edited @[owner].");
    let persisted = gateway.store.thread_state(&board, root).await?;
    assert!(persisted.message(reply_id).unwrap().mentions.contains("owner"));
    let found: serde_json::Value = http
        .get(format!("{mount}/threads?channel=dev%2Fmentions&mentions=me"))
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(found["threads"][0]["message"]["id"], root);

    let stock_target = format!("#{root}");
    if let Some(client) =
        vercel_reads_tests::stock_cli(&mount, &auth.owner, &["reply", &stock_target, "Stock client @owner"]).await?
    {
        assert_eq!(client["message"]["text"], "Stock client @[owner]");
    }
    let limit = format!("{} @owner", "a".repeat(9_993));
    let near_limit = post(serde_json::json!({"channel":"dev/mentions","text":limit}), &auth.owner).await?;
    assert!(near_limit["message"]["text"] == limit);
    assert!(near_limit["mentions"][0]["actor"].is_null());
    assert_eq!(near_limit["mentions"][0]["candidates"][0]["id"], "owner");

    let owner = auth.caller(&gateway.store, &board, &auth.owner, None).await?;
    let mut reviewer = owner.clone();
    reviewer.profile = Some("reviewer".into());
    reviewer.profile_details = Some(ActorProfile {
        workflow_repository: None,
        workflow_repository_id: None,
        name: "Reviewer".into(),
        avatar: None,
    });
    let profile_thread = format!("thr-{}", Ulid::generate().to_string().to_ascii_lowercase());
    gateway
        .store
        .write_message(
            &board,
            &reviewer,
            &profile_thread,
            None,
            ThreadAction::Post {
                channel: "dev/mentions".into(),
                content: Content {
                    markdown: "Known profile".into(),
                    ..Default::default()
                },
                labels: Default::default(),
            },
        )
        .await?;
    let profiles = post(
        serde_json::json!({
            "channel":"dev/mentions", "text":"Ask @owner/reviewer, or @reviewer"
        }),
        &auth.owner,
    )
    .await?;
    assert_eq!(profiles["message"]["text"], "Ask @[owner+reviewer], or @reviewer");
    assert_eq!(profiles["mentions"][0]["actor"]["name"], "Reviewer");
    assert_eq!(profiles["mentions"][1]["candidates"][0]["id"], "owner+reviewer");
    assert!(profiles["mentions"][1]["actor"].is_null());

    for (profile, display) in [("reviewer", "REVIEWER"), ("hidden", "Hidden")] {
        let mut outside_scope = owner.clone();
        outside_scope.profile = Some(profile.into());
        outside_scope.profile_details = Some(ActorProfile {
            workflow_repository: None,
            workflow_repository_id: None,
            name: display.into(),
            avatar: None,
        });
        let thread = format!("thr-{}", Ulid::generate().to_string().to_ascii_lowercase());
        gateway
            .store
            .write_message(
                &board,
                &outside_scope,
                &thread,
                None,
                ThreadAction::Post {
                    channel: "dev/other".into(),
                    content: Content {
                        markdown: "Outside the request scope".into(),
                        ..Default::default()
                    },
                    labels: Default::default(),
                },
            )
            .await?;
    }
    let scope = "dev/mentions=read,post";
    let text = "Ask @owner/reviewer and @owner/hidden";
    let normalized = "Ask @[owner+reviewer] and @owner/hidden";
    let verify_scoped = |value: &serde_json::Value| {
        assert_eq!(value["mentions"][0]["actor"]["name"], "Reviewer");
        assert_eq!(
            value["mentions"][1],
            serde_json::json!({
                "written":"@owner/hidden","actor":null,"candidates":[]
            })
        );
    };
    for target in [
        serde_json::json!({"channel":"dev/mentions", "text":text}),
        serde_json::json!({"re":root, "text":text}),
    ] {
        let value: serde_json::Value = http
            .post(&messages)
            .bearer_auth(&auth.owner)
            .header("x-board-can", scope)
            .json(&target)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(value["message"]["text"], normalized);
        verify_scoped(&value);
    }
    let value: serde_json::Value = http
        .post(format!("{messages}/{reply_id}/edit"))
        .bearer_auth(&auth.owner)
        .header("x-board-can", scope)
        .json(&serde_json::json!({"text":text}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    verify_scoped(&value);
    let persisted = gateway.store.thread_state(&board, root).await?;
    assert_eq!(
        persisted
            .message(reply_id)
            .unwrap()
            .content
            .as_option()
            .unwrap()
            .markdown,
        normalized
    );

    let observer = auth.caller(&gateway.store, &board, &auth.observer, None).await?;
    gateway
        .store
        .mutate_board(
            &board,
            &owner,
            BoardAction::Grant(Grant {
                id: "observer-only".into(),
                pattern: ChannelPattern::Exact("dev/private".parse()?),
                grantee: Grantee::Individual(observer.access.principal),
                permissions: BTreeSet::from([Permission::Read, Permission::Post]),
            }),
        )
        .await?;
    post(
        serde_json::json!({"channel":"dev/private","text":"Visible to observer"}),
        &auth.observer,
    )
    .await?;
    let outsider = post(
        serde_json::json!({"channel":"dev/mentions","text":"Ask @observer"}),
        &auth.owner,
    )
    .await?;
    assert_eq!(outsider["message"]["text"], "Ask @observer");
    assert_eq!(outsider["mentions"][0]["candidates"], serde_json::json!([]));
    assert!(outsider["mentions"][0]["actor"].is_null());

    let id = "fixture-retry";
    let original = post(
        serde_json::json!({"channel":"dev/mentions","id":id,"text":"First payload"}),
        &auth.owner,
    )
    .await?;
    let retry = post(
        serde_json::json!({"channel":"dev/mentions","id":id,"text":"Retried @owner"}),
        &auth.owner,
    )
    .await?;
    assert_eq!(retry["message"]["id"], original["message"]["id"]);
    assert_eq!(retry["message"]["text"], "First payload");
    assert!(retry["mentions"][0]["actor"].is_null());
    assert_eq!(retry["mentions"][0]["candidates"][0]["id"], "owner");
    server.abort();
    Ok(())
}
