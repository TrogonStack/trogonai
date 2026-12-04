use anyhow::{Context, Result};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

const CHANNEL: &str = "ci/grant-audit/result";

pub(super) async fn assert_attribution(
    client: &Client,
    mount: &str,
    workflow: &str,
    manager: &str,
    manager_grant: &Value,
) -> Result<()> {
    let grants = format!("{mount}/grants");
    let created = client
        .post(&grants)
        .bearer_auth(workflow)
        .header("x-board-profile", "Grant-Bot")
        .json(&json!({
            "principals":[{"kind":"github","repository":"acme/board-fixture","branch":"grant-audit"}],
            "can":{(CHANNEL):["read"]}
        }))
        .send()
        .await?;
    let status = created.status();
    let created: Value = created.json().await?;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let created = &created["grant"];
    assert_eq!(created["by"], "github:repo:123456+grant-bot");
    let id = created["id"].as_str().context("audited grant ID")?;
    assert!(created["at"].is_string());

    let list = async || -> Result<Vec<Value>> {
        let rows: Value = client
            .get(&grants)
            .bearer_auth(manager)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let rows = rows["grants"].as_array().context("grant list")?;
        assert!(rows.contains(manager_grant));
        Ok(rows.clone())
    };
    assert!(list().await?.contains(created));

    let updated: Value = client
        .post(format!("{grants}/{id}/update"))
        .bearer_auth(workflow)
        .header("x-board-profile", "Reviewer")
        .json(&json!({"can":{(CHANNEL):["read","post"]}}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let updated = &updated["grant"];
    assert_eq!(updated["by"], "github:repo:123456+reviewer");
    assert_eq!(updated["id"], id);
    assert!(updated["at"].is_string());
    assert!(list().await?.contains(updated));
    Ok(())
}
