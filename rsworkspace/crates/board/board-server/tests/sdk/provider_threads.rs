use super::{AUTHORIZATION, CHANNEL, EXTERNAL, Fixture, KEY};
use anyhow::Context;
use reqwest::{RequestBuilder, StatusCode};
use serde_json::{Value, json};

/// The connector registers as Slack, so its copies carry Slack message timestamps.
const ROOT_COPY: &str = "1730000000.000101";
const REPLY_COPY: &str = "1730000000.000102";

impl Fixture {
    fn thread_proof(&self, id: &str, action: &str) -> RequestBuilder {
        self.http
            .post(format!("{}/helpers/thread", self.mount))
            .bearer_auth(&self.auth.0.owner)
            .header(AUTHORIZATION, format!("Bearer {}", self.auth.0.machine_credential()))
            .json(&json!({"id":id,"action":action}))
    }
    fn linked_proof(&self, locations: Value) -> RequestBuilder {
        self.http
            .post(format!("{}/helpers/linked", self.mount))
            .bearer_auth(&self.auth.0.owner)
            .header(AUTHORIZATION, format!("Bearer {}", self.auth.0.machine_credential()))
            .json(&json!({"locations":locations}))
    }
    async fn copied_messages(&self) -> anyhow::Result<(String, String, String)> {
        self.copied_at(CHANNEL, EXTERNAL).await
    }
    async fn copied_at(&self, channel: &str, target: &str) -> anyhow::Result<(String, String, String)> {
        let post = async |body: Value| -> anyhow::Result<Value> {
            Ok(self
                .http
                .post(format!("{}/messages", self.mount))
                .bearer_auth(self.auth.0.machine_credential())
                .json(&body)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?)
        };
        let root = post(json!({"channel":channel,"text":"Native helper root","noSync":false})).await?;
        let root = root["message"]["id"].as_str().context("root")?.to_owned();
        let reply = post(json!({"re":root,"text":"Native helper reply","noSync":false})).await?;
        let reply = reply["message"]["id"].as_str().context("reply")?.to_owned();
        let external = format!("{target}:native-copy");
        let receipt = async |body: Value| -> anyhow::Result<()> {
            self.http
                .post(format!("{}/sync/receipts", self.mount))
                .bearer_auth(self.auth.0.machine_credential())
                .json(&body)
                .send()
                .await?
                .error_for_status()?;
            Ok(())
        };
        receipt(json!({"kind":"thread","message":root,"target":target,"targetKind":"channel","cause":"request"}))
            .await?;
        for (id, message) in [(&root, ROOT_COPY), (&reply, REPLY_COPY)] {
            receipt(
                json!({"kind":"message","message":id,"target":target,"external":{"thread":external,"message":message}}),
            )
            .await?;
        }
        Ok((root, reply, external))
    }
}

#[tokio::test]
async fn helper_linked_stops_at_the_first_recorded_location_before_user_visibility() -> anyhow::Result<()> {
    let fixture = Fixture::start_with_manager_pattern("owner", Default::default(), "*").await?;
    let (_, reply, visible) = fixture.copied_messages().await?;
    let hidden_channel = "support/helper-hidden";
    fixture.mutate(json!({"createChannel":hidden_channel})).await?;
    fixture.mutate(json!({"grant":{"id":"helper-hidden-owner","pattern":hidden_channel,"grantee":{"person":"owner"},"permissions":["PERMISSION_READ","PERMISSION_MANAGE"]}})).await?;
    fixture.mutate(json!({"grant":{"id":"helper-hidden-worker","pattern":hidden_channel,"grantee":{"workload":"machine"},"permissions":["PERMISSION_READ","PERMISSION_POST"]}})).await?;
    fixture
        .mutate(json!({"setConnectorSync":{"channel":hidden_channel,"workloadId":"machine","key":KEY,"enabled":true}}))
        .await?;
    fixture.mutate(json!({"grant":{"id":"helper-visible-observer","pattern":CHANNEL,"grantee":{"person":"observer"},"permissions":["PERMISSION_READ"]}})).await?;
    let (_, _, hidden) = fixture.copied_at(hidden_channel, &format!("{KEY}:hidden-room")).await?;
    let send = async |first: &str| {
        fixture.http.post(format!("{}/helpers/linked",fixture.mount)).bearer_auth(&fixture.auth.0.observer)
            .header(AUTHORIZATION,format!("Bearer {}",fixture.auth.0.machine_credential()))
            .json(&json!({"locations":[{"key":KEY,"thread":first,"message":REPLY_COPY},{"key":KEY,"thread":visible,"message":REPLY_COPY}]}))
            .send().await
    };
    assert_eq!(
        send(&hidden).await?.status(),
        StatusCode::NOT_FOUND,
        "a hidden first recorded location must not fall through to the visible second one"
    );
    let response = send(&format!("{KEY}:absent-location")).await?;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "an absent location permits a visible recorded fallback"
    );
    assert_eq!(response.json::<Value>().await?["message"], reply);
    Ok(())
}

#[tokio::test]
async fn helper_thread_proves_scoped_read_typing_and_both_native_identities() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let (root, reply, external) = fixture.copied_messages().await?;
    let response = fixture
        .thread_proof(&reply, "read")
        .header("x-board-can", format!("{CHANNEL}=read"))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK, "scoped helper read");
    let proof: Value = response.json().await?;
    assert_eq!(proof["principal"], "owner");
    assert_eq!(proof["actor"], "owner");
    assert_eq!(proof["owner"], "machine");
    assert_eq!(proof["message"], reply);
    assert_eq!(proof["thread"], root);
    assert_eq!(proof["channel"], CHANNEL);
    assert_eq!(proof["targets"], json!([EXTERNAL]));
    assert_eq!(proof["external"][EXTERNAL], external);
    assert_eq!(proof["copies"][EXTERNAL]["message"], REPLY_COPY);
    let encoded = proof.to_string();
    assert!(!encoded.contains(&fixture.auth.0.owner));
    assert!(!encoded.contains(&fixture.auth.0.machine_credential()));
    assert_eq!(
        fixture.thread_proof(&reply, "typing").send().await?.status(),
        StatusCode::FORBIDDEN
    );
    fixture.mutate(json!({"grant":{"id":"helper-owner-post","pattern":CHANNEL,"grantee":{"person":"owner"},"permissions":["PERMISSION_READ","PERMISSION_POST","PERMISSION_MANAGE"]}})).await?;
    assert_eq!(
        fixture
            .thread_proof(&reply, "typing")
            .header("x-board-can", format!("{CHANNEL}=read"))
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        fixture
            .thread_proof(&reply, "typing")
            .header("x-board-can", format!("{CHANNEL}=read,post"))
            .send()
            .await?
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        fixture
            .thread_proof(&reply, "read")
            .header("x-board-can", "hidden=read")
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    let path = format!("{}/helpers/thread", fixture.mount);
    assert_eq!(
        fixture
            .http
            .post(&path)
            .bearer_auth(&fixture.auth.0.owner)
            .json(&json!({"id":reply,"action":"read"}))
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    for host in [
        fixture.auth.0.owner.clone(),
        format!("{}.delegated", fixture.auth.0.machine_credential()),
        format!("{}.profile", fixture.auth.0.machine_credential()),
    ] {
        assert_eq!(
            fixture
                .http
                .post(&path)
                .bearer_auth(&fixture.auth.0.owner)
                .header(AUTHORIZATION, format!("Bearer {host}"))
                .json(&json!({"id":reply,"action":"read"}))
                .send()
                .await?
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        fixture
            .thread_proof(&reply, "read")
            .header(AUTHORIZATION, format!("Bearer {}", fixture.auth.0.machine_credential()))
            .send()
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        fixture
            .http
            .post(&path)
            .header(AUTHORIZATION, format!("Bearer {}", fixture.auth.0.machine_credential()))
            .json(&json!({"id":reply,"action":"read"}))
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    Ok(())
}

#[tokio::test]
async fn helper_thread_and_linked_retain_tombstones_but_refuse_deleted_typing_and_opted_out_locations()
-> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let (root, reply, external) = fixture.copied_messages().await?;
    for id in [&reply, &root] {
        fixture
            .http
            .post(format!("{}/messages/{id}/delete", fixture.mount))
            .bearer_auth(fixture.auth.0.machine_credential())
            .json(&json!({}))
            .send()
            .await?
            .error_for_status()?;
    }
    for (id, message) in [(&root, ROOT_COPY), (&reply, REPLY_COPY)] {
        let response = fixture.thread_proof(id, "read").send().await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.json::<Value>().await?["copies"][EXTERNAL]["message"], message);
        assert_eq!(
            fixture.thread_proof(id, "typing").send().await?.status(),
            StatusCode::NOT_FOUND
        );
        let response = fixture
            .linked_proof(json!([{"key":KEY,"thread":external,"message":message}]))
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK, "retained linked message");
        let proof: Value = response.json().await?;
        assert_eq!(proof["thread"], root);
        assert_eq!(proof["message"], id.as_str());
    }
    let response=fixture.linked_proof(json!([{"key":KEY,"thread":format!("{KEY}:absent"),"message":null},{"key":KEY,"thread":external,"message":REPLY_COPY}])).send().await?;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "an absent candidate permits the next recorded location"
    );
    fixture.opt_in(false).await?;
    assert_eq!(
        fixture
            .thread_proof(&root, "read")
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?["targets"],
        json!([])
    );
    assert_eq!(
        fixture
            .linked_proof(json!([{"key":KEY,"thread":external,"message":ROOT_COPY}]))
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    Ok(())
}
