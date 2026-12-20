use super::*;
use board_domain::board::{BoardAction, ChannelPattern, Grant, Grantee};
use board_domain::task::TaskCommand;
use board_domain::{
    task::{ClaimTokenHash, VercelTaskCommand},
    thread::{ThreadAction, ThreadCommand},
};
use serde_json::{Value, json};

#[tokio::test]
async fn vercel_task_hold_reason_preserves_the_stock_wire_order() -> anyhow::Result<()> {
    let fixture = vercel_schemas_tests::Fixture::start().await?;
    let http = reqwest::Client::new();
    let task: Value = http
        .post(format!("{}/tasks", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"channel":"dev/tasks","text":"Approval request"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = task["task"]["id"].as_str().unwrap();
    let blocked: Value = http
        .post(format!("{}/tasks/{id}/block", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"kind":"awaiting_approval","reason":"Approval required"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(blocked["task"]["task"]["state"], "blocked");
    assert_eq!(
        serde_json::to_string(&blocked["task"]["task"]["blocked"])?,
        r#"{"kind":"awaiting_approval","reason":"Approval required"}"#
    );
    let read: Value = http
        .get(format!("{}/messages/{id}", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        serde_json::to_string(&read["message"]["task"]["blocked"])?,
        r#"{"kind":"awaiting_approval","reason":"Approval required"}"#
    );
    Ok(())
}

#[tokio::test]
async fn vercel_create_and_claim_commits_readiness_and_lease_together() -> anyhow::Result<()> {
    let fixture = vercel_schemas_tests::Fixture::start().await?;
    let http = reqwest::Client::new();
    let task_url = format!("{}/tasks", fixture.mount);
    let post = async |path: &str, body: &Value| {
        http.post(format!("{task_url}{path}"))
            .bearer_auth(&fixture.auth.owner)
            .json(body)
            .send()
            .await
    };
    let prerequisite: Value = post("", &json!({"channel":"dev/tasks","text":"Prerequisite"}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let prerequisite = prerequisite["task"]["id"].as_str().unwrap();
    let input = json!({"channel":"dev/tasks","text":"Claim with prerequisite","id":"claimed-create",
        "needs":[prerequisite],"claim":true,"lease":60,"token":"a".repeat(43)});
    let waiting = post("", &input).await?;
    assert_eq!(waiting.status(), 409);
    assert_eq!(waiting.json::<Value>().await?["error"]["code"], "task_waiting");
    let held: Value = post(&format!("/{prerequisite}/claim"), &json!({"lease":60}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    post(
        &format!("/{prerequisite}/complete"),
        &json!({"epoch":held["claim"]["epoch"],"token":held["claim"]["token"]}),
    )
    .await?
    .error_for_status()?;
    let events_url = format!("{}/events?channel=dev%2Ftasks", fixture.mount);
    let events = async |after: Option<&str>| -> anyhow::Result<Value> {
        let mut req = http.get(&events_url).bearer_auth(&fixture.auth.owner);
        if let Some(after) = after {
            req = req.query(&[("after", after)]);
        }
        Ok(req.send().await?.error_for_status()?.json().await?)
    };
    let before = events(None).await?;
    let created: Value = post("", &input).await?.error_for_status()?.json().await?;
    assert_eq!(created["task"]["task"]["state"], "claimed");
    assert_eq!(created["claim"]["epoch"], 1);
    let replay: Value = post("", &input).await?.error_for_status()?.json().await?;
    assert_eq!(replay["task"]["id"], created["task"]["id"]);
    assert_eq!(replay["claim"], created["claim"]);
    let mut other_token = input.clone();
    other_token["token"] = json!("b".repeat(43));
    let replay_without_proof: Value = post("", &other_token).await?.error_for_status()?.json().await?;
    assert_eq!(replay_without_proof["task"]["id"], created["task"]["id"]);
    assert!(replay_without_proof.get("claim").is_none());
    let feed = events(before["cursor"].as_str()).await?;
    let types: Vec<_> = feed["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["message"]["id"] == created["task"]["id"])
        .filter_map(|event| event["type"].as_str())
        .collect();
    assert_eq!(types, ["message.posted", "task.created", "task.ready", "task.claimed"]);
    assert!(!feed.to_string().contains(input["token"].as_str().unwrap()));
    Ok(())
}

#[tokio::test]
async fn vercel_adopted_task_root_edit_holds_work_and_invalidates_its_lease() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(vercel_profiles_tests::ProfileAuthority(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    }));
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
    board_client::connect(&endpoint, Protocol::Connect, Some(&auth.0.owner), None)?
        .mutate_board(api::MutateBoardRequest {
            board_id: board,
            action: Some(api::mutate_board_request::Action::CreateName("Task root edits".into())),
            ..Default::default()
        })
        .await?;
    let http = reqwest::Client::new();
    let post = async |path: &str, profile: Option<&str>, body: Value| {
        let mut req = http.post(format!("{mount}{path}")).bearer_auth(&auth.0.owner);
        if let Some(profile) = profile {
            req = req
                .header("x-board-profile", profile)
                .header("x-board-can", "dev/tasks=read,post,label");
        }
        req.json(&body).send().await
    };
    let root: Value = post(
        "/messages",
        Some("editor"),
        json!({"channel":"dev/tasks","text":"Original"}),
    )
    .await?
    .error_for_status()?
    .json()
    .await?;
    let id = root["message"]["id"].as_str().unwrap();
    post("/tasks", None, json!({"re":id})).await?.error_for_status()?;
    let claim: Value = post(&format!("/tasks/{id}/claim"), None, json!({"lease":60}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let edit = format!("/messages/{id}/edit");
    let read = async || -> anyhow::Result<Value> {
        Ok(http
            .get(format!("{mount}/messages/{id}"))
            .bearer_auth(&auth.0.owner)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    post(&edit, None, json!({"text":"Task owner edit"}))
        .await?
        .error_for_status()?;
    assert_eq!(read().await?["message"]["task"]["state"], "claimed");
    post(&edit, Some("editor"), json!({"text":"Root author edit"}))
        .await?
        .error_for_status()?;
    let held = read().await?;
    assert_eq!(held["message"]["text"], "Root author edit");
    assert_eq!(held["message"]["task"]["state"], "blocked");
    assert_eq!(held["message"]["task"]["blocked"]["kind"], "edited");
    let stale = post(
        &format!("/tasks/{id}/complete"),
        None,
        json!({"epoch":claim["claim"]["epoch"],"token":claim["claim"]["token"]}),
    )
    .await?;
    assert_eq!(stale.status(), 409);
    assert_eq!(stale.json::<Value>().await?["error"]["code"], "claim_lost");
    server.abort();
    Ok(())
}

#[tokio::test]
async fn vercel_ready_queue_claims_in_order_and_waits_for_release() -> anyhow::Result<()> {
    let fixture = vercel_schemas_tests::Fixture::start().await?;
    let http = reqwest::Client::new();
    let tasks = format!("{}/tasks", fixture.mount);
    let post = async |path: &str, body: Value, scope: Option<&str>| {
        let mut request = http.post(format!("{tasks}{path}")).bearer_auth(&fixture.auth.owner);
        if let Some(scope) = scope {
            request = request.header("x-board-can", scope);
        }
        request.json(&body).send().await
    };
    for (channel, text) in [("work/child", "Older"), ("work", "Newer")] {
        post(
            "",
            json!({"channel":channel,"text":text,"labels":{"queue":"triage"}}),
            None,
        )
        .await?
        .error_for_status()?;
    }
    let denied = post("/claim", json!({"channel":"work"}), Some("work=read,post")).await?;
    assert_eq!(denied.status(), 403);
    assert_eq!(denied.json::<Value>().await?["error"]["code"], "forbidden");
    let empty: Value = post("/claim", json!({"channel":"work/","label":{"queue":"other"}}), None)
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(empty["task"], Value::Null);
    let first: Value = post(
        "/claim",
        json!({"channel":"work/","label":{"queue":"triage"},"lease":60}),
        None,
    )
    .await?
    .error_for_status()?
    .json()
    .await?;
    assert_eq!(first["task"]["text"], "Older");
    let second: Value = post(
        "/claim",
        json!({"channel":"work","label":{"queue":"triage"},"lease":60}),
        None,
    )
    .await?
    .error_for_status()?
    .json()
    .await?;
    assert_eq!(second["task"]["text"], "Newer");
    let first_id = first["task"]["id"].as_str().unwrap();
    let release = format!("/{first_id}/release");
    let proof = json!({"epoch":first["claim"]["epoch"],"token":first["claim"]["token"]});
    let wait = post(
        "/claim",
        json!({"channel":"work/","label":{"queue":"triage"},"wait":3,"lease":60}),
        None,
    );
    let settle = async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        post(&release, proof, None).await?.error_for_status()
    };
    let (third, released) = tokio::join!(wait, settle);
    released?;
    let third: Value = third?.error_for_status()?.json().await?;
    assert_eq!(third["task"]["id"], first_id);
    assert_eq!(third["claim"]["epoch"], 2);
    Ok(())
}

#[tokio::test]
async fn vercel_task_batch_rejects_all_rows_and_replays_ordered_receipts() -> anyhow::Result<()> {
    let fixture = vercel_schemas_tests::Fixture::start().await?;
    let http = reqwest::Client::new();
    let tasks = format!("{}/tasks", fixture.mount);
    let batch = format!("{tasks}/batch");
    let message_post = async |url: &str, body: Value| -> anyhow::Result<Value> {
        Ok(http
            .post(url)
            .bearer_auth(&fixture.auth.owner)
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    let external = message_post(&tasks, json!({"channel":"dev/other","text":"Previously completed"})).await?;
    let external = external["task"]["id"].as_str().unwrap();
    let claim = message_post(&format!("{tasks}/{external}/claim"), json!({"lease":60})).await?;
    let proof = json!({"epoch":claim["claim"]["epoch"],"token":claim["claim"]["token"]});
    message_post(&format!("{tasks}/{external}/complete"), proof).await?;
    let post = async |body: &Value| {
        http.post(&batch)
            .bearer_auth(&fixture.auth.owner)
            .json(body)
            .send()
            .await
    };
    let mut body = json!({"channel":"dev/batch","id":"fixture-batch","tasks":[
        {"text":"Dependent","needs":[{"key":"later"}]},
        {"text":"Prerequisite","key":"later"},
        {"text":"Ready after an external task","needs":[external],"noSync":true}
    ]});
    let mut invalid = body.clone();
    invalid["tasks"][1]["needs"] = json!([{"key":"missing"}]);
    let rejected = post(&invalid).await?;
    assert_eq!(rejected.status(), 400);
    assert_eq!(rejected.json::<Value>().await?["error"]["code"], "invalid_needs");
    let found: Value = http
        .get(&tasks)
        .bearer_auth(&fixture.auth.owner)
        .query(&[("channel", "dev/batch"), ("state", "all")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(found["tasks"], json!([]));
    let missing = http
        .get(format!("{batch}/fixture-batch"))
        .bearer_auth(&fixture.auth.owner)
        .send()
        .await?;
    assert_eq!(missing.status(), 404);
    assert_eq!(missing.json::<Value>().await?["error"]["code"], "batch_not_found");
    let (first, second) = tokio::join!(post(&body), post(&body));
    let first: Value = first?.error_for_status()?.json().await?;
    let second: Value = second?.error_for_status()?.json().await?;
    assert_eq!(first["tasks"], second["tasks"]);
    assert_eq!(first["tasks"][0]["text"], "Dependent");
    assert_eq!(first["tasks"][0]["task"]["needs"], json!([first["tasks"][1]["id"]]));
    let receipt: Value = http
        .get(format!("{batch}/fixture-batch"))
        .bearer_auth(&fixture.auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(receipt["tasks"], first["tasks"]);
    assert_eq!(first["tasks"][2]["task"]["state"], "ready");
    assert_eq!(first["tasks"][2]["noSync"], true);
    let prerequisite = first["tasks"][1]["id"].as_str().unwrap();
    let claimed = message_post(&format!("{tasks}/{prerequisite}/claim"), json!({"lease":60})).await?;
    assert_eq!(claimed["task"]["task"]["state"], "claimed");
    body["tasks"][1]["text"] = json!("Different request");
    let conflict = post(&body).await?;
    assert_eq!(conflict.status(), 409);
    assert_eq!(conflict.json::<Value>().await?["error"]["code"], "duplicate_id");
    Ok(())
}

#[tokio::test]
async fn vercel_task_dependency_changes_serialize_cycles_and_honor_channel_scopes() -> anyhow::Result<()> {
    let fixture = vercel_schemas_tests::Fixture::start().await?;
    let http = reqwest::Client::new();
    let post = async |path: &str, body: Value| -> anyhow::Result<Value> {
        Ok(http
            .post(format!("{}{path}", fixture.mount))
            .bearer_auth(&fixture.auth.owner)
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    let one = post("/tasks", json!({"channel":"dev/one","text":"First"})).await?;
    let two = post("/tasks", json!({"channel":"dev/two","text":"Second"})).await?;
    let one = one["task"]["id"].as_str().unwrap();
    let two = two["task"]["id"].as_str().unwrap();
    let needs = async |task: &str, dependencies: Value, scope: Option<&str>| {
        let mut req = http
            .post(format!("{}/tasks/{task}/needs", fixture.mount))
            .bearer_auth(&fixture.auth.owner)
            .json(&json!({"needs":dependencies}));
        if let Some(scope) = scope {
            req = req.header("x-board-can", scope);
        }
        req.send().await
    };
    let refused = needs(one, json!([two]), Some("dev/one=read,post")).await?;
    assert_eq!(refused.status(), 400);
    assert_eq!(refused.json::<Value>().await?["error"]["code"], "invalid_needs");
    let (left, right) = tokio::join!(needs(one, json!([two]), None), needs(two, json!([one]), None));
    let (left, right) = (left?, right?);
    let (winner, prerequisite, applied, refused) = if left.status().is_success() {
        (one, two, left, right)
    } else {
        (two, one, right, left)
    };
    assert_eq!(refused.status(), 400);
    assert_eq!(refused.json::<Value>().await?["error"]["code"], "invalid_needs");
    let waiting: Value = applied.error_for_status()?.json().await?;
    assert_eq!(waiting["task"]["task"]["state"], "waiting");
    assert_eq!(waiting["task"]["task"]["needs"], json!([prerequisite]));
    let ready: Value = needs(winner, json!([]), None).await?.error_for_status()?.json().await?;
    assert_eq!(ready["task"]["task"]["state"], "ready");
    let held = post(&format!("/tasks/{winner}/claim"), json!({"lease":60})).await?;
    let refused = needs(winner, json!([prerequisite]), None).await?;
    assert_eq!(refused.status(), 409);
    assert_eq!(refused.json::<Value>().await?["error"]["code"], "task_claimed");
    let proof = json!({"epoch":held["claim"]["epoch"],"token":held["claim"]["token"]});
    post(&format!("/tasks/{winner}/complete"), proof).await?;
    let refused = needs(winner, json!([]), None).await?;
    assert_eq!(refused.status(), 409);
    assert_eq!(refused.json::<Value>().await?["error"]["code"], "task_finished");
    Ok(())
}

async fn seed_expired_vercel_claim(
    fixture: &vercel_schemas_tests::Fixture,
    id: &str,
    token: &str,
) -> anyhow::Result<()> {
    fixture
        .store
        .thread(
            &fixture.board,
            &ThreadCommand {
                actor_profile: None,
                actor_is_workload: false,
                can_write_locked: false,
                thread_id: id.into(),
                actor: "owner".into(),
                idempotency_key: None,
                action: ThreadAction::VercelTask {
                    now_ms: 1,
                    command: VercelTaskCommand::Claim {
                        lease_ms: 30_000,
                        token_hash: ClaimTokenHash::from_secret(token),
                        if_revision: None,
                    },
                },
            },
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn vercel_task_lease_transitions_match_the_stock_event_contract() -> anyhow::Result<()> {
    let fixture = vercel_schemas_tests::Fixture::start().await?;
    let http = reqwest::Client::new();
    let mount = &fixture.mount;
    let post = async |path: &str, body: Value| -> anyhow::Result<Value> {
        Ok(http
            .post(format!("{mount}/tasks{path}"))
            .bearer_auth(&fixture.auth.owner)
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    let poll = async |after: Option<&str>| -> anyhow::Result<Value> {
        let mut request = http
            .get(format!("{mount}/events"))
            .bearer_auth(&fixture.auth.owner)
            .query(&[("channel", "dev/lease-events")]);
        if let Some(cursor) = after {
            request = request.query(&[("after", cursor)]);
        }
        Ok(request.send().await?.error_for_status()?.json().await?)
    };
    let transitions = |feed: &Value, id: &str| {
        feed["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["message"]["id"] == id)
            .map(|event| {
                json!([
                    event["type"],
                    event["message"]["task"]["state"],
                    event["payload"]["epoch"]
                ])
            })
            .collect::<Vec<_>>()
    };
    let run = |text| json!({"channel":"dev/lease-events","text":text});
    let timed = post("", run("Timer expiry")).await?;
    let timed = timed["task"]["id"].as_str().unwrap();
    seed_expired_vercel_claim(&fixture, timed, "expired-timer-claim").await?;
    let direct = post("", run("Direct reclaim")).await?;
    let direct = direct["task"]["id"].as_str().unwrap();
    seed_expired_vercel_claim(&fixture, direct, "expired-direct-claim").await?;
    let before = poll(None).await?;

    let claimed = post(&format!("/{direct}/claim"), json!({"lease":60})).await?;
    assert_eq!(claimed["claim"]["epoch"], 2);
    let after = poll(before["cursor"].as_str()).await?;
    assert_eq!(
        transitions(&after, direct),
        [
            json!(["task.expired", "ready", 1]),
            json!(["task.claimed", "claimed", 2]),
        ]
    );

    let released = post(
        &format!("/{direct}/release"),
        json!({"epoch":2,"token":claimed["claim"]["token"]}),
    )
    .await?;
    assert_eq!(released["task"]["task"]["state"], "ready");
    let after_release = poll(after["cursor"].as_str()).await?;
    assert_eq!(
        transitions(&after_release, direct),
        [json!(["task.released", "ready", 2])]
    );

    let queue = board_runtime::tasks::TaskQueue::open(&fixture.store).await?;
    queue.tick(&fixture.board).await?;
    queue.tick(&fixture.board).await?;
    let after_timer = poll(after_release["cursor"].as_str()).await?;
    assert_eq!(transitions(&after_timer, timed), [json!(["task.expired", "ready", 1])]);
    Ok(())
}

#[tokio::test]
async fn vercel_task_replaces_needs_after_expiry_in_one_ordered_append() -> anyhow::Result<()> {
    let fixture = vercel_schemas_tests::Fixture::start().await?;
    let http = reqwest::Client::new();
    let mount = &fixture.mount;
    let post = async |path: &str, body: Value| {
        http.post(format!("{mount}/tasks{path}"))
            .bearer_auth(&fixture.auth.owner)
            .json(&body)
            .send()
            .await
    };
    let poll = async |after: Option<&str>| -> anyhow::Result<Value> {
        let mut request = http
            .get(format!("{mount}/events"))
            .bearer_auth(&fixture.auth.owner)
            .query(&[("channel", "dev/expiry")]);
        if let Some(cursor) = after {
            request = request.query(&[("after", cursor)]);
        }
        Ok(request.send().await?.error_for_status()?.json().await?)
    };
    let dependency: Value = post("", json!({"channel":"dev/expiry","text":"Prerequisite"}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let dependency = dependency["task"]["id"].as_str().unwrap();
    let claim: Value = post(&format!("/{dependency}/claim"), json!({"lease":60}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    post(
        &format!("/{dependency}/complete"),
        json!({"epoch":claim["claim"]["epoch"],"token":claim["claim"]["token"]}),
    )
    .await?
    .error_for_status()?;

    let task: Value = post("", json!({"channel":"dev/expiry","text":"Dependent"}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = task["task"]["id"].as_str().unwrap();
    let past_token = "x".repeat(43);
    seed_expired_vercel_claim(&fixture, id, &past_token).await?;
    let before = poll(None).await?;

    let updated: Value = post(&format!("/{id}/needs"), json!({"needs":[dependency]}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(updated["task"]["task"]["state"], "ready");
    assert_eq!(updated["task"]["task"]["needs"], json!([dependency]));
    let after = poll(before["cursor"].as_str()).await?;
    let events = after["events"].as_array().unwrap();
    let changes: Vec<_> = events
        .iter()
        .filter(|event| event["message"]["id"] == id)
        .map(|event| {
            (
                event["type"].as_str().unwrap(),
                event["message"]["task"]["state"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        changes,
        [
            ("task.expired", "ready"),
            ("task.needs_changed", "waiting"),
            ("task.ready", "ready"),
        ]
    );
    assert_eq!(events[0]["payload"]["epoch"], 1);
    assert!(!after.to_string().contains(&past_token));

    let reclaimed: Value = post(&format!("/{id}/claim"), json!({"lease":60}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(reclaimed["claim"]["epoch"], 2);
    let stale = post(&format!("/{id}/complete"), json!({"epoch":1,"token":past_token})).await?;
    assert_eq!(stale.status(), 409);
    Ok(())
}

#[tokio::test]
async fn vercel_task_feed_shows_a_claim_leaving_the_ready_filter_without_a_token() -> anyhow::Result<()> {
    let fixture = vercel_schemas_tests::Fixture::start().await?;
    let http = reqwest::Client::new();
    let mount = &fixture.mount;
    let owner = &fixture.auth.owner;
    let post = async |path: &str, body: Value| -> anyhow::Result<Value> {
        Ok(http
            .post(format!("{mount}{path}"))
            .bearer_auth(owner)
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    let poll = async |after: Option<&str>| -> anyhow::Result<Value> {
        let mut request = http
            .get(format!("{mount}/events"))
            .bearer_auth(owner)
            .query(&[("channel", "dev/tasks"), ("label", "board.task=ready")]);
        if let Some(cursor) = after {
            request = request.query(&[("after", cursor)]);
        }
        Ok(request.send().await?.error_for_status()?.json().await?)
    };
    let made = post("/tasks", json!({"channel":"dev/tasks","text":"Claim this"})).await?;
    let id = made["task"]["id"].as_str().unwrap();
    let before = poll(None).await?;
    let held = post(&format!("/tasks/{id}/claim"), json!({"lease":60})).await?;
    let after = poll(before["cursor"].as_str()).await?;
    let events = after["events"].as_array().unwrap();
    let claim = events
        .iter()
        .find(|event| event["type"] == "task.claimed")
        .expect("task.claimed should be delivered to the ready filter");
    assert_eq!(claim["message"]["id"], id);
    assert_eq!(claim["message"]["task"]["state"], "claimed");
    assert_eq!(claim["payload"]["epoch"], held["claim"]["epoch"]);
    assert_eq!(claim["payload"]["until"], held["claim"]["until"]);
    assert!(!claim["payload"].as_object().unwrap().contains_key("token"));
    assert!(!after.to_string().contains(held["claim"]["token"].as_str().unwrap()));
    Ok(())
}

#[tokio::test]
async fn vercel_task_assignment_limits_future_claims_and_preserves_the_current_lease() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(vercel_profiles_tests::ProfileAuthority(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    }));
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
    board_client::connect(&endpoint, Protocol::Connect, Some(&auth.0.owner), None)?
        .mutate_board(api::MutateBoardRequest {
            board_id: board,
            action: Some(api::mutate_board_request::Action::CreateName("Task assignment".into())),
            ..Default::default()
        })
        .await?;
    let http = reqwest::Client::new();
    let post = async |path: &str, profile: Option<&str>, body: Value| {
        let mut request = http.post(format!("{mount}{path}")).bearer_auth(&auth.0.owner);
        if let Some(profile) = profile {
            request = request
                .header("x-board-profile", profile)
                .header("x-board-can", "dev/tasks=read,post,label");
        }
        request.json(&body).send().await
    };
    let made: Value = post("/tasks", None, json!({"channel":"dev/tasks","text":"Review"}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = made["task"]["id"].as_str().unwrap();
    let task = |op| format!("/tasks/{id}/{op}");
    let assign = task("assign");
    let claim = task("claim");
    let refused = post(&assign, Some("solver"), json!({"for":"owner+solver"})).await?;
    assert_eq!(refused.status(), 403);
    assert_eq!(refused.json::<Value>().await?["error"]["code"], "task_not_owned");
    for invalid in ["observer+solver", "owner", "owner+bad+profile"] {
        let refused = post(&assign, None, json!({"for":invalid})).await?;
        assert_eq!(refused.status(), 400);
    }
    let assigned: Value = post(&assign, None, json!({"for":"owner+solver"}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(assigned["task"]["task"]["for"], "owner+solver");
    let refused = post(&claim, None, json!({})).await?;
    assert_eq!(refused.status(), 409);
    assert_eq!(refused.json::<Value>().await?["error"]["code"], "task_assigned");
    let held: Value = post(&claim, Some("solver"), json!({"lease":60}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let assigned: Value = post(&assign, None, json!({"for":"owner+reviewer"}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(assigned["task"]["task"]["claim"]["actor"], "owner+solver");
    let proof = json!({"epoch":held["claim"]["epoch"],"token":held["claim"]["token"]});
    post(&task("release"), Some("solver"), proof)
        .await?
        .error_for_status()?;
    let held: Value = post(&claim, Some("reviewer"), json!({"lease":60}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(held["task"]["task"]["claim"]["actor"], "owner+reviewer");
    let cleared: Value = post(&assign, None, json!({"for":null}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(cleared["task"]["task"]["for"].is_null());
    server.abort();
    Ok(())
}

#[tokio::test]
async fn vercel_task_block_clears_the_claim_and_unblocks_ready_work() -> anyhow::Result<()> {
    let fixture = vercel_schemas_tests::Fixture::start().await?;
    let http = reqwest::Client::new();
    let mount = &fixture.mount;
    let owner = &fixture.auth.owner;
    let post = async |path: &str, body: Value| {
        http.post(format!("{mount}{path}"))
            .bearer_auth(owner)
            .json(&body)
            .send()
            .await
    };
    let created: Value = post("/tasks", json!({"channel":"dev/tasks","text":"Review"}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = created["task"]["id"].as_str().unwrap();
    let task = |operation| format!("/tasks/{id}/{operation}");
    let block = task("block");
    let unblock = task("unblock");
    let claim = task("claim");
    let held: Value = post(&block, json!({"reason":"Review requested","kind":"approval"}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(held["task"]["task"]["state"], "blocked");
    assert_eq!(
        held["task"]["task"]["blocked"],
        json!({"reason":"Review requested","kind":"approval"})
    );
    let refused = post(&claim, json!({})).await?;
    assert_eq!(refused.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(refused.json::<Value>().await?["error"]["code"], "task_blocked");
    let ready: Value = post(&unblock, json!({})).await?.error_for_status()?.json().await?;
    assert_eq!(ready["task"]["task"]["state"], "ready");
    let claimed: Value = post(&claim, json!({"lease":60}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let refused = post(&block, json!({"reason":"No claim proof"})).await?;
    assert_eq!(refused.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(refused.json::<Value>().await?["error"]["code"], "task_claimed");
    let proof = json!({"epoch":claimed["claim"]["epoch"],"token":claimed["claim"]["token"]});
    let mut request = proof.clone();
    request["reason"] = json!("Waiting for a decision");
    request["kind"] = json!("needs_input");
    let held: Value = post(&block, request).await?.error_for_status()?.json().await?;
    assert_eq!(held["task"]["task"]["state"], "blocked");
    let settled = post(&task("complete"), proof).await?;
    assert_eq!(settled.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(settled.json::<Value>().await?["error"]["code"], "claim_lost");
    Ok(())
}

#[tokio::test]
async fn vercel_tasks_attach_to_threads_and_keep_authorized_state() -> anyhow::Result<()> {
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
            action: Some(api::mutate_board_request::Action::CreateName("Task fixture".into())),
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
    let made = post(
        "/tasks",
        json!({"channel":"dev/tasks","text":"Triage", "labels":{"source":"fixture"}}),
    )
    .await?;
    let root = made["task"]["id"].as_str().unwrap();
    assert_eq!(made["task"]["task"]["state"], "ready");
    assert_eq!(made["task"]["task"]["owner"], "owner");
    assert_eq!(made["task"]["task"]["by"], "owner");
    assert_eq!(made["task"]["labels"]["board.task"], "ready");
    assert!(made["task"]["task"]["claim"].is_null());
    let reply = post("/messages", json!({"re":root,"text":"Working"})).await?;
    let read = get(&format!("/messages/{root}"), &auth.owner).await?;
    assert_eq!(read["message"]["task"], made["task"]["task"]);

    let plain = post("/messages", json!({"channel":"dev/tasks","text":"Existing thread"})).await?;
    let plain_id = plain["message"]["id"].as_str().unwrap();
    let no_task = http
        .post(format!("{mount}/tasks/{plain_id}/claim"))
        .bearer_auth(&auth.owner)
        .json(&json!({}))
        .send()
        .await?;
    assert_eq!(no_task.status().as_u16(), 404);
    assert_eq!(no_task.json::<Value>().await?["error"]["code"], "not_a_task");
    let adopted = post("/tasks", json!({"re":plain_id})).await?;
    assert_eq!(adopted["task"]["id"], plain_id);
    assert_eq!(adopted["task"]["task"]["state"], "ready");
    let already = http
        .post(format!("{mount}/tasks"))
        .bearer_auth(&auth.owner)
        .json(&json!({"re":plain_id}))
        .send()
        .await?;
    assert_eq!(already.status().as_u16(), 409);
    assert_eq!(already.json::<Value>().await?["error"]["code"], "already_a_task");
    let waiting = post(
        "/tasks",
        json!({"channel":"dev/tasks","text":"Follow up","needs":[root]}),
    )
    .await?;
    let waiting_id = waiting["task"]["id"].as_str().unwrap();
    assert_eq!(waiting["task"]["task"]["state"], "waiting");
    assert_eq!(waiting["task"]["labels"]["board.task"], "waiting");
    assert_eq!(waiting["task"]["task"]["needs"], json!([root]));

    let list = get(
        "/tasks?channel=dev%2Ftasks&label=board.task%3Dready&owner=me",
        &auth.owner,
    )
    .await?;
    let tasks = list["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0]["message"]["id"], root);
    assert_eq!(tasks[0]["last"]["id"], reply["message"]["id"]);
    assert_eq!(tasks[0]["replies"], 1);
    assert_eq!(tasks[1]["message"]["id"], plain_id);
    let filtered = get(&format!("/tasks?needs={root}"), &auth.owner).await?;
    assert_eq!(filtered["tasks"][0]["message"]["id"], waiting_id);
    assert_eq!(get("/tasks", &auth.observer).await?["tasks"], json!([]));
    let scoped = http
        .get(format!("{mount}/tasks"))
        .bearer_auth(&auth.owner)
        .header("x-board-can", "other=read")
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(scoped["tasks"], json!([]));
    let threads = get("/threads?channel=dev%2Ftasks&label=board.task%3Dwaiting", &auth.owner).await?;
    assert_eq!(threads["threads"][0]["message"]["id"], waiting_id);
    let plain = post(
        "/messages",
        json!({"channel":"dev/adoption","text":"Owner authored this"}),
    )
    .await?;
    let other = plain["message"]["id"].as_str().unwrap();
    let owner = auth.caller(&gateway.store, &board, &auth.owner, None).await?;
    let observer = auth.caller(&gateway.store, &board, &auth.observer, None).await?;
    gateway
        .store
        .mutate_board(
            &board,
            &owner,
            BoardAction::Grant(Grant {
                id: "fixture-adopter".into(),
                pattern: ChannelPattern::Exact("dev/adoption".parse()?),
                grantee: Grantee::Individual(observer.access.principal),
                permissions: BTreeSet::from([Permission::Read, Permission::Label]),
            }),
        )
        .await?;
    let adopted = http
        .post(format!("{mount}/tasks"))
        .bearer_auth(&auth.observer)
        .json(&json!({"re":other}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(adopted["task"]["by"]["actor"], "owner");
    assert_eq!(adopted["task"]["task"]["owner"], "observer");
    assert_eq!(adopted["task"]["task"]["by"], "observer");

    if let Some(cli) =
        vercel_reads_tests::stock_cli(&mount, &auth.owner, &["tasks", "create", "dev/tasks", "Stock task"]).await?
    {
        assert_eq!(cli["task"]["task"]["state"], "ready");
        let listed = vercel_reads_tests::stock_cli(&mount, &auth.owner, &["tasks", "dev/tasks"])
            .await?
            .unwrap();
        assert!(
            listed["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|found| { found["message"]["id"] == cli["task"]["id"] })
        );
    }
    server.abort();
    Ok(())
}

#[tokio::test]
async fn vercel_task_claims_require_current_token_and_epoch() -> anyhow::Result<()> {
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
            action: Some(api::mutate_board_request::Action::CreateName("Lease fixture".into())),
            ..Default::default()
        })
        .await?;
    let http = reqwest::Client::new();
    let post = async |path: &str, body: Value| -> anyhow::Result<(u16, Value)> {
        let response = http
            .post(format!("{mount}{path}"))
            .bearer_auth(&auth.owner)
            .json(&body)
            .send()
            .await?;
        Ok((response.status().as_u16(), response.json().await?))
    };
    let (_, created) = post("/tasks", json!({"channel":"dev/claims","text":"Claim me"})).await?;
    let id = created["task"]["id"].as_str().unwrap();
    let claim_route = format!("/tasks/{id}/claim");
    let token = "A".repeat(43);
    let wrong = "B".repeat(43);
    let (left, right) = tokio::try_join!(
        post(&claim_route, json!({"lease":30,"token":token})),
        post(&claim_route, json!({"lease":30,"token":wrong})),
    )?;
    assert!(matches!((left.0, right.0), (200, 409) | (409, 200)));
    let (claim, conflict, token, wrong) = if left.0 == 200 {
        (left.1, right.1, token, wrong)
    } else {
        (right.1, left.1, wrong, token)
    };
    assert_eq!(conflict["error"]["code"], "task_claimed");
    assert_eq!(claim["claim"]["epoch"], 1);
    assert!(claim["claim"]["token"] == token);
    assert_eq!(claim["task"]["task"]["state"], "claimed");
    assert!(claim["task"]["task"]["claim"].get("token").is_none());
    let (status, retry) = post(&claim_route, json!({"lease":60,"token":token})).await?;
    assert_eq!(status, 200);
    assert_eq!(retry["claim"]["epoch"], claim["claim"]["epoch"]);
    assert_eq!(retry["claim"]["until"], claim["claim"]["until"]);

    let owner = auth.caller(&gateway.store, &board, &auth.owner, None).await?;
    assert!(
        gateway
            .store
            .write_message(
                &board,
                &owner,
                id,
                None,
                ThreadAction::Task {
                    command: TaskCommand::Complete { epoch: 1 },
                    now_ms: 0,
                }
            )
            .await
            .is_err()
    );
    let (status, rejected) = post(&format!("/tasks/{id}/release"), json!({"epoch":1,"token":wrong})).await?;
    assert_eq!(status, 409);
    assert_eq!(rejected["error"]["code"], "claim_lost");
    let (status, renewed) = post(
        &format!("/tasks/{id}/renew"),
        json!({"epoch":1,"token":token,"lease":60}),
    )
    .await?;
    assert_eq!(status, 200);
    assert!(renewed["until"].as_str() > claim["claim"]["until"].as_str());
    assert_eq!(renewed["task"]["task"]["claim"]["until"], renewed["until"]);
    let released = http
        .post(format!("{mount}/tasks/{id}/release"))
        .bearer_auth(&auth.owner)
        .header("x-board-can", "dev/claims=read")
        .json(&json!({"epoch":1,"token":token}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(released["task"]["task"]["state"], "ready");
    let (status, held) = post(&claim_route, json!({"token":token})).await?;
    assert_eq!(status, 200);
    assert_eq!(held["claim"]["epoch"], 2);
    let complete = format!("/tasks/{id}/complete");
    let (status, stale) = post(&complete, json!({"epoch":1,"token":token})).await?;
    assert_eq!(status, 409);
    assert_eq!(stale["error"]["code"], "claim_lost");
    let (status, completed) = post(&complete, json!({"epoch":2,"token":token,"result":"Verified"})).await?;
    assert_eq!(status, 200);
    assert_eq!(completed["task"]["task"]["state"], "completed");
    assert_eq!(completed["task"]["task"]["result"], "Verified");
    let read = http
        .get(format!("{mount}/messages/{id}"))
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    assert!(!read.contains(&token));
    assert!(!read.contains(&wrong));
    let read: Value = serde_json::from_str(&read)?;
    assert_eq!(read["message"]["task"]["result"], "Verified");
    let (status, completed_reopen) = post(&format!("/tasks/{id}/reopen"), json!({})).await?;
    assert_eq!(status, 409);
    assert_eq!(completed_reopen["error"]["code"], "task_finished");

    let (_, created) = post("/tasks", json!({"channel":"dev/claims","text":"Try again"})).await?;
    let first = created["task"]["id"].as_str().unwrap();
    let (_, dependent) = post(
        "/tasks",
        json!({"channel":"dev/claims","text":"Afterward","needs":[first]}),
    )
    .await?;
    let second = dependent["task"]["id"].as_str().unwrap();
    let claim_route = format!("/tasks/{first}/claim");
    let reopen_route = format!("/tasks/{first}/reopen");
    assert_eq!(post(&claim_route, json!({"token":token})).await?.0, 200);
    let (status, failed) = post(
        &format!("/tasks/{first}/fail"),
        json!({"epoch":1,"token":token,"reason":"Try again after fixing the input"}),
    )
    .await?;
    assert_eq!(status, 200);
    assert_eq!(failed["task"]["task"]["state"], "failed");
    assert_eq!(failed["task"]["task"]["reason"], "Try again after fixing the input");
    let dependent_claim = format!("/tasks/{second}/claim");
    let (status, waiting) = post(&dependent_claim, json!({})).await?;
    assert_eq!(status, 409);
    assert_eq!(waiting["error"]["code"], "task_waiting");

    let denied = http
        .post(format!("{mount}{reopen_route}"))
        .bearer_auth(&auth.owner)
        .header("x-board-can", "dev/claims=read")
        .send()
        .await?;
    assert_eq!(denied.status().as_u16(), 403);
    assert_eq!(denied.json::<Value>().await?["error"]["code"], "task_not_owned");
    let (status, reopened) = post(&reopen_route, json!({})).await?;
    assert_eq!(status, 200);
    assert_eq!(reopened["task"]["task"]["state"], "ready");
    assert_eq!(reopened["task"]["task"]["epoch"], 1);
    assert!(reopened["task"]["task"]["reason"].is_null());
    let (status, unchanged) = post(&reopen_route, json!({})).await?;
    assert_eq!(status, 200);
    assert_eq!(unchanged["task"]["version"], reopened["task"]["version"]);

    let (status, retried) = post(&claim_route, json!({"token":token})).await?;
    assert_eq!(status, 200);
    assert_eq!(retried["claim"]["epoch"], 2);
    assert_eq!(
        post(&format!("/tasks/{first}/complete"), json!({"epoch":2,"token":token}))
            .await?
            .0,
        200
    );
    board_runtime::tasks::TaskQueue::open(&gateway.store)
        .await?
        .tick(&board)
        .await?;
    let (status, ready) = post(&dependent_claim, json!({})).await?;
    assert_eq!(status, 200);
    assert_eq!(ready["task"]["task"]["state"], "claimed");
    let (_, dropped) = post("/tasks", json!({"channel":"dev/claims","text":"Cancel this"})).await?;
    let dropped = dropped["task"]["id"].as_str().unwrap();
    let (_, stuck) = post(
        "/tasks",
        json!({"channel":"dev/claims","text":"Already waiting","needs":[dropped]}),
    )
    .await?;
    let stuck = stuck["task"]["id"].as_str().unwrap();
    assert_eq!(
        post(&format!("/tasks/{dropped}/claim"), json!({"token":token}))
            .await?
            .0,
        200
    );
    let (status, canceled) = post(
        &format!("/tasks/{dropped}/cancel"),
        json!({"reason":"No longer needed"}),
    )
    .await?;
    assert_eq!(status, 200);
    assert_eq!(canceled["task"]["task"]["state"], "canceled");
    assert_eq!(canceled["task"]["task"]["reason"], "No longer needed");
    let (status, no_claim) = post(&format!("/tasks/{dropped}/complete"), json!({"epoch":1,"token":token})).await?;
    assert_eq!(status, 409);
    assert_eq!(no_claim["error"]["code"], "claim_lost");
    let (status, still_waiting) = post(&format!("/tasks/{stuck}/claim"), json!({})).await?;
    assert_eq!(status, 409);
    assert_eq!(still_waiting["error"]["code"], "task_waiting");
    let (status, rejected) = post(
        "/tasks",
        json!({"channel":"dev/claims","text":"Do not create","needs":[dropped]}),
    )
    .await?;
    assert_eq!(status, 400);
    assert_eq!(rejected["error"]["code"], "invalid_needs");
    let (_, plain) = post("/messages", json!({"channel":"dev/claims","text":"Do not adopt"})).await?;
    let plain = plain["message"]["id"].as_str().unwrap();
    for dependency in [plain, dropped] {
        let (status, rejected) = post("/tasks", json!({"re":plain,"needs":[dependency]})).await?;
        assert_eq!(status, 400);
        assert_eq!(rejected["error"]["code"], "invalid_needs");
    }
    server.abort();
    Ok(())
}

async fn supervised_task() -> anyhow::Result<(vercel_schemas_tests::Fixture, reqwest::RequestBuilder)> {
    let fixture = vercel_schemas_tests::Fixture::start_supervised().await?;
    let http = reqwest::Client::new();
    let base = format!("{}/v1/boards/{}", fixture.endpoint, fixture.board);
    let created: Value = http
        .post(format!("{base}/tasks:change"))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"create":{"post":{"channel":"dev/tasks","content":{"markdown":"Supervise"}}}}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = created["threadId"].as_str().unwrap();
    let change = http
        .post(format!("{base}/threads/{id}/task:change"))
        .bearer_auth(&fixture.auth.owner);
    for body in [
        json!({"claim":{"leaseMs":"60000"}}),
        json!({"recordSession":{"epoch":"1","session":"worker"}}),
    ] {
        change
            .try_clone()
            .unwrap()
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
    }
    Ok((fixture, change))
}

#[tokio::test]
async fn supervised_task_accepts_omitted_checkout_with_and_without_a_key() -> anyhow::Result<()> {
    let (_fixture, change) = supervised_task().await?;
    let mut body =
        json!({"recordLiveRun":{"epoch":"1","session":"worker","liveRun":{"agent":"agent","liveness":"running"}}});
    for report in [
        change.try_clone().unwrap().header("idempotency-key", "report"),
        change.try_clone().unwrap(),
    ] {
        let response = report.json(&body).send().await?;
        assert_eq!(response.status(), reqwest::StatusCode::OK, "{}", response.text().await?);
    }
    body["recordLiveRun"]["liveRun"]["checkout"] = json!(" ");
    assert!(change.json(&body).send().await?.status().is_client_error());
    Ok(())
}

#[tokio::test]
async fn supervised_task_feed_preserves_request_identity_deadline_and_clears() -> anyhow::Result<()> {
    let (fixture, change) = supervised_task().await?;
    let expires = chrono::Utc::now().timestamp_millis() + 30_000;
    for body in [
        json!({"requestPermission":{"epoch":"1","session":"worker","toolCall":"call","requestId":"first",
            "expiresAtMs":expires.to_string(),"options":[{"optionId":"allow","kind":"allow_once","label":"Allow once"}]}}),
        json!({"answerPermission":{"epoch":"1","session":"worker","toolCall":"call","requestId":"first","optionId":"allow"}}),
        json!({"clearPermission":{"epoch":"1","session":"worker","toolCall":"call","requestId":"first"}}),
        json!({"recordLiveRun":{"epoch":"1","session":"worker","liveRun":{"agent":"agent","liveness":"running","checkout":"work"}}}),
        json!({"clearLiveRun":{"epoch":"1","session":"worker"}}),
    ] {
        change
            .try_clone()
            .unwrap()
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
    }
    let feed: Value = reqwest::Client::new()
        .get(format!("{}/events?channel=dev%2Ftasks&last=5", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let events = feed["events"].as_array().unwrap();
    let kinds: Vec<_> = events.iter().map(|event| event["type"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        [
            "task.permission_requested",
            "task.permission_answered",
            "task.permission_cleared",
            "task.live_run_recorded",
            "task.live_run_cleared"
        ]
    );
    for event in &events[..3] {
        assert_eq!(event["payload"]["request_id"], "first");
    }
    for event in &events[..2] {
        assert_eq!(event["payload"]["expires_at_ms"], expires);
    }
    assert!(events[2]["payload"].get("expires_at_ms").is_none());
    assert_eq!(events[3]["payload"]["checkout"], "work");
    Ok(())
}
