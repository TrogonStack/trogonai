use super::vercel_schemas_tests::Fixture;
use anyhow::Context;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

async fn register(http: &Client, mount: &str, token: &str, key: &str) -> anyhow::Result<()> {
    http.post(format!("{mount}/watchers"))
        .bearer_auth(token)
        .json(&json!({"watch":{},"sync":[{"key":key,"platform":"slack"}]}))
        .send()
        .await?
        .error_for_status()?;
    Ok(())
}

#[tokio::test]
async fn slack_text_replies_require_the_live_linked_root_and_keep_idempotent_provenance() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let http = Client::new();
    let mount = &fixture.mount;
    let owner = &fixture.auth.owner;
    let machine = fixture.auth.machine_credential();
    let channel = "support/slack-replies";
    let key = "slack-replies-test";
    let external_channel = format!("{key}:C0123ABC");
    let external_thread = format!("{external_channel}:1730000000.000001");
    let origin = mount.strip_suffix("/compat/vercel").context("native origin")?;
    let mutate_url = format!("{origin}/v1alpha1/boards/{}:mutate", fixture.board);
    let mutate = async |body: Value| {
        http.post(&mutate_url)
            .bearer_auth(owner)
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        anyhow::Ok(())
    };
    mutate(json!({"createChannel":channel})).await?;
    for (id, grantee, permissions) in [
        (
            "reply-manager",
            json!({"person":"owner"}),
            vec!["PERMISSION_READ", "PERMISSION_POST", "PERMISSION_MANAGE"],
        ),
        (
            "reply-connector",
            json!({"workload":"machine"}),
            vec!["PERMISSION_READ", "PERMISSION_POST"],
        ),
        (
            "reply-person",
            json!({"person":"observer"}),
            vec!["PERMISSION_READ", "PERMISSION_POST"],
        ),
    ] {
        mutate(json!({"grant":{"id":id,"pattern":channel,"grantee":grantee,
            "permissions":permissions}}))
        .await?;
    }
    let sync = |enabled| {
        json!({"setConnectorSync":{
            "channel":channel,"workloadId":"machine","key":key,"enabled":enabled
        }})
    };
    mutate(sync(true)).await?;
    register(&http, mount, &machine, key).await?;
    let imports = format!("{mount}/sync/imports");
    let post = async |token: &str, body: &Value| http.post(&imports).bearer_auth(token).json(body).send().await;
    let root_input = json!({
        "op":"post","channel":channel,"from":key,"id":"reply-root-event",
        "source":{"key":key,"channel":external_channel,"thread":external_thread},
        "text":"Imported Slack root","noSync":false,"labels":{},
        "author":{"id":format!("{key}:user:U0123ABC"),"handle":"ada","name":"Ada",
            "avatar":null,"isBot":false},
        "origin":{"channel":external_channel,"thread":external_thread,
            "message":"1730000000.000001","subthread":null,"context":null}
    });
    let imported: Value = post(&machine, &root_input).await?.error_for_status()?.json().await?;
    let root = imported["message"].as_str().context("imported root")?;
    let mut reply = root_input.clone();
    reply.as_object_mut().unwrap().remove("channel");
    reply.as_object_mut().unwrap().remove("labels");
    reply["re"] = json!(root);
    reply["id"] = json!("slack-reply-event");
    reply["text"] = json!("A Slack reply from another author");
    reply["author"] = json!({"id":format!("{key}:user:U0456DEF"),"handle":"bill",
        "name":"Bill","avatar":null,"isBot":false});
    reply["origin"]["message"] = json!("1730000000.000002");
    reply["noSync"] = json!(true);
    let (first, concurrent) = tokio::try_join!(post(&machine, &reply), post(&machine, &reply))?;
    assert_eq!(
        first.status(),
        StatusCode::OK,
        "stock re must select a Slack reply import"
    );
    let first: Value = first.json().await?;
    let concurrent: Value = concurrent.error_for_status()?.json().await?;
    assert_eq!(first, concurrent);
    let reply_id = first["message"].as_str().context("imported reply")?;
    assert_ne!(reply_id, root);
    let read_reply: Value = http
        .get(format!("{mount}/messages/{reply_id}"))
        .bearer_auth(&machine)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let message = read_reply["replies"]
        .as_array()
        .context("thread replies")?
        .iter()
        .find(|message| message["id"] == reply_id)
        .context("imported reply in thread view")?;
    assert_eq!(message["thread"], root);
    assert_eq!(message["text"], reply["text"]);
    assert_eq!(message["by"]["principal"], "machine");
    assert_eq!(message["by"]["profile"], reply["author"]["id"]);
    assert_eq!(message["by"]["actor"], format!("machine+{key}:user:U0456DEF"));
    assert_eq!(message["from"], key);
    assert_eq!(message["origin"], reply["origin"]);
    assert_eq!(message["noSync"], true);
    let find_reply: Value = http
        .get(format!("{mount}/sync/find"))
        .bearer_auth(&machine)
        .query(&[("thread", external_thread.as_str()), ("message", "1730000000.000002")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(find_reply, json!({"thread":root,"message":reply_id}));
    let mut retry = reply.clone();
    retry["origin"] = Value::Null;
    let repeated: Value = post(&machine, &retry).await?.error_for_status()?.json().await?;
    assert_eq!(repeated, first);
    let mut changed = reply.clone();
    changed["channel"] = json!("support/not-linked");
    changed["id"] = json!("reply-wrong-board-channel");
    assert_eq!(post(&machine, &changed).await?.status(), StatusCode::FORBIDDEN);
    changed = reply.clone();
    changed["labels"] = json!({"priority":"high"});
    changed["id"] = json!("reply-unsupported-labels");
    assert_eq!(post(&machine, &changed).await?.status(), StatusCode::CONFLICT);
    changed = retry.clone();
    changed["text"] = json!("Different content for the same reply event");
    assert_eq!(post(&machine, &changed).await?.status(), StatusCode::OK);
    changed = reply.clone();
    changed["source"]["thread"] = json!(format!("{external_channel}:1730000000.000009"));
    changed["origin"]["thread"] = changed["source"]["thread"].clone();
    changed["id"] = json!("reply-wrong-source-thread");
    assert_eq!(post(&machine, &changed).await?.status(), StatusCode::FORBIDDEN);
    changed = reply.clone();
    changed["source"]["channel"] = json!(format!("{key}:C0999ABC"));
    changed["id"] = json!("reply-wrong-source-channel");
    assert_eq!(post(&machine, &changed).await?.status(), StatusCode::BAD_REQUEST);
    changed = reply.clone();
    changed["author"]["id"] = json!("another-key:user:U0456DEF");
    changed["id"] = json!("reply-wrong-author-namespace");
    assert_eq!(post(&machine, &changed).await?.status(), StatusCode::FORBIDDEN);
    assert_eq!(post(owner, &reply).await?.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        post(&fixture.auth.observer, &reply).await?.status(),
        StatusCode::FORBIDDEN
    );
    let ordinary: Value = http
        .post(format!("{mount}/messages"))
        .bearer_auth(owner)
        .json(&json!({"channel":channel,"text":"Unlinked local root"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    changed = reply.clone();
    changed["re"] = ordinary["message"]["id"].clone();
    changed["id"] = json!("reply-unrelated-root");
    assert_eq!(post(&machine, &changed).await?.status(), StatusCode::FORBIDDEN);
    for (id, no_sync) in [("local-only-board-reply", true), ("ordinary-board-reply", false)] {
        let local: Value = http
            .post(format!("{mount}/messages"))
            .bearer_auth(owner)
            .json(&json!({"re":root,"id":id,"text":id,"noSync":no_sync}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(local["message"]["noSync"], no_sync);
    }
    mutate(sync(false)).await?;
    assert_eq!(post(&machine, &reply).await?.status(), StatusCode::FORBIDDEN);
    mutate(sync(true)).await?;
    let collaboration = async |action| {
        fixture
            .store
            .thread(
                &fixture.board,
                &board_domain::thread::ThreadCommand {
                    actor_profile: None,
                    actor_is_workload: false,
                    can_write_locked: true,
                    thread_id: root.into(),
                    actor: "owner".into(),
                    idempotency_key: None,
                    action: board_domain::thread::ThreadAction::Collaborate(action),
                },
            )
            .await?;
        anyhow::Ok(())
    };
    collaboration(board_domain::thread::ConversationAction {
        action: Some(trogonai_board_threads_proto::threads::ConversationActionCase::Lock(
            Box::new(trogonai_board_threads_proto::threads::v1::ConversationLock { reason: None }),
        )),
    })
    .await?;
    assert_eq!(post(&machine, &reply).await?.status(), StatusCode::OK);
    changed = reply.clone();
    changed["id"] = json!("reply-after-lock");
    assert_eq!(post(&machine, &changed).await?.status(), StatusCode::FORBIDDEN);
    collaboration(board_domain::thread::ConversationAction {
        action: Some(trogonai_board_threads_proto::threads::ConversationActionCase::Unlock(
            Box::default(),
        )),
    })
    .await?;
    http.post(format!("{mount}/messages/{root}/delete"))
        .bearer_auth(&machine)
        .json(&json!({}))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(post(&machine, &reply).await?.status(), StatusCode::OK);
    changed["id"] = json!("reply-after-delete");
    assert_eq!(post(&machine, &changed).await?.status(), StatusCode::NOT_FOUND);
    let hidden: Value = http
        .get(format!("{mount}/sync/find"))
        .bearer_auth(&machine)
        .query(&[("thread", external_thread.as_str()), ("message", "1730000000.000002")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(hidden, json!({"thread":null,"message":null}));
    Ok(())
}

#[tokio::test]
async fn slack_text_root_import_keeps_origin_actor_and_exact_connector_authority() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let http = Client::new();
    let mount = &fixture.mount;
    let owner = &fixture.auth.owner;
    let machine = fixture.auth.machine_credential();
    let other = fixture.auth.project_credential("preview");
    let channel = "support/slack";
    let sibling = "support/slack-other";
    let key = "slack-test-workspace";
    let slack_channel = format!("{key}:C0123ABC");
    let slack_thread = format!("{slack_channel}:1730000000.000001");
    let slack_user = format!("{key}:user:U0123ABC");
    let native_origin = mount.strip_suffix("/compat/vercel").context("native origin")?;
    let mutate_url = format!("{native_origin}/v1alpha1/boards/{}:mutate", fixture.board);
    let mutate = async |body: Value| {
        http.post(&mutate_url)
            .bearer_auth(owner)
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        anyhow::Ok(())
    };
    for path in [channel, sibling] {
        mutate(json!({"createChannel":path})).await?;
    }
    mutate(json!({"grant":{
        "id":"slack-owner-exact-manager", "pattern":channel,
        "grantee":{"person":"owner"},
        "permissions":["PERMISSION_READ","PERMISSION_POST","PERMISSION_LABEL","PERMISSION_MANAGE"]
    }}))
    .await?;
    for (id, path, grantee) in [
        ("slack-machine", channel, json!({"workload":"machine"})),
        ("slack-machine-sibling", sibling, json!({"workload":"machine"})),
        (
            "slack-unrelated-workload",
            channel,
            json!({"workload":"vercel:project:prj_boardconformance:preview"}),
        ),
        ("slack-person", channel, json!({"person":"observer"})),
    ] {
        mutate(json!({"grant":{
            "id":id, "pattern":path, "grantee":grantee,
            "permissions":["PERMISSION_READ","PERMISSION_POST"]
        }}))
        .await?;
    }
    let sync = |enabled| {
        json!({"setConnectorSync":{
            "channel":channel, "workloadId":"machine", "key":key, "enabled":enabled
        }})
    };
    mutate(sync(true)).await?;
    register(&http, mount, &machine, key).await?;
    let imports = format!("{mount}/sync/imports");
    let import = json!({
        "op":"post", "channel":channel, "from":key, "noSync":false,
        "text":"A synthetic Slack root message", "id":"slack-root-event-1",
        "source":{"key":key,"channel":slack_channel,"thread":slack_thread},
        "author":{
            "id":slack_user, "handle":"ada", "name":"Ada",
            "avatar":null, "isBot":false
        },
        "origin":{
            "channel":slack_channel, "thread":slack_thread,
            "message":"1730000000.000001", "subthread":null, "context":null
        }
    });
    let narrowed = http
        .post(&imports)
        .bearer_auth(&machine)
        .header("x-board-can", format!("{channel}=read,post"))
        .json(&import)
        .send()
        .await?;
    assert_eq!(narrowed.status(), StatusCode::FORBIDDEN);
    let post = async |token: &str, body: &Value| http.post(&imports).bearer_auth(token).json(body).send().await;
    let (first, concurrent) = tokio::try_join!(post(&machine, &import), post(&machine, &import))?;
    let result: Value = first.error_for_status()?.json().await?;
    let concurrent: Value = concurrent.error_for_status()?.json().await?;
    assert_eq!(concurrent, result);
    let id = result["message"].as_str().context("imported message ID")?;
    let thread: Value = http
        .get(format!("{mount}/messages/{id}"))
        .bearer_auth(&machine)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let message = &thread["message"];
    assert_eq!(message["text"], import["text"]);
    assert_eq!(message["by"]["actor"], format!("machine+{slack_user}"));
    assert_eq!(message["by"]["principal"], "machine");
    assert_eq!(message["by"]["profile"], slack_user);
    assert_eq!(message["author"]["name"], "Ada");
    assert!(message["author"].get("via").is_some());
    assert_eq!(message["from"], key);
    assert_eq!(message["origin"], import["origin"]);
    assert_eq!(message["noSync"], false);

    let found: Value = http
        .get(format!("{mount}/sync/find"))
        .bearer_auth(&machine)
        .query(&[("thread", slack_thread.as_str()), ("message", "1730000000.000001")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(found["message"], id);
    assert!(found["thread"].is_string());

    let mut retry = import.clone();
    retry["origin"] = Value::Null;
    let repeated: Value = post(&machine, &retry).await?.error_for_status()?.json().await?;
    assert_eq!(repeated["message"], id);
    let mut changed_retry = retry.clone();
    changed_retry["text"] = json!("Different content under the same Slack event ID");
    assert_eq!(post(&machine, &changed_retry).await?.status(), StatusCode::OK);
    changed_retry = retry.clone();
    changed_retry["source"]["thread"] = json!(format!("{slack_channel}:1730000000.000003"));
    assert_eq!(post(&machine, &changed_retry).await?.status(), StatusCode::OK);
    retry["origin"] = import["origin"].clone();
    retry["origin"]["message"] = json!("1730000000.000002");
    retry["id"] = json!("slack-root-event-collision");
    let collision = post(&machine, &retry).await?;
    assert_eq!(collision.status(), StatusCode::CONFLICT);
    assert_eq!(collision.json::<Value>().await?["error"]["code"], "already_synced");
    let mut local_only = import.clone();
    let local_stamp = "1730000000.000004";
    let local_thread = format!("{slack_channel}:{local_stamp}");
    local_only["id"] = json!("slack-board-only-event");
    local_only["noSync"] = json!(true);
    local_only["source"]["thread"] = json!(local_thread);
    local_only["origin"]["thread"] = json!(local_thread);
    local_only["origin"]["message"] = json!(local_stamp);
    let local_result: Value = post(&machine, &local_only).await?.error_for_status()?.json().await?;
    let local_id = local_result["message"].as_str().context("Board-only message ID")?;
    let local_view: Value = http
        .get(format!("{mount}/messages/{local_id}"))
        .bearer_auth(&machine)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(local_view["message"]["noSync"], true);

    let mut mismatched = import.clone();
    mismatched["channel"] = json!(sibling);
    mismatched["id"] = json!("slack-wrong-channel");
    assert_eq!(post(&machine, &mismatched).await?.status(), StatusCode::FORBIDDEN);
    mismatched = import.clone();
    mismatched["from"] = json!("slack-other-workspace");
    mismatched["id"] = json!("slack-wrong-key");
    assert_eq!(post(&machine, &mismatched).await?.status(), StatusCode::FORBIDDEN);
    for (index, token) in [owner.as_str(), fixture.auth.observer.as_str(), other.as_str()]
        .into_iter()
        .enumerate()
    {
        let mut wrong_caller = import.clone();
        wrong_caller["id"] = json!(format!("slack-wrong-caller-{index}"));
        assert_eq!(post(token, &wrong_caller).await?.status(), StatusCode::FORBIDDEN);
    }
    let tasks = format!("{mount}/tasks");
    http.post(&tasks)
        .bearer_auth(owner)
        .json(&json!({"re":id}))
        .send()
        .await?
        .error_for_status()?;
    let claim: Value = http
        .post(format!("{tasks}/{id}/claim"))
        .bearer_auth(owner)
        .json(&json!({"lease":60}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let edit = json!({
        "op":"edit", "from":key, "author":import["author"],
        "origin":{"thread":slack_thread,"message":"1730000000.000001"},
        "text":"Edited in Slack"
    });
    let edited = post(&machine, &edit).await?;
    assert_eq!(edited.status(), StatusCode::OK, "{}", edited.text().await?);
    assert_eq!(edited.json::<Value>().await?["message"], id);
    let read = async || -> anyhow::Result<Value> {
        Ok(http
            .get(format!("{mount}/messages/{id}"))
            .bearer_auth(owner)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    let held = read().await?;
    assert_eq!(held["message"]["text"], edit["text"]);
    assert_eq!(held["message"]["origin"], import["origin"]);
    assert_eq!(held["message"]["task"]["state"], "blocked");
    assert_eq!(held["message"]["task"]["blocked"]["kind"], "edited");
    let stale = http
        .post(format!("{tasks}/{id}/complete"))
        .bearer_auth(owner)
        .json(&json!({"epoch":claim["claim"]["epoch"],"token":claim["claim"]["token"]}))
        .send()
        .await?;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(stale.json::<Value>().await?["error"]["code"], "claim_lost");
    let ready: Value = http
        .post(format!("{tasks}/{id}/unblock"))
        .bearer_auth(owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(ready["task"]["task"]["state"], "ready");
    http.post(format!("{tasks}/{id}/claim"))
        .bearer_auth(owner)
        .json(&json!({"lease":60}))
        .send()
        .await?
        .error_for_status()?;
    let before_retry = read().await?;
    let mut replay = edit.clone();
    replay["source"] = import["source"].clone();
    assert_eq!(post(&machine, &replay).await?.status(), StatusCode::OK);
    assert_eq!(read().await?, before_retry);
    let mut wrong = edit.clone();
    wrong["origin"]["message"] = json!("1730000000.999999");
    assert_eq!(post(&machine, &wrong).await?.status(), StatusCode::OK);
    wrong = edit.clone();
    wrong["author"]["id"] = json!(format!("{key}:user:U0999ABC"));
    wrong["text"] = json!("Unauthorized edit");
    assert_eq!(post(&machine, &wrong).await?.status(), StatusCode::OK);
    mutate(sync(false)).await?;
    let mut revoked_edit = edit.clone();
    revoked_edit["text"] = json!("Revoked connector edit");
    assert_eq!(post(&machine, &revoked_edit).await?.status(), StatusCode::FORBIDDEN);
    assert_eq!(read().await?["message"]["text"], "Unauthorized edit");
    let mut revoked = import.clone();
    revoked["id"] = json!("slack-after-opt-out");
    assert_eq!(post(&machine, &revoked).await?.status(), StatusCode::FORBIDDEN);
    assert_eq!(post(&machine, &import).await?.status(), StatusCode::FORBIDDEN);
    let hidden: Value = http
        .get(format!("{mount}/sync/find"))
        .bearer_auth(&machine)
        .query(&[("thread", slack_thread.as_str())])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(hidden, json!({"thread":null,"message":null}));
    Ok(())
}
