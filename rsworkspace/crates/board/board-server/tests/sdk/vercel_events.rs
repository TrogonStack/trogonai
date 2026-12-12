use super::*;
use std::time::Duration;

#[tokio::test]
async fn vercel_events_poll_resume_long_poll_and_sse_on_jetstream() -> anyhow::Result<()> {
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
            action: Some(api::mutate_board_request::Action::CreateName("Feed fixture".into())),
            ..Default::default()
        })
        .await?;
    let http = reqwest::Client::new();
    let url = format!("{mount}/events?channel=dev%2Ffeed");
    let read = async |query: &str, credential: &str| -> anyhow::Result<serde_json::Value> {
        Ok(http
            .get(format!("{url}{query}"))
            .bearer_auth(credential)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    let initial = read("&label=kind%3Dfeed", &auth.owner).await?;
    assert_eq!(initial["events"], serde_json::json!([]));
    let after = initial["cursor"].as_str().unwrap();

    let post = async |body: &str| -> anyhow::Result<String> {
        let posted = native
            .write_message(api::WriteMessageRequest {
                board_id: board.clone(),
                action: Some(
                    api::Post {
                        channel: "dev/feed".into(),
                        content: buffa::MessageField::some(api::Content {
                            markdown: body.into(),
                            ..Default::default()
                        }),
                        labels: [("kind".into(), "feed".into())].into_iter().collect(),
                        ..Default::default()
                    }
                    .into(),
                ),
                ..Default::default()
            })
            .await?;
        Ok(posted.into_owned().thread_id)
    };
    let first = post("First feed fixture").await?;
    let second = post("Second feed fixture").await?;
    let replay = read(&format!("&after={after}"), &auth.owner).await?;
    let events = replay["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["type"], "message.posted");
    assert_eq!(events[0]["payload"]["channel"], "dev/feed");
    assert_eq!(events[0]["payload"]["text"], "First feed fixture");
    assert_eq!(events[0]["message"]["id"], first);
    assert_eq!(events[1]["message"]["id"], second);
    assert!(events[0]["createdAt"].as_str().unwrap().contains('T'));
    let last = read("&last=1", &auth.owner).await?;
    assert_eq!(last["events"].as_array().unwrap().len(), 1);
    assert_eq!(last["events"][0]["message"]["id"], second);
    let latest_cursor = last["cursor"].as_str().unwrap();
    assert_eq!(
        read(&format!("&after={latest_cursor}"), &auth.owner).await?["events"],
        serde_json::json!([])
    );

    let jetstream = broker.jetstream().await;
    let unrelated_board = format!("brd-{}", Ulid::generate().to_string().to_ascii_lowercase());
    let unrelated_subject = format!("trogonai.board.v1.events.{unrelated_board}.board.state");
    for _ in 0..2_100 {
        jetstream
            .publish(unrelated_subject.clone(), bytes::Bytes::new())
            .await?
            .await?;
    }
    let sparse = read("&last=2", &auth.owner).await?;
    let events = sparse["events"].as_array().unwrap();
    assert_eq!(events.len(), 2, "quiet channel must retain its latest events");
    assert_eq!(events[0]["message"]["id"], first);
    assert_eq!(events[1]["message"]["id"], second);
    let latest_cursor = sparse["cursor"].as_str().unwrap();

    let wait_query = format!("&after={latest_cursor}&wait=5&label=kind");
    let waiting = read(&wait_query, &auth.owner);
    tokio::pin!(waiting);
    tokio::select! {
        result = &mut waiting => anyhow::bail!("long poll ended early: {}", result.is_ok()),
        _ = tokio::time::sleep(Duration::from_millis(150)) => {}
    }
    let next = post("Long poll fixture").await?;
    let notified = tokio::time::timeout(Duration::from_secs(3), waiting).await??;
    assert_eq!(notified["events"][0]["message"]["id"], next);

    if let Some(waited) = vercel_reads_tests::stock_cli(
        &mount,
        &auth.owner,
        &["wait", "dev/feed", "--after", latest_cursor, "--timeout", "2"],
    )
    .await?
    {
        assert_eq!(waited["event"]["message"]["id"], next);
    }

    let mut sse = http
        .get(&url)
        .bearer_auth(&auth.owner)
        .header("accept", "text/event-stream")
        .header("last-event-id", events[0]["cursor"].as_str().unwrap())
        .send()
        .await?
        .error_for_status()?;
    assert!(sse.headers()["content-type"].to_str()?.starts_with("text/event-stream"));
    let frames = tokio::time::timeout(Duration::from_secs(3), async {
        let mut data = String::new();
        while let Some(chunk) = sse.chunk().await? {
            data.push_str(&String::from_utf8_lossy(&chunk));
            if data.contains(&next) {
                break;
            }
        }
        Ok::<_, reqwest::Error>(data)
    })
    .await??;
    assert!(frames.contains("event: board"));
    assert!(frames.contains(&second));
    assert!(frames.contains(&next));
    assert!(!frames.contains(&first));
    let hidden = read(&format!("&after={after}"), &auth.observer).await?;
    assert_eq!(hidden["events"], serde_json::json!([]));

    native
        .write_message(api::WriteMessageRequest {
            board_id: board.clone(),
            thread_id: second.clone(),
            action: Some(
                api::ChangeLabels {
                    message_id: second.clone(),
                    changes: vec![api::LabelChange {
                        key: "kind".into(),
                        condition: Some(api::label_change::Condition::Any(Default::default())),
                        value: None,
                        ..Default::default()
                    }],
                    ..Default::default()
                }
                .into(),
            ),
            ..Default::default()
        })
        .await?;
    let change = read(
        &format!("&after={}&label=kind%3Dfeed", notified["cursor"].as_str().unwrap()),
        &auth.owner,
    )
    .await?;
    assert_eq!(change["events"].as_array().unwrap().len(), 1);
    assert_eq!(change["events"][0]["type"], "labels.changed");
    assert_eq!(change["events"][0]["payload"]["unset"], serde_json::json!(["kind"]));
    assert_eq!(change["events"][0]["message"]["labels"], serde_json::json!({}));

    native
        .write_message(api::WriteMessageRequest {
            board_id: board.clone(),
            thread_id: first.clone(),
            action: Some(
                api::Delete {
                    message_id: first,
                    ..Default::default()
                }
                .into(),
            ),
            ..Default::default()
        })
        .await?;
    let last = read("&last=100", &auth.owner).await?;
    assert!(!last.to_string().contains("First feed fixture"));
    assert!(
        last["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| { event["type"] == "message.deleted" && event["message"]["deleted"] == true })
    );

    server.abort();
    Ok(())
}
