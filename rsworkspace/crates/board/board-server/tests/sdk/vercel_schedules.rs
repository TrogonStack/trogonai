use super::*;
use board_domain::schedule::ScheduleStatus;
use board_runtime::schedules::Schedules;
use serde_json::{Value, json};

#[tokio::test]
async fn vercel_schedules_replay_ownership_and_deliver_native_timers() -> anyhow::Result<()> {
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
    let native = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    native
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Schedule fixture".into())),
            ..Default::default()
        })
        .await?;
    let http = reqwest::Client::new();
    let get = async |path: &str, token: &str| -> anyhow::Result<Value> {
        Ok(http
            .get(format!("{mount}{path}"))
            .bearer_auth(token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    let post = async |path: &str, body: Value| -> anyhow::Result<Value> {
        Ok(http
            .post(format!("{mount}{path}"))
            .bearer_auth(&auth.owner)
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    let root = post("/messages", json!({"channel":"dev/schedules","text":"Root thread"})).await?;
    let root = root["message"]["id"].as_str().unwrap();
    let scheduled = post(
        "/schedules",
        json!({"re":root,"text":"Board-only wake","noSync":true,"in":"0s"}),
    )
    .await?;
    let schedule = &scheduled["schedule"];
    let id = schedule["id"].as_str().unwrap();
    assert!(id.starts_with("sch_"));
    assert_eq!(schedule["author"]["handle"], "owner");
    assert_eq!(schedule["by"]["actor"], "owner");
    assert_eq!(schedule["state"], "pending");
    assert_eq!(schedule["re"], root);
    assert_eq!(schedule["noSync"], true);
    assert!(schedule["createdAt"].as_str().unwrap().contains('T'));
    assert_eq!(
        get(&format!("/schedules?re={root}"), &auth.owner).await?["schedules"],
        json!([schedule])
    );
    assert_eq!(
        get(&format!("/messages/{root}"), &auth.owner).await?["schedules"],
        json!([schedule])
    );
    assert_eq!(
        get("/schedules?all=true", &auth.observer).await?["schedules"],
        json!([])
    );

    let canceled = post("/schedules", json!({"re":root,"text":"Canceled wake","in":"0s"})).await?;
    let canceled_id = canceled["schedule"]["id"].as_str().unwrap();
    let cancel_path = format!("/schedules/{canceled_id}/cancel");
    let wrong_prefix = canceled_id.replacen("sch_", "sch-", 1);
    let rejected = http
        .post(format!("{mount}/schedules/{wrong_prefix}/cancel"))
        .bearer_auth(&auth.owner)
        .json(&json!({}))
        .send()
        .await?;
    assert_eq!(rejected.status(), 404);
    let list_scoped = async |scope: &str| -> anyhow::Result<Value> {
        Ok(http
            .get(format!("{mount}/schedules"))
            .bearer_auth(&auth.owner)
            .header("x-board-can", scope)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    assert_eq!(list_scoped("dev/other=read").await?["schedules"], json!([]));
    assert_eq!(
        list_scoped("dev/schedules=read").await?["schedules"],
        json!([schedule, canceled["schedule"]])
    );
    let cancel_scoped = async |scope: &str| {
        http.post(format!("{mount}{cancel_path}"))
            .bearer_auth(&auth.owner)
            .header("x-board-can", scope)
            .json(&json!({}))
            .send()
            .await
    };
    assert_eq!(cancel_scoped("dev/other=manage").await?.status(), 404);
    assert_eq!(cancel_scoped("dev/schedules=read").await?.status(), 403);
    let result: Value = cancel_scoped("dev/schedules=read,post")
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(result["canceled"], true);
    assert_eq!(result["schedule"]["canceled"]["by"]["actor"], "owner");
    assert_eq!(post(&cancel_path, json!({})).await?["canceled"], false);

    let native_schedules = Schedules::open(&gateway.store).await?;
    let due = native_schedules.due().await?;
    assert_eq!(due, vec![(board.clone(), id.to_owned())]);
    let owner = auth.caller(&gateway.store, &board, &auth.owner, None).await?;
    native_schedules
        .step(&board, id, async |stored| {
            assert_eq!(*stored, owner.owner());
            Ok(Some(owner.clone()))
        })
        .await?;
    let landed = get(&format!("/messages/{root}"), &auth.owner).await?;
    assert_eq!(landed["schedules"], json!([]));
    assert_eq!(landed["replies"].as_array().unwrap().len(), 1);
    assert_eq!(landed["replies"][0]["text"], "Board-only wake");
    assert_eq!(landed["replies"][0]["noSync"], true);
    assert_eq!(landed["replies"][0]["schedule"], json!({"id":id,"n":0}));
    let all = get(&format!("/schedules?re={root}&all=1"), &auth.owner).await?;
    assert_eq!(all["schedules"][0]["state"], "done");
    assert_eq!(all["schedules"][0]["sent"], 1);
    assert_eq!(all["schedules"][0]["last"], landed["replies"][0]["id"]);
    assert_eq!(all["schedules"][1]["state"], "canceled");

    for rejected in [
        json!({"re":root,"text":"Too frequent","every":"1s"}),
        json!({"re":root,"text":"Contradictory","in":"1m","at":"2030-01-01T00:00:00Z"}),
        json!({"re":root,"text":"No repeat","in":"1m","times":2}),
        json!({"channel":"dev/schedules","text":"Past","at":"2001-01-01T00:00:00Z"}),
    ] {
        let response = http
            .post(format!("{mount}/schedules"))
            .bearer_auth(&auth.owner)
            .json(&rejected)
            .send()
            .await?;
        assert_eq!(response.status().as_u16(), 400, "{rejected}");
    }
    Box::pin(async {
        let scoped: Value = http
            .post(format!("{mount}/schedules"))
            .bearer_auth(&auth.owner)
            .header("x-board-can", "dev/schedules=read,post")
            .json(&json!({"re":root,"text":"Recheck role on delivery","in":"0s"}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let native_id = scoped["schedule"]["id"].as_str().unwrap();
        let mut downgraded = owner.clone();
        downgraded.access.role_cap.remove(&Permission::Post);
        let result = native_schedules
            .step(&board, native_id, async |_| Ok(Some(downgraded.clone())))
            .await?;
        assert_eq!(result.status, board_domain::schedule::ScheduleStatus::AccessRevoked);
        assert!(result.last_message.is_none());
        Ok::<_, anyhow::Error>(())
    })
    .await?;
    let invalid_block = http
        .post(format!("{mount}/schedules"))
        .bearer_auth(&auth.owner)
        .json(&json!({"re":root,"text":"```json#missing@1\n{}\n```","in":"1m"}))
        .send()
        .await?;
    assert_eq!(invalid_block.status().as_u16(), 400);
    assert_eq!(
        invalid_block.json::<Value>().await?["error"]["code"],
        "schema_not_found"
    );

    post(
        "/schemas",
        json!({
            "name":"wake","version":1,
            "schema":{"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}
        }),
    )
    .await?;
    let scheduled_root = post(
        "/schedules",
        json!({
            "channel":"dev/schedules", "text":"```json#wake@1\n{\"name\":\"due\"}\n```", "in":"0s"
        }),
    )
    .await?;
    let scheduled_root = scheduled_root["schedule"]["id"].as_str().unwrap();
    assert_eq!(
        native_schedules.due().await?,
        vec![(board.clone(), scheduled_root.to_owned())]
    );
    let delivered = native_schedules
        .step(&board, scheduled_root, async |_| Ok(Some(owner.clone())))
        .await?;
    let delivered = delivered.last_message.unwrap();
    let landing = get(&format!("/messages/{delivered}"), &auth.owner).await?;
    assert_eq!(landing["message"]["noSync"], false);
    assert_eq!(landing["message"]["schedule"], json!({"id":scheduled_root,"n":0}));
    assert_eq!(
        landing["message"]["blocks"][0],
        json!({"schema":"wake","version":1,"data":{"name":"due"}})
    );
    let events = get("/events?channel=dev%2Fschedules&last=100", &auth.owner).await?;
    assert!(
        events["events"].as_array().unwrap().iter().any(|event| {
            event["message"]["id"] == delivered && event["payload"]["schedule"]["id"] == scheduled_root
        })
    );

    let repeat = post(
        "/schedules",
        json!({
            "channel":"dev/schedules","text":"Repeat","every":"1.5m","for":"2m"
        }),
    )
    .await?;
    assert_eq!(repeat["schedule"]["every"], 90_000);
    assert_eq!(repeat["schedule"]["noSync"], false);
    assert!(repeat["schedule"]["until"].is_string());
    let cli_target = format!("#{root}");
    if let Some(cli) = vercel_reads_tests::stock_cli(
        &mount,
        &auth.owner,
        &["schedule", &cli_target, "Stock client", "--in", "1d", "--no-sync"],
    )
    .await?
    {
        let id = cli["schedule"]["id"].as_str().unwrap();
        let listed = vercel_reads_tests::stock_cli(&mount, &auth.owner, &["schedules", id])
            .await?
            .unwrap();
        assert_eq!(listed["schedules"][0]["id"], id);
        assert_eq!(listed["schedules"][0]["noSync"], true);
        let stopped = vercel_reads_tests::stock_cli(&mount, &auth.owner, &["schedule", "cancel", id])
            .await?
            .unwrap();
        assert_eq!(stopped["schedule"]["state"], "canceled");
    }

    let upload: Value = http
        .post(format!("{mount}/attachments"))
        .bearer_auth(&auth.owner)
        .header("x-board-filename", "schedule.txt")
        .header("content-type", "text/plain")
        .body("scheduled file bytes")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let attachment = &upload["attachment"];
    let file_id = attachment["id"].as_str().unwrap();
    let file_schedule = post(
        "/schedules",
        json!({"re":root,"attachments":[file_id],"in":"0s","noSync":true}),
    )
    .await?;
    assert_eq!(file_schedule["schedule"]["attachments"], json!([attachment]));
    let file_schedule = file_schedule["schedule"]["id"].as_str().unwrap();
    let delivered = native_schedules
        .step(&board, file_schedule, async |_| Ok(Some(owner.clone())))
        .await?;
    let file_message = delivered.last_message.unwrap();
    let thread = get(&format!("/messages/{root}"), &auth.owner).await?;
    let reply = thread["replies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|reply| reply["id"] == file_message)
        .unwrap();
    assert_eq!(reply["attachments"], json!([attachment]));
    assert_eq!(reply["text"], "");
    assert_eq!(reply["schedule"], json!({"id":file_schedule,"n":0}));

    let source = "dev/schedule-file-source";
    let destination = "dev/schedule-file-target";
    post("/messages", json!({"channel":source,"attachments":[file_id]})).await?;
    for (id, path, permissions) in [
        ("file-source", source, BTreeSet::from([Permission::Read])),
        (
            "file-target",
            destination,
            BTreeSet::from([Permission::Read, Permission::Post]),
        ),
    ] {
        gateway
            .store
            .mutate_board(
                &board,
                &owner,
                board_domain::board::BoardAction::Grant(board_domain::board::Grant {
                    id: id.into(),
                    grantee: board_domain::board::Grantee::Individual(Principal::Person(
                        "observer".to_owned().try_into()?,
                    )),
                    pattern: board_domain::board::ChannelPattern::Exact(path.parse()?),
                    permissions,
                }),
            )
            .await?;
    }
    let borrowed: Value = http
        .post(format!("{mount}/schedules"))
        .bearer_auth(&auth.observer)
        .json(&json!({"channel":destination,"attachments":[file_id],"in":"0s"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        http.post(format!("{mount}/schedules"))
            .bearer_auth(&auth.observer)
            .header("x-board-can", "dev/schedule-file-target=read,post")
            .json(&json!({"channel":destination,"attachments":[file_id],"in":"0s"}))
            .send()
            .await?
            .status(),
        404
    );
    let borrowed = borrowed["schedule"]["id"].as_str().unwrap();
    gateway
        .store
        .mutate_board(
            &board,
            &owner,
            board_domain::board::BoardAction::Revoke {
                grant_id: "file-source".into(),
            },
        )
        .await?;
    let observer = auth.caller(&gateway.store, &board, &auth.observer, None).await?;
    let denied = native_schedules
        .step(&board, borrowed, async |_| Ok(Some(observer.clone())))
        .await?;
    assert_eq!(denied.status, board_domain::schedule::ScheduleStatus::AccessRevoked);
    assert!(denied.last_message.is_none());
    assert_eq!(
        get("/messages?channel=dev%2Fschedule-file-target", &auth.observer).await?["messages"],
        json!([])
    );
    Box::pin(async {
        let scoped_post = |scope: &str, body: Value| {
            http.post(format!("{mount}/schedules"))
                .bearer_auth(&auth.owner)
                .header("x-board-can", scope)
                .json(&body)
        };
        let target = json!({"channel":"dev/scoped-schedules","text":"Scoped wake","in":"0s"});
        let created = scoped_post("dev/scoped-schedules=read,post", target.clone())
            .send()
            .await?;
        let status = created.status();
        let created: Value = created.json().await?;
        assert_eq!(status, 200, "{created}");
        let scoped_id = created["schedule"]["id"].as_str().unwrap();
        assert_eq!(
            scoped_post("dev/scoped-schedules=read", target.clone())
                .send()
                .await?
                .status(),
            403
        );
        assert_eq!(
            scoped_post(
                "dev/scoped-schedules=read,post",
                json!({"re":root,"text":"Hidden","in":"0s"})
            )
            .send()
            .await?
            .status(),
            404
        );
        let store = Box::pin(Store::open(broker.jetstream().await)).await?;
        let reopened = Schedules::open(&store).await?;
        let result = reopened
            .step(&board, scoped_id, async |stored| {
                assert_eq!(*stored, owner.owner());
                Ok(Some(owner.clone()))
            })
            .await?;
        assert_eq!(result.status, board_domain::schedule::ScheduleStatus::Finished);
        assert_eq!(
            serde_json::to_value(&result)?["vercel"]["scope"],
            json!({"dev/scoped-schedules":["read","post"]})
        );
        assert!(result.last_message.is_some());
        Ok::<_, anyhow::Error>(())
    })
    .await?;
    server.abort();
    Ok(())
}

#[tokio::test]
async fn native_schedules_deliver_files_after_broker_restart() -> anyhow::Result<()> {
    let broker = common::Server::start_restartable().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let gateway = Gateway {
        store: Box::pin(Store::open(broker.jetstream().await)).await?,
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
    let router = gateway.router();
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let native = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    native
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Scheduled files".into())),
            ..Default::default()
        })
        .await?;
    let owner = auth.caller(&gateway.store, &board, &auth.owner, None).await?;
    for (id, caller, permissions) in [
        (
            "scheduled-file-author",
            "owner",
            BTreeSet::from([Permission::Read, Permission::Post]),
        ),
        ("scheduled-file-reader", "observer", BTreeSet::from([Permission::Read])),
    ] {
        gateway
            .store
            .mutate_board(
                &board,
                &owner,
                board_domain::board::BoardAction::Grant(board_domain::board::Grant {
                    id: id.into(),
                    pattern: board_domain::board::ChannelPattern::Exact("scheduled-files".parse()?),
                    grantee: board_domain::board::Grantee::Individual(Principal::Person(caller.to_owned().try_into()?)),
                    permissions,
                }),
            )
            .await?;
    }

    let base = format!("{endpoint}/v1alpha1/boards/{board}");
    let http = reqwest::Client::new();
    let root: Value = http
        .post(format!("{base}/messages:write"))
        .bearer_auth(&auth.owner)
        .json(&json!({"post": {"channel": "scheduled-files", "content": {"markdown": "Destination"}}}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let thread = root["threadId"].as_str().unwrap();
    let upload: Value = http
        .post(format!("{base}/attachments"))
        .bearer_auth(&auth.owner)
        .header("x-board-filename", "scheduled.txt")
        .header("content-type", "text/plain")
        .body("scheduled file bytes")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let file = upload["attachment"]["id"].as_str().unwrap();

    let ids: Vec<_> = (0..2)
        .map(|_| format!("sch_{}", Ulid::generate().to_string().to_ascii_lowercase()))
        .collect();
    let past = (chrono::Utc::now().timestamp_millis() - 2000).to_string();
    for (id, mut spec) in ids.iter().zip([
        json!({"channel": "scheduled-files"}),
        json!({"threadId": thread, "everyMs": "1", "times": 2}),
    ]) {
        spec["firstAtMs"] = json!(past);
        spec["content"] = json!({"attachmentIds": [file]});
        let scheduled: Value = http
            .post(format!("{base}/schedules/{id}"))
            .bearer_auth(&auth.owner)
            .json(&json!({"spec": spec}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(scheduled["spec"]["content"]["attachments"][0]["id"], file);
    }
    server.abort();
    let _ = server.await;
    drop(gateway);
    let broker = broker.restart().await;
    let store = Box::pin(Store::open(broker.jetstream().await)).await?;
    let observer = auth.caller(&store, &board, &auth.observer, None).await?;
    let missing = store.download_attachment(&board, &observer, file).await.unwrap_err();
    assert!(matches!(
        missing.downcast_ref::<board_runtime::attachments::AttachmentError>(),
        Some(board_runtime::attachments::AttachmentError::Missing)
    ));

    let schedules = Box::pin(Schedules::open(&store)).await?;
    let due = schedules.due().await?;
    for id in &ids {
        assert!(due.contains(&(board.clone(), id.clone())));
        assert_eq!(
            schedules.get(&board, id, &owner).await?.spec.content.attachments[0].id,
            file
        );
    }

    let mut occurrences = BTreeSet::new();
    for (id, destination, count) in [(&ids[0], None, 1), (&ids[1], Some(thread), 2)] {
        for expected in 1..=count {
            let delivered = Box::pin(schedules.step(&board, id, async |_| Ok(Some(owner.clone())))).await?;
            assert_eq!(delivered.delivered, expected);
            if expected == count {
                assert_eq!(delivered.status, ScheduleStatus::Finished);
            } else {
                assert!(matches!(delivered.status, ScheduleStatus::Pending { .. }));
            }
            let message = delivered.last_message.unwrap();
            let state = store
                .read_thread(&board, &observer, destination.unwrap_or(&message))
                .await?;
            let content = state.message(&message).unwrap().content.as_option().unwrap();
            assert_eq!(content.attachments[0].id, file);
            assert!(content.markdown.is_empty());
            assert!(occurrences.insert(message));
        }
    }
    assert!(schedules.due().await?.is_empty());
    let (_, bytes) = store.download_attachment(&board, &observer, file).await?;
    assert_eq!(bytes, b"scheduled file bytes");
    Ok(())
}
