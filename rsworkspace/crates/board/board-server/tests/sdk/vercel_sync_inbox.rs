use super::vercel_schemas_tests::Fixture;
use anyhow::Context;
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde_json::{Value, json};

const CHANNEL: &str = "support/slack-inbox";
const KEY: &str = "slack-inbox-fixture";
const EXTERNAL_CHANNEL: &str = "slack-inbox-fixture:C0123ABC";
const EXTERNAL_THREAD: &str = "slack-inbox-fixture:C0123ABC:1730000000.000001";

struct InboxFixture {
    fixture: Fixture,
    http: Client,
    machine: String,
    mutate_url: String,
    inbox: String,
}

impl InboxFixture {
    async fn start() -> anyhow::Result<Self> {
        let fixture = Fixture::start().await?;
        let origin = fixture.mount.strip_suffix("/compat/vercel").context("native origin")?;
        let inbox = Self {
            machine: fixture.auth.machine_credential(),
            mutate_url: format!("{origin}/v1alpha1/boards/{}:mutate", fixture.board),
            inbox: format!("{}/inbox/{KEY}", fixture.mount),
            fixture,
            http: Client::new(),
        };
        inbox.mutate(json!({"createChannel":CHANNEL})).await?;
        for (id, grantee, permissions) in [
            (
                "inbox-manager",
                json!({"person":"owner"}),
                vec!["PERMISSION_READ", "PERMISSION_POST", "PERMISSION_MANAGE"],
            ),
            (
                "inbox-connector",
                json!({"workload":"machine"}),
                vec!["PERMISSION_READ", "PERMISSION_POST"],
            ),
        ] {
            inbox
                .mutate(json!({"grant":{
                    "id":id,"pattern":CHANNEL,"grantee":grantee,"permissions":permissions
                }}))
                .await?;
        }
        inbox.sync(true).await?;
        inbox.register().await?;
        inbox
            .http
            .post(format!("{}/sync/imports", inbox.fixture.mount))
            .bearer_auth(&inbox.machine)
            .json(&json!({
                "op":"post","channel":CHANNEL,"from":KEY,"id":"inbox-linked-root",
                "source":{"key":KEY,"channel":EXTERNAL_CHANNEL,"thread":EXTERNAL_THREAD},
                "text":"Linked inbox fixture","noSync":false,
                "author":{"id":format!("{KEY}:user:U0123ABC"),"handle":"ada","name":"Ada",
                    "avatar":null,"isBot":false},
                "origin":{"channel":EXTERNAL_CHANNEL,"thread":EXTERNAL_THREAD,
                    "message":"1730000000.000001","subthread":null,"context":null}
            }))
            .send()
            .await?
            .error_for_status()?;
        Ok(inbox)
    }

    async fn mutate(&self, body: Value) -> anyhow::Result<()> {
        self.http
            .post(&self.mutate_url)
            .bearer_auth(&self.fixture.auth.owner)
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    async fn sync(&self, enabled: bool) -> anyhow::Result<()> {
        self.mutate(json!({"setConnectorSync":{
            "channel":CHANNEL,"workloadId":"machine","key":KEY,"enabled":enabled
        }}))
        .await
    }

    async fn register(&self) -> anyhow::Result<()> {
        self.http
            .post(format!("{}/watchers", self.fixture.mount))
            .bearer_auth(&self.machine)
            .json(&json!({"watch":{},"sync":[{"key":KEY,"platform":"slack"}]}))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    fn push(&self) -> RequestBuilder {
        self.http.post(&self.inbox).json(&json!({"events":[event()]}))
    }

    fn next(&self) -> RequestBuilder {
        self.http.get(format!("{}/next", self.inbox)).query(&[("limit", "1")])
    }

    fn history(&self) -> RequestBuilder {
        self.http
            .get(&self.inbox)
            .query(&[("channel", EXTERNAL_CHANNEL), ("limit", "10")])
    }

    fn ack(&self, item: &Value) -> anyhow::Result<RequestBuilder> {
        let id = item["id"].as_str().context("inbox item ID")?;
        Ok(self
            .http
            .post(format!("{}/{id}/ack", self.inbox))
            .json(&json!({"lease":item["lease"]})))
    }
}

fn event() -> Value {
    json!({"id":"slack-event-one","event":{
        "kind":"deleted","channel":EXTERNAL_CHANNEL,"thread":EXTERNAL_THREAD,
        "subthread":null,"message":"1730000000.000002"
    },"raw":{"event_id":"slack-event-one","fixture":true}})
}

async fn accepted(response: Response) -> anyhow::Result<Value> {
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "stock inbox route must accept an opted-in connector"
    );
    Ok(response.json().await?)
}

async fn forbidden(request: RequestBuilder) -> anyhow::Result<()> {
    let response = request.send().await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(response.json::<Value>().await?["error"]["code"], "forbidden");
    Ok(())
}

#[tokio::test]
async fn registered_slack_connector_can_push_lease_ack_and_read_linked_inbox_events() -> anyhow::Result<()> {
    let inbox = InboxFixture::start().await?;
    inbox.register().await?;
    for _ in 0..2 {
        assert_eq!(
            accepted(inbox.push().bearer_auth(&inbox.machine).send().await?).await?,
            json!({"ok":true})
        );
    }
    let leased = accepted(inbox.next().bearer_auth(&inbox.machine).send().await?).await?;
    let items = leased["items"].as_array().context("stock inbox item array")?;
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(item["key"], KEY);
    assert_eq!(item["thread"], EXTERNAL_THREAD);
    assert_eq!(item["attempt"], 0);
    assert_eq!(item["event"], event()["event"]);
    assert_eq!(item["raw"], event()["raw"]);
    assert!(item["lease"].as_str().is_some_and(|lease| !lease.is_empty()));
    assert_eq!(
        accepted(inbox.next().bearer_auth(&inbox.machine).send().await?).await?,
        json!({"items":[]})
    );
    assert_eq!(
        accepted(inbox.ack(item)?.bearer_auth(&inbox.machine).send().await?).await?,
        json!({"ok":true})
    );
    assert_eq!(
        accepted(inbox.next().bearer_auth(&inbox.machine).send().await?).await?,
        json!({"items":[]})
    );
    let history = accepted(inbox.history().bearer_auth(&inbox.machine).send().await?).await?;
    let entries = history["events"].as_array().context("stock inbox history array")?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["id"], item["id"]);
    assert_eq!(entries[0]["sync"], KEY);
    assert_eq!(entries[0]["channel"], EXTERNAL_CHANNEL);
    assert_eq!(entries[0]["event"], item["event"]);
    assert_eq!(entries[0]["raw"], item["raw"]);
    assert!(entries[0]["createdAt"].as_str().is_some_and(|date| date.contains('T')));
    Ok(())
}

#[tokio::test]
async fn slack_inbox_rechecks_workload_scope_registration_and_exact_channel_opt_in() -> anyhow::Result<()> {
    let inbox = InboxFixture::start().await?;
    inbox.register().await?;
    accepted(inbox.push().bearer_auth(&inbox.machine).send().await?).await?;
    let leased = accepted(inbox.next().bearer_auth(&inbox.machine).send().await?).await?;
    let item = leased["items"]
        .as_array()
        .and_then(|items| items.first())
        .context("leased inbox event")?;
    for token in [&inbox.fixture.auth.owner, &inbox.fixture.auth.observer] {
        for request in [inbox.push(), inbox.next(), inbox.history(), inbox.ack(item)?] {
            forbidden(request.bearer_auth(token)).await?;
        }
    }
    // Claiming work is a GET that changes state, so a browser session cookie never reaches these routes.
    for request in [inbox.push(), inbox.next(), inbox.history(), inbox.ack(item)?] {
        forbidden(request.header("cookie", "__Host-board_session=browser-session")).await?;
    }
    for request in [inbox.push(), inbox.next(), inbox.history(), inbox.ack(item)?] {
        forbidden(request.bearer_auth(&inbox.machine).header("x-board-can", "*=all")).await?;
    }
    inbox.sync(false).await?;
    for request in [inbox.push(), inbox.next(), inbox.history(), inbox.ack(item)?] {
        forbidden(request.bearer_auth(&inbox.machine)).await?;
    }
    inbox.sync(true).await?;
    assert_eq!(
        accepted(inbox.ack(item)?.bearer_auth(&inbox.machine).send().await?).await?,
        json!({"ok":true})
    );
    inbox
        .http
        .post(format!("{}/watchers", inbox.fixture.mount))
        .bearer_auth(&inbox.machine)
        .json(&json!({"watch":{}}))
        .send()
        .await?
        .error_for_status()?;
    for request in [inbox.push(), inbox.next(), inbox.history(), inbox.ack(item)?] {
        forbidden(request.bearer_auth(&inbox.machine)).await?;
    }
    Ok(())
}

fn normalized_events() -> Vec<Value> {
    let author = json!({"id":format!("{KEY}:user:U0123ABC"),"handle":"ada","name":"Ada",
        "avatar":null,"isBot":false});
    let variants = [
        json!({"kind":"message","message":"1730000000.000002","isRoot":false,
            "text":"New reply","context":null,"author":author,
            "files":[{"type":"file","name":"fixture.txt","mimeType":"text/plain","size":3,
                "fetchMetadata":{"file":"fixture-file"}}],"links":[],"mentioned":[author]}),
        json!({"kind":"edited","message":"1730000000.000002","text":"long edit ".repeat(2_000),
            "author":author,"links":[],"linksOnly":false,"mentioned":[author]}),
        json!({"kind":"deleted","message":"1730000000.000002"}),
        json!({"kind":"reaction","message":"1730000000.000002","emoji":"thumbsup",
            "added":true,"author":author}),
        json!({"kind":"lifecycle","type":"opened","title":"Fixture","url":null,
            "body":"Lifecycle details","labels":{"status":"open"},"unset":[],"owns":["status"],
            "reply":null,"createRoot":false,"retitled":false,"author":author}),
    ];
    variants
        .into_iter()
        .enumerate()
        .map(|(index, mut event)| {
            event["channel"] = json!(EXTERNAL_CHANNEL);
            event["thread"] = json!(EXTERNAL_THREAD);
            if event["kind"] != "lifecycle" {
                event["subthread"] = Value::Null;
            }
            json!({"id":format!("variant-{index}"),"event":event,"raw":{"fixture":index,"preserve":[1,2,3]}})
        })
        .collect()
}

#[tokio::test]
async fn linked_slack_inbox_round_trips_all_normalized_event_variants_and_long_edits() -> anyhow::Result<()> {
    let inbox = InboxFixture::start().await?;
    inbox.register().await?;
    let events = normalized_events();
    accepted(
        inbox
            .http
            .post(&inbox.inbox)
            .bearer_auth(&inbox.machine)
            .json(&json!({"events":events}))
            .send()
            .await?,
    )
    .await?;
    for expected in &events {
        let leased = accepted(inbox.next().bearer_auth(&inbox.machine).send().await?).await?;
        let items = leased["items"].as_array().context("normalized event lease array")?;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["event"], expected["event"]);
        assert_eq!(items[0]["raw"], expected["raw"]);
        accepted(inbox.ack(&items[0])?.bearer_auth(&inbox.machine).send().await?).await?;
    }
    assert_eq!(
        accepted(inbox.next().bearer_auth(&inbox.machine).send().await?).await?,
        json!({"items":[]})
    );
    let history = accepted(inbox.history().bearer_auth(&inbox.machine).send().await?).await?;
    let history = history["events"].as_array().context("normalized event history")?;
    assert_eq!(history.len(), events.len());
    for (actual, expected) in history.iter().zip(events.iter().rev()) {
        assert_eq!(actual["event"], expected["event"]);
        assert_eq!(actual["raw"], expected["raw"]);
    }
    Ok(())
}

#[tokio::test]
async fn linked_slack_inbox_validates_the_entire_batch_before_persistence() -> anyhow::Result<()> {
    let inbox = InboxFixture::start().await?;
    inbox.register().await?;
    let mut wrong_namespace = event();
    wrong_namespace["event"]["thread"] = json!("another:C0123ABC:1730000000.000001");
    let mut invalid_shape = event();
    invalid_shape["event"]["message"] = json!(false);
    let mut long_id = event();
    long_id["id"] = json!("界".repeat(301));
    let events = normalized_events();
    let mut invalid_events = vec![wrong_namespace, invalid_shape, long_id];
    for (index, object, field) in [
        (0, "/event", "subthread"),
        (1, "/event", "subthread"),
        (2, "/event", "subthread"),
        (3, "/event", "subthread"),
        (0, "/event", "context"),
        (4, "/event", "url"),
        (4, "/event", "reply"),
        (0, "/event/author", "avatar"),
    ] {
        let mut missing = events[index].clone();
        missing
            .pointer_mut(object)
            .and_then(Value::as_object_mut)
            .context("required nullable field parent")?
            .remove(field);
        invalid_events.push(missing);
    }
    for invalid in invalid_events {
        let response = inbox
            .http
            .post(&inbox.inbox)
            .bearer_auth(&inbox.machine)
            .json(&json!({"events":[event(),invalid]}))
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            accepted(inbox.history().bearer_auth(&inbox.machine).send().await?).await?,
            json!({"events":[]})
        );
    }
    Ok(())
}

#[tokio::test]
async fn linked_slack_inbox_withholds_revoked_channels_without_blocking_authorized_threads() -> anyhow::Result<()> {
    let inbox = InboxFixture::start().await?;
    let sibling = "support/slack-inbox-other";
    let external_channel = format!("{KEY}:C0456DEF");
    let external_thread = format!("{external_channel}:1730000000.000009");
    inbox.mutate(json!({"createChannel":sibling})).await?;
    for (id, grantee, permissions) in [
        (
            "inbox-sibling-manager",
            json!({"person":"owner"}),
            vec!["PERMISSION_READ", "PERMISSION_POST", "PERMISSION_MANAGE"],
        ),
        (
            "inbox-sibling-connector",
            json!({"workload":"machine"}),
            vec!["PERMISSION_READ", "PERMISSION_POST"],
        ),
    ] {
        inbox
            .mutate(json!({"grant":{
                "id":id,"pattern":sibling,"grantee":grantee,"permissions":permissions
            }}))
            .await?;
    }
    let sync = |enabled| {
        json!({"setConnectorSync":{
            "channel":sibling,"workloadId":"machine","key":KEY,"enabled":enabled
        }})
    };
    inbox.mutate(sync(true)).await?;
    inbox
        .http
        .post(format!("{}/sync/imports", inbox.fixture.mount))
        .bearer_auth(&inbox.machine)
        .json(&json!({
            "op":"post","channel":sibling,"from":KEY,"id":"inbox-sibling-root",
            "source":{"key":KEY,"channel":external_channel,"thread":external_thread},
            "text":"Sibling inbox fixture","noSync":false,
            "author":{"id":format!("{KEY}:user:U0123ABC"),"handle":"ada","name":"Ada",
                "avatar":null,"isBot":false},
            "origin":{"channel":external_channel,"thread":external_thread,
                "message":"1730000000.000009","subthread":null,"context":null}
        }))
        .send()
        .await?
        .error_for_status()?;
    inbox.register().await?;
    let mut revoked = event();
    revoked["id"] = json!("sibling-first");
    revoked["event"]["channel"] = json!(external_channel);
    revoked["event"]["thread"] = json!(external_thread);
    let mut newest = revoked.clone();
    newest["id"] = json!("sibling-newest");
    newest["event"]["message"] = json!("1730000000.000004");
    accepted(
        inbox
            .http
            .post(&inbox.inbox)
            .bearer_auth(&inbox.machine)
            .json(&json!({"events":[revoked,event(),newest]}))
            .send()
            .await?,
    )
    .await?;
    let before = accepted(inbox.http.get(&inbox.inbox).bearer_auth(&inbox.machine).send().await?).await?;
    let revoked_entry = before["events"]
        .as_array()
        .context("all inbox history")?
        .first()
        .context("newest sibling event")?;
    let revoked_ack = json!({"id":revoked_entry["id"],"lease":"wrong-channel-lease"});
    inbox.mutate(sync(false)).await?;
    let leased = accepted(inbox.next().bearer_auth(&inbox.machine).send().await?).await?;
    let leased = leased["items"].as_array().context("authorized inbox lease")?;
    assert_eq!(leased.len(), 1);
    assert_eq!(leased[0]["event"], event()["event"]);
    let history = accepted(
        inbox
            .http
            .get(&inbox.inbox)
            .bearer_auth(&inbox.machine)
            .query(&[("limit", "1")])
            .send()
            .await?,
    )
    .await?;
    let history = history["events"].as_array().context("authorized inbox history")?;
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["event"], event()["event"]);
    forbidden(
        inbox
            .http
            .post(&inbox.inbox)
            .bearer_auth(&inbox.machine)
            .json(&json!({"events":[revoked]})),
    )
    .await?;
    forbidden(inbox.ack(&revoked_ack)?.bearer_auth(&inbox.machine)).await?;
    accepted(inbox.ack(&leased[0])?.bearer_auth(&inbox.machine).send().await?).await?;
    let history = accepted(
        inbox
            .http
            .get(&inbox.inbox)
            .bearer_auth(&inbox.machine)
            .query(&[("limit", "500")])
            .send()
            .await?,
    )
    .await?;
    assert_eq!(history["events"].as_array().context("maximum history limit")?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn linked_slack_inbox_rejects_null_ack_errors_without_settling_the_lease() -> anyhow::Result<()> {
    let inbox = InboxFixture::start().await?;
    inbox.register().await?;
    accepted(inbox.push().bearer_auth(&inbox.machine).send().await?).await?;
    let leased = accepted(inbox.next().bearer_auth(&inbox.machine).send().await?).await?;
    let item = leased["items"]
        .as_array()
        .and_then(|items| items.first())
        .context("ack fixture lease")?;
    let id = item["id"].as_str().context("ack fixture ID")?;
    let invalid = inbox
        .http
        .post(format!("{}/{id}/ack", inbox.inbox))
        .bearer_auth(&inbox.machine)
        .json(&json!({"lease":item["lease"],"error":null}))
        .send()
        .await?;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    accepted(inbox.ack(item)?.bearer_auth(&inbox.machine).send().await?).await?;
    Ok(())
}
