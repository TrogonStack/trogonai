use super::vercel_schemas_tests::Fixture;
use axum::{Json, Router, extract::State, routing::post};
use board_domain::thread::ConnectorDeliveryStateExt;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn board_reply_delivers_once_to_the_linked_mock_slack_thread() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let http = Client::new();
    let owner = &fixture.auth.owner;
    let machine = fixture.auth.machine_credential();
    let channel = "support/slack";
    let key = "slack-fixture";
    let slack_channel = format!("{key}:C012345");
    let target = format!("{slack_channel}:1730000000.000001");
    let origin = fixture.mount.strip_suffix("/compat/vercel").unwrap();
    let base = format!("{origin}/v1alpha1/boards/{}", fixture.board);
    let configure = async |body: Value| {
        http.post(format!("{base}:mutate"))
            .bearer_auth(owner)
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        anyhow::Ok(())
    };
    configure(json!({"createChannel":channel})).await?;
    for (id, actor, permissions) in [
        (
            "test-slack-manager",
            json!({"person":"owner"}),
            vec!["PERMISSION_READ", "PERMISSION_POST", "PERMISSION_MANAGE"],
        ),
        (
            "test-slack-workload",
            json!({"workload":"machine"}),
            vec!["PERMISSION_READ", "PERMISSION_POST"],
        ),
    ] {
        configure(json!({"grant":{"id":id,"grantee":actor,"pattern":channel,"permissions":permissions}})).await?;
    }
    configure(json!({"setConnectorSync":{"channel":channel,"workloadId":"machine","key":key,"enabled":true}})).await?;

    let post_json = async |path: &str, token: &str, body: Value| -> anyhow::Result<Value> {
        let response = http
            .post(format!("{}{}", fixture.mount, path))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await?;
        let status = response.status();
        let value: Value = response.json().await?;
        if !status.is_success() {
            anyhow::bail!("{status}: {value}");
        }
        Ok(value)
    };
    let registration = post_json(
        "/watchers",
        &machine,
        json!({"watch":{},"sync":[{"key":key,"platform":"slack"}]}),
    )
    .await?;
    assert_eq!(registration["sync"], json!([{"key":key,"platform":"slack"}]));
    let imported = post_json("/sync/imports", &machine, json!({
        "op":"post","channel":channel,"from":key,"text":"Slack opens the thread","id":"round-trip-root",
        "author":{"id":format!("{key}:user:U012345"),"name":"Slack User","handle":"slack-user","avatar":null,"isBot":false},
        "source":{"key":key,"channel":slack_channel,"thread":target},
        "origin":{"channel":slack_channel,"thread":target,"message":"1730000000.000001","subthread":null,"context":null}
    })).await?;
    let root = imported["message"].as_str().unwrap();

    let post_reply = async |text: &str, local_only: bool| {
        post_json("/messages", owner, json!({"re":root,"text":text,"noSync":local_only})).await
    };
    let private = post_reply("Board only", true).await?;
    let reply: Value = http
        .post(format!("{base}/threads/{root}/messages:write"))
        .bearer_auth(owner)
        .json(&json!({"reply":{"content":{"markdown":"Board replies to Slack"}}}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = reply["messageId"].as_str().expect("native reply receipt");
    assert_eq!(private["message"]["noSync"], true);
    post_json("/sync/imports", &machine, json!({
        "op":"post","re":root,"channel":channel,"from":key,"text":"Already in Slack","id":"round-trip-slack-reply",
        "author":{"id":format!("{key}:user:U012345"),"name":"Slack User","handle":"slack-user","avatar":null,"isBot":false},
        "source":{"key":key,"channel":slack_channel,"thread":target},
        "origin":{"channel":slack_channel,"thread":target,"message":"1730000000.000002","subthread":null,"context":null}
    })).await?;

    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let mock = Router::new()
        .route(
            "/api/chat.postMessage",
            post(
                |State(requests): State<Arc<Mutex<Vec<Value>>>>, Json(payload): Json<Value>| async move {
                    requests.lock().unwrap().push(payload);
                    Json(json!({"ok":true,"ts":"1730000001.000001"}))
                },
            ),
        )
        .with_state(requests.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let slack = format!("http://{}/api/chat.postMessage", listener.local_addr()?);
    let mock_server = tokio::spawn(async move { axum::serve(listener, mock).await });
    let result = async {
        let get = async |path: &str| -> anyhow::Result<Value> {
            Ok(http
                .get(format!("{}{}", fixture.mount, path))
                .bearer_auth(&machine)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?)
        };
        let mut ordinary = None;
        let mut suppressed = 0;
        for _ in 0..3 {
            let matched = get("/watchers/matches?wait=2").await?;
            let matches = matched["matches"].as_array().unwrap();
            assert_eq!(matches.len(), 1, "only one change per thread is leased at a time");
            let item = &matches[0];
            if item["event"]["message"]["id"] == id {
                ordinary = Some(item.clone());
                break;
            }
            assert!(
                item["event"]["payload"]["noSync"] == true || item["event"]["payload"]["from"] == key,
                "delivery suppression needs preserved noSync or source metadata"
            );
            post_json(
                &format!("/watchers/matches/{}/ack", item["id"].as_str().unwrap()),
                &machine,
                json!({"lease":item["lease"]}),
            )
            .await?;
            suppressed += 1;
        }
        let item =
            ordinary.expect("ordinary Board reply must be leased after earlier local-only changes are acknowledged");
        assert_eq!(item["watcher"], "@sync");
        assert_eq!(item["event"]["payload"]["noSync"], false);
        assert_eq!(item["event"]["payload"]["thread"], root);
        assert_eq!(item["event"]["message"]["re"], root);
        assert_eq!(
            suppressed, 2,
            "the connector echo and local-only change precede the outbound reply"
        );
        let linked = get(&format!("/sync/threads/{root}")).await?;
        assert_eq!(linked["root"], root);
        assert_eq!(linked["targets"], json!([target]));
        assert_eq!(linked["external"][&target], target);

        for _ in 0..2 {
            let copies = get(&format!("/sync/copies?message={id}")).await?;
            if copies["copies"][id][&target].is_object() {
                continue;
            }
            let delivered: Value = http
                .post(&slack)
                .json(&json!({
                    "channel":"C012345","thread_ts":"1730000000.000001","text":item["event"]["message"]["text"]
                }))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let body = json!({
                "kind":"message","message":id,"target":target,
                "external":{"thread":target,"message":delivered["ts"]}
            });
            let (first, second) = tokio::try_join!(
                post_json("/sync/receipts", &machine, body.clone()),
                post_json("/sync/receipts", &machine, body),
            )?;
            assert_eq!(first["ok"], true);
            assert_eq!(second["ok"], true);
        }
        assert_eq!(
            *requests.lock().unwrap(),
            vec![json!({
                "channel":"C012345","thread_ts":"1730000000.000001","text":"Board replies to Slack"
            })]
        );
        let copies = get(&format!("/sync/copies?message={id}")).await?;
        assert_eq!(copies["copies"][id][&target]["message"], "1730000001.000001");
        let state = fixture.store.thread_state(&fixture.board, root).await?;
        let recorded = state
            .connector_delivery()
            .delivered_copy(id, &target)
            .expect("the Slack copy receipt is recorded in the thread decider");
        assert_eq!(recorded.message(), "1730000001.000001");
        let ack = format!("/watchers/matches/{}/ack", item["id"].as_str().unwrap());
        post_json(&ack, &machine, json!({"lease":item["lease"]})).await?;
        let echoed = get("/watchers/matches?wait=0").await?;
        let echo = &echoed["matches"].as_array().unwrap()[0];
        assert_eq!(
            echo["event"]["payload"]["from"], key,
            "the imported change is queued with its source for echo suppression"
        );
        post_json(
            &format!("/watchers/matches/{}/ack", echo["id"].as_str().unwrap()),
            &machine,
            json!({"lease":echo["lease"]}),
        )
        .await?;
        let send_receipt = async |message: &str, destination: &str, ts: &str| {
            http.post(format!("{}/sync/receipts", fixture.mount))
                .bearer_auth(&machine)
                .json(&json!({"kind":"message","message":message,"target":destination,
                    "external":{"thread":destination,"message":ts}}))
                .send()
                .await
        };
        assert_eq!(
            send_receipt(id, &target, "1730000001.000002").await?.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            send_receipt(id, "slack-fixture:C09999:1730000000.000001", "1730000001.000001")
                .await?
                .status(),
            StatusCode::BAD_REQUEST
        );
        post_reply("Queued before opt-out", false).await?;
        configure(json!({"setConnectorSync":{"channel":channel,"workloadId":"machine","key":key,"enabled":false}}))
            .await?;
        assert_eq!(get("/watchers/matches").await?["matches"], json!([]));
        assert_eq!(
            http.get(format!("{}/sync/threads/{root}", fixture.mount))
                .bearer_auth(&machine)
                .send()
                .await?
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            send_receipt(id, &target, "1730000001.000001").await?.status(),
            StatusCode::FORBIDDEN
        );
        anyhow::Ok(())
    }
    .await;
    mock_server.abort();
    result
}
