use anyhow::Context;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};

use super::vercel_schemas_tests::Fixture;

const CHANNEL: &str = "support/source-import";
const SIBLING: &str = "support/source-other";
const KEY: &str = "source-import";
const EXTERNAL: &str = "source-import:C0123ABC";
const THREAD: &str = "source-import:C0123ABC:1730000000.000001";

struct Bridge {
    fixture: Fixture,
    http: Client,
    token: String,
    native: String,
}

impl Bridge {
    async fn start() -> anyhow::Result<Self> {
        let fixture = Fixture::start().await?;
        let origin = fixture.mount.strip_suffix("/compat/vercel").context("native origin")?;
        let bridge = Self {
            native: format!("{origin}/v1alpha1/boards/{}:mutate", fixture.board),
            token: fixture.auth.machine_credential(),
            fixture,
            http: Client::new(),
        };
        for channel in [CHANNEL, SIBLING] {
            bridge.mutate(json!({"createChannel":channel})).await?;
            for (id, grantee, permissions) in [
                (
                    "manager",
                    json!({"person":"owner"}),
                    vec!["PERMISSION_READ", "PERMISSION_MANAGE"],
                ),
                (
                    "connector",
                    json!({"workload":"machine"}),
                    vec!["PERMISSION_READ", "PERMISSION_POST"],
                ),
            ] {
                bridge
                    .mutate(json!({"grant":{
                        "id":format!("{id}-{channel}"),"pattern":channel,"grantee":grantee,"permissions":permissions
                    }}))
                    .await?;
            }
            bridge
                .mutate(json!({"setConnectorSync":{
                    "channel":channel,"workloadId":"machine","key":KEY,"enabled":true
                }}))
                .await?;
        }
        bridge
            .http
            .post(format!("{}/watchers", bridge.fixture.mount))
            .bearer_auth(&bridge.token)
            .json(&json!({"watch":{},"sync":[{"key":KEY,"platform":"slack"}]}))
            .send()
            .await?
            .error_for_status()?;
        Ok(bridge)
    }

    async fn mutate(&self, body: Value) -> anyhow::Result<()> {
        let response = self
            .http
            .post(&self.native)
            .bearer_auth(&self.fixture.auth.owner)
            .json(&body)
            .send()
            .await?;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "native fixture mutation: {}",
            response.text().await?
        );
        Ok(())
    }

    async fn bind(&self, operation: &str) -> anyhow::Result<()> {
        self.mutate(json!({"setConnectorSource":{operation:{
            "channel":CHANNEL,"workloadId":"machine","key":KEY,"externalChannel":EXTERNAL
        }}}))
        .await
    }

    fn import(&self, body: &Value) -> RequestBuilder {
        self.http
            .post(format!("{}/sync/imports", self.fixture.mount))
            .bearer_auth(&self.token)
            .json(body)
    }

    fn proven(&self, body: &Value, proof: &Value) -> anyhow::Result<RequestBuilder> {
        self.proven_as(body, proof, &self.token)
    }

    fn proven_as(&self, body: &Value, proof: &Value, token: &str) -> anyhow::Result<RequestBuilder> {
        Ok(self
            .http
            .post(format!("{}/sync/imports", self.fixture.mount))
            .bearer_auth(token)
            .json(body)
            .header("x-board-inbox-id", proof["id"].as_str().context("proof ID")?)
            .header("x-board-inbox-lease", proof["lease"].as_str().context("proof lease")?))
    }

    async fn lease(&self) -> anyhow::Result<Value> {
        self.bind("bind").await?;
        self.http
            .post(format!("{}/watchers", self.fixture.mount))
            .bearer_auth(&self.token)
            .json(&json!({"watch":{},"sync":[{"key":KEY,"platform":"slack"}]}))
            .send()
            .await?
            .error_for_status()?;
        let response = self
            .http
            .post(format!("{}/inbox/{KEY}", self.fixture.mount))
            .bearer_auth(&self.token)
            .json(&json!({"events":[{"id":"first-root-event","event":{
                "kind":"message","channel":EXTERNAL,"thread":THREAD,"subthread":null,
                "message":"1730000000.000001","isRoot":true,"text":"First external root","context":null,
                "author":author(),"files":[],"links":[],"mentioned":[]
            },"raw":null}]}))
            .send()
            .await?;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "first-root intake: {}",
            response.text().await?
        );
        let value: Value = self
            .http
            .get(format!("{}/inbox/{KEY}/next", self.fixture.mount))
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        value["items"]
            .as_array()
            .and_then(|items| items.first())
            .cloned()
            .context("first-root inbox lease")
    }
}

fn author() -> Value {
    json!({"id":format!("{KEY}:user:U0123ABC"),"handle":"ada","name":"Ada","avatar":null,"isBot":false})
}

fn body() -> Value {
    json!({"op":"post","from":KEY,"id":"first-root-import",
        "source":{"key":KEY,"channel":EXTERNAL,"thread":THREAD},
        "text":"First external root","noSync":true,"author":author(),
        "origin":{"channel":EXTERNAL,"thread":THREAD,"message":"1730000000.000001","subthread":null,"context":null}})
}

#[tokio::test]
async fn synthetic_root_origin_requires_exact_live_inbox_identity() -> anyhow::Result<()> {
    let bridge = Bridge::start().await?;
    let proof = bridge.lease().await?;
    let mut input = body();
    input["channel"] = json!(CHANNEL);
    input["origin"]["message"] = json!("root:another-inbox-event");
    assert_eq!(
        bridge.proven(&input, &proof)?.send().await?.status(),
        StatusCode::BAD_REQUEST
    );
    input["origin"]["message"] = json!(format!("root:{}", proof["id"].as_str().context("proof ID")?));
    assert_eq!(bridge.import(&input).send().await?.status(), StatusCode::BAD_REQUEST);
    assert_eq!(bridge.proven(&input, &proof)?.send().await?.status(), StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn partial_or_malformed_inbox_proof_never_falls_back_to_legacy_import() -> anyhow::Result<()> {
    let bridge = Bridge::start().await?;
    let mut input = body();
    input["channel"] = json!(CHANNEL);
    for (id, lease) in [
        (Some("event"), None),
        (None, Some("lease")),
        (Some(""), Some("lease")),
        (Some("event"), Some("")),
    ] {
        let mut request = bridge.import(&input);
        if let Some(id) = id {
            request = request.header("x-board-inbox-id", id);
        }
        if let Some(lease) = lease {
            request = request.header("x-board-inbox-lease", lease);
        }
        assert_eq!(request.send().await?.status(), StatusCode::BAD_REQUEST);
    }
    assert_eq!(
        bridge
            .import(&input)
            .header("x-board-inbox-id", "a")
            .header("x-board-inbox-id", "b")
            .header("x-board-inbox-lease", "lease")
            .send()
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(bridge.import(&input).send().await?.status(), StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn leased_first_root_import_requires_exact_proof_source_and_current_canonical_target() -> anyhow::Result<()> {
    let bridge = Bridge::start().await?;
    let proof = bridge.lease().await?;
    let mut input = body();
    input["channel"] = json!(CHANNEL);
    for token in [
        &bridge.fixture.auth.owner,
        &bridge.fixture.auth.project_credential("preview"),
    ] {
        assert_eq!(
            bridge.proven_as(&input, &proof, token)?.send().await?.status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        bridge
            .proven(&input, &proof)?
            .header("x-board-can", "*=all")
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    input["from"] = json!("other-key");
    assert_eq!(
        bridge.proven(&input, &proof)?.send().await?.status(),
        StatusCode::FORBIDDEN
    );
    input["from"] = json!(KEY);
    let mut wrong = proof.clone();
    wrong["lease"] = json!("wrong-lease");
    assert_eq!(
        bridge.proven(&input, &wrong)?.send().await?.status(),
        StatusCode::FORBIDDEN
    );
    input["channel"] = json!(SIBLING);
    assert_eq!(
        bridge.proven(&input, &proof)?.send().await?.status(),
        StatusCode::FORBIDDEN
    );
    input["channel"] = json!(CHANNEL);
    input["source"]["thread"] = json!("source-import:C0123ABC:1730000000.000002");
    assert_eq!(
        bridge.proven(&input, &proof)?.send().await?.status(),
        StatusCode::FORBIDDEN
    );
    let input = body();
    bridge.bind("unbind").await?;
    assert_eq!(
        bridge.proven(&input, &proof)?.send().await?.status(),
        StatusCode::FORBIDDEN
    );
    bridge.bind("bind").await?;
    let response = bridge.proven(&input, &proof)?.send().await?;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "canonical first-root import: {}",
        response.text().await?
    );
    let edit = json!({"op":"edit","from":KEY,"author":author(),
        "origin":{"thread":THREAD,"message":"1730000000.000001"},
        "source":{"key":KEY,"channel":EXTERNAL,"thread":THREAD},"text":"Changed through live lease"});
    assert_eq!(bridge.proven(&edit, &proof)?.send().await?.status(), StatusCode::OK);
    bridge
        .http
        .post(format!(
            "{}/inbox/{KEY}/{}/ack",
            bridge.fixture.mount,
            proof["id"].as_str().context("proof ID")?
        ))
        .bearer_auth(&bridge.token)
        .json(&json!({"lease":proof["lease"]}))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        bridge.proven(&input, &proof)?.send().await?.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        bridge.proven(&edit, &proof)?.send().await?.status(),
        StatusCode::FORBIDDEN
    );
    Ok(())
}
