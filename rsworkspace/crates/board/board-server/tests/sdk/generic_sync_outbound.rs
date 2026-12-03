use anyhow::Context;
use reqwest::StatusCode;
use serde_json::{Value, json};

use super::{CHANNEL, Connector, KEY, generic_post};

#[tokio::test]
async fn generic_sync_matches_native_roots_and_changes_with_current_authority_and_echo_suppression()
-> anyhow::Result<()> {
    let connector = Connector::start().await?;
    connector.mutate(json!({"grant":{"id":"generic-native-reactor","pattern":CHANNEL,"grantee":{"workload":"machine"},"permissions":["PERMISSION_READ","PERMISSION_POST","PERMISSION_REACT"]}})).await?;
    connector
        .register(&connector.token, KEY, "another-provider")
        .send()
        .await?
        .error_for_status()?;
    let post = async |text: &str, no_sync: bool| -> anyhow::Result<Value> {
        Ok(connector
            .http
            .post(format!("{}/messages", connector.fixture.mount))
            .bearer_auth(&connector.token)
            .json(&json!({"channel":CHANNEL,"text":text,"noSync":no_sync}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    post("Board-only root", true).await?;
    let mut imported = generic_post();
    imported["noSync"] = json!(false);
    connector.import(&imported).send().await?.error_for_status()?;
    let posted = post("Board-started root", false).await?;
    assert_eq!(
        posted["message"]["noSync"], false,
        "ordinary root posts must retain their explicit sync eligibility"
    );
    let root = posted["message"]["id"].as_str().context("native root")?;
    let matches = connector.read("/watchers/matches?wait=0").await?;
    let items = matches["matches"].as_array().context("matches")?;
    assert_eq!(items.len(), 1, "only the ordinary native root is exportable: {matches}");
    assert_eq!(items[0]["watcher"], "@sync");
    assert_eq!(items[0]["event"]["message"]["id"], root);
    assert_eq!(items[0]["event"]["type"], "message.posted");
    let ack = async |item: &Value| -> anyhow::Result<()> {
        connector
            .http
            .post(format!(
                "{}/watchers/matches/{}/ack",
                connector.fixture.mount,
                item["id"].as_str().context("match id")?
            ))
            .bearer_auth(&connector.token)
            .json(&json!({"lease":item["lease"]}))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    };
    ack(&items[0]).await?;
    for (operation, body, event) in [
        ("edit", json!({"text":"Changed native root"}), "message.edited"),
        ("reactions", json!({"emoji":"rocket"}), "reaction.added"),
        ("delete", json!({}), "message.deleted"),
    ] {
        let response = connector
            .http
            .post(format!("{}/messages/{root}/{operation}", connector.fixture.mount))
            .bearer_auth(&connector.token)
            .json(&body)
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK, "native {operation}");
        let page = connector.read("/watchers/matches?wait=0").await?;
        let items = page["matches"].as_array().context("change matches")?;
        assert_eq!(
            items.len(),
            1,
            "the {operation} must be exportable exactly once: {page}"
        );
        assert_eq!(items[0]["event"]["type"], event);
        ack(&items[0]).await?;
    }
    let pending = post("Pending before opt-out", false).await?;
    connector.opt_in(false).await?;
    assert_eq!(connector.read("/watchers/matches?wait=0").await?["matches"], json!([]));
    assert!(pending["message"]["id"].is_string());
    Ok(())
}
