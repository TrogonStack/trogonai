use anyhow::Context;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};

use super::vercel_schemas_tests::Fixture;
#[path = "generic_sync_aliases.rs"]
mod alias_tests;
#[path = "generic_sync_backfill.rs"]
mod backfill_tests;
#[path = "generic_sync_slack_metadata.rs"]
mod slack_metadata_tests;

#[path = "generic_sync_changes.rs"]
mod change_tests;
#[path = "generic_sync_conformance.rs"]
mod conformance_tests;
#[path = "generic_sync_delivery.rs"]
mod delivery_tests;
#[path = "generic_sync_handles.rs"]
mod handle_tests;
#[path = "generic_sync_intake.rs"]
mod intake_tests;
#[path = "generic_sync_outbound.rs"]
mod outbound_tests;

const CHANNEL: &str = "support/generic-sync";
const KEY: &str = "generic-records";

struct Connector {
    fixture: Fixture,
    http: Client,
    token: String,
    mutate_url: String,
}

impl Connector {
    async fn start() -> anyhow::Result<Self> {
        Box::pin(Self::from_fixture(Box::pin(Fixture::start_profiled()).await?)).await
    }

    async fn start_with_bindings(bindings: board_server::VercelBindings) -> anyhow::Result<Self> {
        let fixture = Box::pin(Fixture::start_profiled_with_bindings(bindings)).await?;
        Box::pin(Self::from_fixture(fixture)).await
    }

    async fn from_fixture(fixture: Fixture) -> anyhow::Result<Self> {
        let origin = fixture.mount.strip_suffix("/compat/vercel").context("native origin")?;
        let connector = Self {
            mutate_url: format!("{origin}/v1alpha1/boards/{}:mutate", fixture.board),
            token: fixture.auth.machine_credential(),
            fixture,
            http: Client::new(),
        };
        connector.mutate(json!({"createChannel":CHANNEL})).await?;
        for (id, grantee, permissions) in [
            (
                "generic-manager",
                json!({"person":"owner"}),
                vec!["PERMISSION_READ", "PERMISSION_POST", "PERMISSION_MANAGE"],
            ),
            (
                "generic-worker",
                json!({"workload":"machine"}),
                vec!["PERMISSION_READ", "PERMISSION_POST"],
            ),
        ] {
            connector
                .mutate(json!({"grant":{
                    "id":id,"pattern":CHANNEL,"grantee":grantee,"permissions":permissions
                }}))
                .await?;
        }
        connector.opt_in(true).await?;
        Ok(connector)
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

    async fn opt_in(&self, enabled: bool) -> anyhow::Result<()> {
        self.mutate(json!({"setConnectorSync":{
            "channel":CHANNEL,"workloadId":"machine","key":KEY,"enabled":enabled
        }}))
        .await
    }

    fn register(&self, token: &str, key: &str, platform: &str) -> RequestBuilder {
        self.http
            .post(format!("{}/watchers", self.fixture.mount))
            .bearer_auth(token)
            .json(&json!({"watch":{},"sync":[{"key":key,"platform":platform}]}))
    }

    fn import(&self, body: &Value) -> RequestBuilder {
        self.http
            .post(format!("{}/sync/imports", self.fixture.mount))
            .bearer_auth(&self.token)
            .json(body)
    }

    async fn read(&self, path: &str) -> anyhow::Result<Value> {
        Ok(self
            .http
            .get(format!("{}{path}", self.fixture.mount))
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
}

fn author(id: &str, name: &str) -> Value {
    json!({"id":format!("{KEY}:user:{id}"),"handle":id,"name":name,"avatar":null,"isBot":false})
}

fn generic_post() -> Value {
    json!({"op":"post","from":KEY,"channel":CHANNEL,"id":"generic-root-event",
        "text":format!("Hello @[{KEY}:user:mentioned-person]"),
        "author":author("author-person", "External author"),
        "mentioned":[author("mentioned-person", "Mentioned person"),author("unmentioned-person", "Unmentioned person")],
        "labels":{"source":"generic-provider"},"noSync":true,
        "origin":{"channel":format!("{KEY}:workspace/project"),"thread":format!("{KEY}:workspace/project:discussion"),
            "message":"comment/one","subthread":format!("{KEY}:workspace/project:discussion:review"),"context":"grouped parent"}})
}

#[tokio::test]
async fn generic_import_retains_provenance_mentions_files_and_platform_lookups() -> anyhow::Result<()> {
    let connector = Connector::start().await?;
    connector
        .register(&connector.token, KEY, "another-provider")
        .send()
        .await?
        .error_for_status()?;
    let uploaded: Value = connector
        .http
        .post(format!("{}/attachments", connector.fixture.mount))
        .bearer_auth(&connector.token)
        .header("x-board-filename", "external.txt")
        .header("content-type", "text/plain")
        .body("external bytes")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let attachment = uploaded["attachment"]["id"].as_str().context("uploaded file ID")?;
    let mut input = generic_post();
    input["attachments"] = json!([attachment]);
    input["author"]["avatar"] = json!("http://example.invalid/untrusted-avatar");
    let response = connector.import(&input).send().await?;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a generic platform import uses the stock body without a source field: {}",
        response.text().await?
    );
    let found: Value = connector
        .http
        .get(format!("{}/sync/find", connector.fixture.mount))
        .bearer_auth(&connector.token)
        .query(&[
            ("thread", format!("{KEY}:workspace/project:discussion")),
            ("message", "comment/one".into()),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let root = found["message"].as_str().context("generic imported message")?;
    assert_eq!(found["thread"], root);
    let read = connector.read(&format!("/messages/{root}")).await?;
    let message = &read["message"];
    assert_eq!(message["text"], format!("Hello @[machine+{KEY}:user:mentioned-person]"));
    assert_eq!(message["by"]["actor"], format!("machine+{KEY}:user:author-person"));
    assert_eq!(message["by"]["principal"], "machine");
    assert_eq!(message["from"], KEY);
    assert_eq!(message["origin"], input["origin"]);
    assert_eq!(message["labels"], input["labels"]);
    assert_eq!(message["author"]["name"], "External author");
    assert_eq!(message["author"]["kind"], "external");
    assert!(message["author"]["avatar"].is_null());
    assert!(message["author"]["via"].is_object());
    assert_eq!(message["attachments"][0]["id"], attachment);
    let actors = connector.read("/actors").await?;
    let actors = actors["actors"].as_array().context("actor directory")?;
    assert!(
        actors
            .iter()
            .any(|actor| actor["id"] == format!("machine+{KEY}:user:mentioned-person")
                && actor["name"] == "Mentioned person")
    );
    assert!(
        !actors
            .iter()
            .any(|actor| actor["id"] == format!("machine+{KEY}:user:unmentioned-person"))
    );
    let mut retry = input.clone();
    retry["origin"] = Value::Null;
    for field in ["labels", "mentioned", "attachments"] {
        retry.as_object_mut().context("import body")?.remove(field);
    }
    let repeated: Value = connector
        .import(&retry)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(repeated["message"], root);
    let by_post: Value = connector
        .http
        .get(format!("{}/sync/find", connector.fixture.mount))
        .bearer_auth(&connector.token)
        .query(&[("post", "generic-root-event")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(by_post, found);
    connector.opt_in(false).await?;
    assert_eq!(connector.import(&retry).send().await?.status(), StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn generic_callback_null_provenance_does_not_relax_required_fields_or_caller_authority() -> anyhow::Result<()> {
    let connector = Connector::start().await?;
    connector
        .register(&connector.token, KEY, "another-provider")
        .send()
        .await?
        .error_for_status()?;
    let mut input = generic_post();
    input["from"] = Value::Null;
    input["origin"] = Value::Null;
    input["id"] = json!("generic-callback-write");
    let response = connector.import(&input).send().await?;
    let status = response.status();
    let body: Value = response.json().await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "a callback may write without platform provenance: {body}"
    );
    let id = body["message"].as_str().context("callback message")?;
    let read = connector.read(&format!("/messages/{id}")).await?;
    assert!(read["message"]["from"].is_null());
    assert!(read["message"]["origin"].is_null());
    assert_eq!(read["message"]["by"]["profile"], format!("{KEY}:user:author-person"));
    for field in ["from", "author"] {
        let mut malformed = input.clone();
        malformed.as_object_mut().context("import body")?.remove(field);
        assert_eq!(
            connector.import(&malformed).send().await?.status(),
            StatusCode::BAD_REQUEST
        );
    }
    for field in ["subthread", "context"] {
        let mut malformed = generic_post();
        malformed["origin"].as_object_mut().context("origin")?.remove(field);
        assert_eq!(
            connector.import(&malformed).send().await?.status(),
            StatusCode::BAD_REQUEST
        );
    }
    for request in [
        connector.import(&input).header("x-board-can", format!("{CHANNEL}=all")),
        connector.import(&input).header("x-board-profile", "another-profile"),
    ] {
        assert_eq!(request.send().await?.status(), StatusCode::FORBIDDEN);
    }
    let mut without_id = input.clone();
    without_id.as_object_mut().context("import body")?.remove("id");
    let generated: Value = connector
        .import(&without_id)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_ne!(generated["message"], id);
    Ok(())
}

#[tokio::test]
async fn generic_platform_registration_keeps_exact_workload_opt_in_and_current_authority() -> anyhow::Result<()> {
    let connector = Connector::start().await?;
    for platform in ["github", "linear", "another-provider"] {
        let response = connector.register(&connector.token, KEY, platform).send().await?;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "an opted-in workload may register a generic platform: {}",
            response.text().await?
        );
        let registrations: Value = connector
            .http
            .get(format!("{}/watchers", connector.fixture.mount))
            .bearer_auth(&connector.token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(
            registrations["watchers"][0]["sync"],
            json!([{"key":KEY,"platform":platform}])
        );
    }
    for request in [
        connector.register(&connector.fixture.auth.owner, KEY, "github"),
        connector.register(&connector.fixture.auth.project_credential("preview"), KEY, "github"),
        connector.register(&connector.token, "another-key", "github"),
        connector
            .register(&connector.token, KEY, "github")
            .header("x-board-can", format!("{CHANNEL}=all")),
    ] {
        assert_eq!(request.send().await?.status(), StatusCode::FORBIDDEN);
    }
    for platform in [String::new(), "x".repeat(65)] {
        assert_eq!(
            connector
                .register(&connector.token, KEY, &platform)
                .send()
                .await?
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    connector.opt_in(false).await?;
    assert_eq!(
        connector
            .register(&connector.token, KEY, "github")
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    Ok(())
}
