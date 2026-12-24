use anyhow::Context;
use reqwest::StatusCode;
use serde_json::{Value, json};

use super::{CHANNEL, Connector, KEY, author, generic_post};

struct Imported {
    connector: Connector,
    root: String,
}

impl Imported {
    async fn start() -> anyhow::Result<Self> {
        let connector = Box::pin(Connector::start()).await?;
        connector
            .register(&connector.token, KEY, "another-provider")
            .send()
            .await?
            .error_for_status()?;
        let imported: Value = connector
            .import(&generic_post())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let root = imported["message"].as_str().context("imported root")?.into();
        Ok(Self { connector, root })
    }

    fn change(&self, operation: &str) -> Value {
        json!({"op":operation,"from":KEY,"author":author("author-person", "External author"),
            "origin":{"thread":format!("{KEY}:workspace/project:discussion"),"message":"comment/one"}})
    }

    async fn apply(&self, body: &Value) -> anyhow::Result<Value> {
        let response = self.connector.import(body).send().await?;
        let status = response.status();
        let result: Value = response.json().await?;
        assert_eq!(status, StatusCode::OK, "generic {} change: {result}", body["op"]);
        assert_eq!(result["message"], self.root);
        Ok(result)
    }

    async fn read(&self) -> anyhow::Result<Value> {
        Ok(self.connector.read(&format!("/messages/{}", self.root)).await?["message"].clone())
    }

    async fn cursor(&self) -> anyhow::Result<String> {
        self.connector.read(&format!("/events?re={}", self.root)).await?["cursor"]
            .as_str()
            .map(str::to_owned)
            .context("event cursor")
    }

    async fn events(&self, after: &str) -> anyhow::Result<Vec<Value>> {
        let value: Value = self
            .connector
            .http
            .get(format!("{}/events", self.connector.fixture.mount))
            .bearer_auth(&self.connector.token)
            .query(&[("re", self.root.as_str()), ("after", after)])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(value["events"].as_array().context("events")?.clone())
    }
}

#[tokio::test]
async fn generic_edits_keep_provenance_and_hold_another_owners_claim() -> anyhow::Result<()> {
    let imported = Imported::start().await?;
    let connector = &imported.connector;
    connector
        .mutate(
            json!({"grant":{"id":"task-owner","pattern":CHANNEL,"grantee":{"person":"owner"},
        "permissions":["PERMISSION_READ","PERMISSION_POST","PERMISSION_LABEL","PERMISSION_MANAGE"]}}),
        )
        .await?;
    connector
        .http
        .post(format!("{}/tasks", connector.fixture.mount))
        .bearer_auth(&connector.fixture.auth.owner)
        .json(&json!({"re":imported.root}))
        .send()
        .await?
        .error_for_status()?;
    let claim: Value = connector
        .http
        .post(format!("{}/tasks/{}/claim", connector.fixture.mount, imported.root))
        .bearer_auth(&connector.fixture.auth.owner)
        .json(&json!({"lease":60}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let before = imported.read().await?;
    let cursor = imported.cursor().await?;
    let mut body = imported.change("edit");
    body["text"] = json!(format!("Edited @[{KEY}:user:edited-person]"));
    body["mentioned"] = json!([author("edited-person", "Edited mention")]);
    body["revision"] = before["revision"].clone();
    imported.apply(&body).await?;
    let after = imported.read().await?;
    assert_eq!(after["text"], format!("Edited @[machine+{KEY}:user:edited-person]"));
    assert_eq!(after["origin"], before["origin"]);
    assert_eq!(after["by"], before["by"]);
    assert_eq!(after["task"]["state"], "blocked");
    assert_eq!(after["task"]["blocked"]["kind"], "edited");
    let stale = connector
        .http
        .post(format!("{}/tasks/{}/complete", connector.fixture.mount, imported.root))
        .bearer_auth(&connector.fixture.auth.owner)
        .json(&json!({"epoch":claim["claim"]["epoch"],"token":claim["claim"]["token"]}))
        .send()
        .await?;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(stale.json::<Value>().await?["error"]["code"], "claim_lost");
    let events = imported.events(&cursor).await?;
    let edited = events
        .iter()
        .find(|event| event["type"] == "message.edited")
        .context("edit event")?;
    assert_eq!(edited["payload"]["from"], KEY);
    assert_eq!(edited["payload"]["text"], after["text"]);
    assert_eq!(connector.import(&body).send().await?.status(), StatusCode::CONFLICT);
    Ok(())
}

#[tokio::test]
async fn generic_reactions_preserve_reactor_and_event_origin_without_native_react_role() -> anyhow::Result<()> {
    let imported = Imported::start().await?;
    let before = imported.read().await?;
    let cursor = imported.cursor().await?;
    let mut body = imported.change("react");
    body["author"] = author("reactor-person", "Reactor");
    body["emoji"] = json!("rocket");
    imported.apply(&body).await?;
    let after = imported.read().await?;
    assert_eq!(
        after["reactions"]["rocket"],
        json!([format!("machine+{KEY}:user:reactor-person")])
    );
    assert_eq!(after["revision"], before["revision"]);
    assert_eq!(after["by"], before["by"]);
    let events = imported.events(&cursor).await?;
    let reaction = events
        .iter()
        .find(|event| event["type"] == "reaction.added")
        .context("reaction event")?;
    assert_eq!(reaction["payload"]["from"], KEY);
    assert_eq!(reaction["payload"]["by"]["profile"], body["author"]["id"]);
    body["remove"] = json!(true);
    imported.apply(&body).await?;
    assert!(imported.read().await?["reactions"].get("rocket").is_none());
    Ok(())
}

#[tokio::test]
async fn generic_labels_compare_and_swap_without_native_label_role() -> anyhow::Result<()> {
    let imported = Imported::start().await?;
    let before = imported.read().await?;
    let mut body = imported.change("labels");
    body["set"] = json!({"priority":"high"});
    body["unset"] = json!(["source"]);
    body["if"] = json!({"priority":null,"source":"generic-provider"});
    imported.apply(&body).await?;
    let after = imported.read().await?;
    assert_eq!(after["labels"], json!({"priority":"high"}));
    assert_eq!(after["revision"], before["revision"]);
    body["set"] = json!({"priority":"low"});
    let conflict = imported.connector.import(&body).send().await?;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert_eq!(conflict.json::<Value>().await?["error"]["code"], "label_conflict");
    assert_eq!(imported.read().await?["labels"]["priority"], "high");
    Ok(())
}

#[tokio::test]
async fn generic_links_refresh_the_view_and_feed_without_changing_content_revision() -> anyhow::Result<()> {
    let imported = Imported::start().await?;
    let before = imported.read().await?;
    let cursor = imported.cursor().await?;
    let mut body = imported.change("links");
    body["links"] = json!([{"url":"https://example.invalid/discussion","message":null,
        "snapshot":{"author":"Linked author","text":"External preview","createdAt":null,
            "files":[{"name":"source.txt","url":null}]},"unavailable":null}]);
    imported.apply(&body).await?;
    let after = imported.read().await?;
    assert_eq!(after["links"], body["links"]);
    assert_eq!(after["revision"], before["revision"]);
    let events = imported.events(&cursor).await?;
    let linked = events
        .iter()
        .find(|event| event["type"] == "message.linked")
        .context("linked event")?;
    assert_eq!(linked["payload"]["links"], body["links"]);
    assert_eq!(linked["payload"]["from"], KEY);
    Ok(())
}

#[tokio::test]
async fn generic_delete_accepts_the_connector_system_actor_and_keeps_tombstone_provenance_private() -> anyhow::Result<()>
{
    let imported = Imported::start().await?;
    let cursor = imported.cursor().await?;
    let mut body = imported.change("delete");
    body["author"] = json!({"id":format!("{KEY}:system"),"handle":"system","name":"System","avatar":null,"isBot":true});
    imported.apply(&body).await?;
    imported.apply(&body).await?;
    let events = imported.events(&cursor).await?;
    let deleted = events
        .iter()
        .find(|event| event["type"] == "message.deleted")
        .context("delete event")?;
    assert_eq!(deleted["payload"]["from"], KEY);
    assert_eq!(deleted["payload"]["by"]["profile"], format!("{KEY}:system"));
    let found: Value = imported
        .connector
        .http
        .get(format!("{}/sync/find", imported.connector.fixture.mount))
        .bearer_auth(&imported.connector.token)
        .query(&[
            ("thread", format!("{KEY}:workspace/project:discussion")),
            ("message", "comment/one".into()),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(found, json!({"thread":null,"message":null}));
    let mut missing = body.clone();
    missing["origin"]["message"] = json!("never-imported");
    let missing: Value = imported
        .connector
        .import(&missing)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(missing["message"].is_null());
    Ok(())
}
