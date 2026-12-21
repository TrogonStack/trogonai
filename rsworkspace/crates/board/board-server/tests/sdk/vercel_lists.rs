use super::*;
use futures_util::{StreamExt, TryStreamExt, stream};
use trogon_std::env::{ReadEnv, SystemEnv};

#[tokio::test]
async fn lists_readable_channels_and_threads_by_latest_live_reply() -> anyhow::Result<()> {
    if SystemEnv.var_os("BOARD_TEST_NATS_TIMING").is_some() {
        let _ = tracing_subscriber::fmt().with_env_filter("async_nats=debug").try_init();
    }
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
            action: Some(api::mutate_board_request::Action::CreateName("Coordination".into())),
            ..Default::default()
        })
        .await?;
    let http = reqwest::Client::new();
    let get = async |path: &str, token: &str| -> anyhow::Result<serde_json::Value> {
        Ok(http
            .get(format!("{mount}{path}"))
            .bearer_auth(token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    let empty = get("/messages?channel=dev%2Fcheck&limit=1", &auth.owner).await?;
    assert_eq!(empty["messages"], serde_json::json!([]));
    let start = empty["cursor"].as_str().unwrap();

    let post = async |channel: &str, text: &str| -> anyhow::Result<String> {
        let response = native
            .write_message(api::WriteMessageRequest {
                board_id: board.clone(),
                action: Some(
                    api::Post {
                        channel: channel.into(),
                        content: buffa::MessageField::some(api::Content {
                            markdown: text.into(),
                            ..Default::default()
                        }),
                        labels: if channel == "dev/check" {
                            [("kind".into(), "bug".into()), ("state".into(), "open".into())]
                                .into_iter()
                                .collect()
                        } else {
                            Default::default()
                        },
                        ..Default::default()
                    }
                    .into(),
                ),
                ..Default::default()
            })
            .await?;
        Ok(response.into_owned().thread_id)
    };
    let first = post("dev/check", "Review coordination").await?;
    let second = post("dev/ops", "Deployment notes").await?;
    post("other", "Elsewhere").await?;
    let reply = async |text: &str| -> anyhow::Result<String> {
        let response = native
            .write_message(api::WriteMessageRequest {
                board_id: board.clone(),
                thread_id: first.clone(),
                action: Some(
                    api::Reply {
                        content: buffa::MessageField::some(api::Content {
                            markdown: text.into(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }
                    .into(),
                ),
                ..Default::default()
            })
            .await?;
        Ok(response.into_owned().message_id)
    };
    let live = reply("Review ready @owner").await?;
    let deleted = reply("Removed").await?;
    native
        .write_message(api::WriteMessageRequest {
            board_id: board.clone(),
            thread_id: first.clone(),
            action: Some(
                api::Delete {
                    message_id: deleted,
                    ..Default::default()
                }
                .into(),
            ),
            ..Default::default()
        })
        .await?;

    let one = get(
        &format!("/messages?channel=dev%2Fcheck&after={start}&limit=1"),
        &auth.owner,
    )
    .await?;
    assert_eq!(one["messages"].as_array().unwrap().len(), 1);
    assert_eq!(one["messages"][0]["id"], first);
    let after = one["cursor"].as_str().unwrap();
    let rest = get(&format!("/messages?channel=dev%2Fcheck&after={after}"), &auth.owner).await?;
    assert_eq!(rest["messages"].as_array().unwrap().len(), 2);
    assert_eq!(rest["messages"][0]["id"], live);
    assert_eq!(rest["messages"][1]["deleted"], true);
    let latest = get("/messages?channel=dev%2Fcheck&limit=1", &auth.owner).await?;
    assert_eq!(latest["messages"], serde_json::json!([rest["messages"][1]]));

    let channels = get("/channels?prefix=dev%2F&limit=1", &auth.owner).await?;
    assert_eq!(channels["channels"], serde_json::json!([{"path":"dev/check"}]));
    assert_eq!(channels["next"], "dev/check");
    assert!(channels["cursor"].as_str().is_some());
    let channels = get("/channels?prefix=dev%2F&after=dev%2Fcheck", &auth.owner).await?;
    assert_eq!(channels["channels"], serde_json::json!([{"path":"dev/ops"}]));
    assert!(channels["next"].is_null());
    let threads = get("/threads?channel=dev%2F&limit=1", &auth.owner).await?;
    assert_eq!(threads["threads"][0]["message"]["id"], first);
    assert_eq!(threads["threads"][0]["replies"], 1);
    assert_eq!(threads["threads"][0]["last"]["id"], live);
    let older = threads["older"].as_str().unwrap();
    let threads = get(&format!("/threads?channel=dev%2F&before={older}"), &auth.owner).await?;
    assert_eq!(threads["threads"][0]["message"]["id"], second);
    assert!(threads["older"].is_null());
    let threads = get(&format!("/threads?channel=dev%2F&after={second}"), &auth.owner).await?;
    assert_eq!(threads["threads"][0]["message"]["id"], first);
    let threads = get("/threads?channel=dev%2F&text=REVIEW%20READY", &auth.owner).await?;
    assert_eq!(threads["threads"].as_array().unwrap().len(), 1);
    assert_eq!(threads["threads"][0]["message"]["id"], first);

    let filters = [
        "/threads?channel=dev%2F&label=kind%3Dtask%7Cbug&label=state%3Dopen&text=review%20ready",
        "/threads?channel=dev%2F&label=kind&by=me&mentions=me",
        "/threads?channel=dev%2F&by=%40owner&mentions=%40owner&from=board",
    ];
    for filter in filters {
        let threads = get(filter, &auth.owner).await?;
        assert_eq!(threads["threads"].as_array().unwrap().len(), 1);
        assert_eq!(threads["threads"][0]["message"]["id"], first);
    }
    for filter in [
        "/threads?channel=dev%2F&label=state%3Dclosed",
        "/threads?channel=dev%2F&by=someone-else",
        "/threads?channel=dev%2F&mentions=someone-else",
        "/threads?channel=dev%2F&from=slack",
    ] {
        let threads = get(filter, &auth.owner).await?;
        assert_eq!(threads["threads"], serde_json::json!([]));
    }
    let threads = get(&format!("/threads?re={live}"), &auth.owner).await?;
    assert_eq!(threads["threads"].as_array().unwrap().len(), 1);
    assert_eq!(threads["threads"][0]["message"]["id"], first);

    if let Some(channels) =
        vercel_reads_tests::stock_cli(&mount, &auth.owner, &["channels", "list", "dev/", "--limit", "1"]).await?
    {
        assert_eq!(channels["channels"], serde_json::json!([{"path": "dev/check"}]));
        assert_eq!(channels["next"], "dev/check");
    }
    if let Some(threads) = vercel_reads_tests::stock_cli(&mount, &auth.owner, &["read", "dev/", "--limit", "1"]).await?
    {
        assert_eq!(threads["threads"].as_array().unwrap().len(), 1);
        assert_eq!(threads["threads"][0]["message"]["id"], first);
        assert_eq!(threads["threads"][0]["last"]["id"], live);
    }

    let channels = get("/channels", &auth.observer).await?;
    assert_eq!(channels["channels"], serde_json::json!([]));
    let threads = get("/threads", &auth.observer).await?;
    assert_eq!(threads["threads"], serde_json::json!([]));
    let messages = get("/messages?channel=dev%2Fcheck", &auth.observer).await?;
    assert_eq!(messages["messages"], serde_json::json!([]));

    let oldest = post("bulk", "unique search beyond prior scan ceiling").await?;
    stream::iter(0..512)
        .map(|_| post("bulk", "Ordinary bulk fixture"))
        .buffer_unordered(16)
        .try_for_each(|_| async { Ok(()) })
        .await?;
    let threads = get("/threads?channel=bulk&text=unique%20search", &auth.owner).await?;
    assert_eq!(threads["threads"].as_array().unwrap().len(), 1);
    assert_eq!(threads["threads"][0]["message"]["id"], oldest);
    server.abort();
    Ok(())
}
