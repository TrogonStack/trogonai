use anyhow::Context;
use reqwest::StatusCode;
use serde_json::{Value, json};

use super::{CHANNEL, Connector, KEY};

fn slack_author(id: &str, name: &str) -> Value {
    json!({"id":format!("{KEY}:user:{id}"),"handle":id,"name":name,"avatar":null,"isBot":false})
}

fn plain_post(id: &str, stamp: &str) -> Value {
    let source = format!("{KEY}:C0123ABC");
    let thread = format!("{source}:{stamp}");
    json!({"op":"post","from":KEY,"channel":CHANNEL,"id":id,"text":"Plain legacy Slack root","noSync":false,
        "author":slack_author("U0123ABC", "Slack sender"),"source":{"key":KEY,"channel":source,"thread":thread},
        "origin":{"channel":source,"thread":thread,"message":stamp,"subthread":null,"context":null}})
}

async fn registered() -> anyhow::Result<Connector> {
    let connector = Box::pin(Connector::start()).await?;
    connector
        .register(&connector.token, KEY, "slack")
        .send()
        .await?
        .error_for_status()?;
    Ok(connector)
}

async fn rich_post(connector: &Connector, id: &str, stamp: &str) -> anyhow::Result<Value> {
    let uploaded: Value = connector
        .http
        .post(format!("{}/attachments", connector.fixture.mount))
        .bearer_auth(&connector.token)
        .header("content-type", "text/plain")
        .header("x-board-filename", "slack.txt")
        .body("Slack imported file")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let attachment = uploaded["attachment"]["id"]
        .as_str()
        .context("uploaded Slack attachment")?;
    let mut input = plain_post(id, stamp);
    input["text"] = json!(format!("Rich Slack post @[{KEY}:user:U0456DEF]"));
    input["labels"] = json!({"priority":"high"});
    input["mentioned"] = json!([
        slack_author("U0456DEF", "Slack mention"),
        slack_author("U0999ZZZ", "Unmentioned Slack user")
    ]);
    input["attachments"] = json!([attachment]);
    input["links"] =
        json!([{"url":"https://example.invalid/slack-post","message":null,"snapshot":null,"unavailable":null}]);
    input["origin"]["subthread"] = json!(format!(
        "{}:review",
        input["origin"]["thread"].as_str().context("source thread")?
    ));
    input["origin"]["context"] = json!("Slack source context");
    Ok(input)
}

fn assert_rich(message: &Value, input: &Value) {
    assert_eq!(
        message["text"],
        format!("Rich Slack post @[machine+{KEY}:user:U0456DEF]")
    );
    assert_eq!(message["labels"]["priority"], "high");
    assert_eq!(message["attachments"][0]["id"], input["attachments"][0]);
    assert_eq!(message["links"][0]["url"], "https://example.invalid/slack-post");
    assert_eq!(message["origin"], input["origin"]);
    assert_eq!(message["from"], KEY);
}

#[tokio::test]
async fn registered_slack_posts_preserve_labels_mentions_files_links_and_source_metadata() -> anyhow::Result<()> {
    let connector = registered().await?;
    let input = rich_post(&connector, "rich-slack-root", "1730000000.000001").await?;
    let imported = connector.import(&input).send().await?;
    let status = imported.status();
    let imported: Value = imported.json().await?;
    assert_eq!(status, StatusCode::OK, "registered Slack rich post: {imported}");
    let root = imported["message"].as_str().context("rich Slack root")?;
    let read = connector.read(&format!("/messages/{root}")).await?;
    assert_rich(&read["message"], &input);
    let attachment = input["attachments"][0].as_str().context("attachment")?;
    let bytes = connector
        .http
        .get(format!("{}/attachments/{attachment}", connector.fixture.mount))
        .bearer_auth(&connector.token)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    assert_eq!(bytes.as_ref(), b"Slack imported file");
    let actors = connector.read("/actors").await?;
    let actors = actors["actors"].as_array().context("Slack actor directory")?;
    assert!(
        actors
            .iter()
            .any(|actor| actor["id"] == format!("machine+{KEY}:user:U0456DEF") && actor["name"] == "Slack mention")
    );
    assert!(
        !actors
            .iter()
            .any(|actor| actor["id"] == format!("machine+{KEY}:user:U0999ZZZ"))
    );
    connector.opt_in(false).await?;
    assert_eq!(connector.import(&input).send().await?.status(), StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn registered_slack_rich_replies_keep_the_existing_legacy_root_and_its_metadata() -> anyhow::Result<()> {
    let connector = registered().await?;
    let plain = plain_post("legacy-slack-root-for-rich-reply", "1730000000.000001");
    let imported: Value = connector
        .import(&plain)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let root = imported["message"].as_str().context("legacy root")?;
    let mut input = rich_post(&connector, "rich-slack-reply", "1730000000.000001").await?;
    input.as_object_mut().context("rich reply")?.remove("channel");
    input["re"] = json!(root);
    input["origin"]["message"] = json!("1730000000.000002");
    let reply = connector.import(&input).send().await?;
    let status = reply.status();
    let reply: Value = reply.json().await?;
    assert_eq!(status, StatusCode::OK, "rich reply in retained Slack thread: {reply}");
    let reply = reply["message"].as_str().context("rich reply")?;
    let read = connector.read(&format!("/messages/{root}")).await?;
    let replies = read["replies"].as_array().context("retained thread replies")?;
    let message = replies
        .iter()
        .find(|message| message["id"] == reply)
        .context("rich reply in legacy thread")?;
    assert_rich(message, &input);
    assert_eq!(message["thread"], root);
    assert_eq!(read["message"]["origin"], plain["origin"]);
    let state = connector
        .fixture
        .store
        .thread_state(&connector.fixture.board, root)
        .await?;
    assert!(state.root().context("retained root")?.sync_import.is_set());
    Ok(())
}

#[tokio::test]
async fn registered_slack_edits_use_wire_revisions_and_preserve_new_mention_profiles_on_legacy_roots()
-> anyhow::Result<()> {
    let connector = registered().await?;
    let plain = plain_post("legacy-slack-root-for-rich-edit", "1730000000.000001");
    let imported: Value = connector
        .import(&plain)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let root = imported["message"].as_str().context("legacy edit root")?;
    let before = connector.read(&format!("/messages/{root}")).await?;
    let input = json!({"op":"edit","from":KEY,"author":slack_author("U0123ABC", "Slack sender"),
        "source":plain["source"],"origin":{"thread":plain["origin"]["thread"],"message":"1730000000.000001"},
        "revision":before["message"]["revision"],"text":format!("Edited @[{KEY}:user:U0777ZZZ]"),
        "mentioned":[slack_author("U0777ZZZ", "New Slack edit mention")]});
    let edited = connector.import(&input).send().await?;
    let status = edited.status();
    let edited: Value = edited.json().await?;
    assert_eq!(status, StatusCode::OK, "registered Slack rich edit: {edited}");
    assert_eq!(edited["message"], root);
    let after = connector.read(&format!("/messages/{root}")).await?;
    assert_eq!(after["message"]["by"], before["message"]["by"]);
    assert_eq!(
        after["message"]["text"],
        format!("Edited @[machine+{KEY}:user:U0777ZZZ]")
    );
    assert_eq!(after["message"]["origin"], plain["origin"]);
    let actors = connector.read("/actors").await?;
    assert!(
        actors["actors"]
            .as_array()
            .context("Slack edit actors")?
            .iter()
            .any(|actor| actor["id"] == format!("machine+{KEY}:user:U0777ZZZ")
                && actor["name"] == "New Slack edit mention")
    );
    assert_eq!(connector.import(&input).send().await?.status(), StatusCode::CONFLICT);
    Ok(())
}

#[tokio::test]
async fn registered_slack_null_origin_posts_distinguish_fresh_callbacks_from_legacy_retries() -> anyhow::Result<()> {
    let connector = registered().await?;
    let plain = plain_post("legacy-slack-null-retry", "1730000000.000001");
    let imported: Value = connector
        .import(&plain)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let root = imported["message"].as_str().context("legacy retry root")?;
    let mut retry = plain.clone();
    retry["origin"] = Value::Null;
    let repeated: Value = connector
        .import(&retry)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(repeated["message"], root);
    let mut callback = retry;
    callback["id"] = json!("fresh-slack-null-origin-callback");
    callback["text"] = json!("Fresh callback with its source key");
    let written = connector.import(&callback).send().await?;
    let status = written.status();
    let written: Value = written.json().await?;
    assert_eq!(status, StatusCode::OK, "fresh null-origin Slack callback: {written}");
    let callback = written["message"].as_str().context("fresh callback")?;
    assert_ne!(callback, root);
    let read = connector.read(&format!("/messages/{callback}")).await?;
    assert!(read["message"]["origin"].is_null());
    assert_eq!(read["message"]["from"], KEY);
    let state = connector
        .fixture
        .store
        .thread_state(&connector.fixture.board, root)
        .await?;
    assert!(state.root().context("old root")?.sync_import.is_set());
    Ok(())
}
