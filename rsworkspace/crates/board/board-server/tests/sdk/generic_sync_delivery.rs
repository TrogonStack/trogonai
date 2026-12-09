use anyhow::Context;
use reqwest::StatusCode;
use serde_json::{Value, json};

use super::{CHANNEL, Connector, KEY, generic_post};

#[tokio::test]
async fn generic_delivery_http_preserves_targets_copies_and_all_receipt_variants() -> anyhow::Result<()> {
    let connector = Connector::start().await?;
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
    let root = imported["message"].as_str().context("imported root")?;
    let source = format!("{KEY}:workspace/project:discussion");
    let path = format!("/sync/threads/{root}");
    let link = connector.read(&path).await?;
    assert_eq!(link["root"], root);
    assert_eq!(link["channel"], CHANNEL);
    assert_eq!(link["targets"], json!([source]));
    let copies = connector.read(&format!("/sync/copies?message={root}")).await?;
    assert_eq!(copies["copies"][root][&source]["message"], "comment/one");
    let target = format!("{KEY}:destination");
    let receipt = json!({"kind":"thread","message":root,"target":target,"targetKind":"channel","cause":"request"});
    let send = async |body: &Value| -> anyhow::Result<Value> {
        let response = connector
            .http
            .post(format!("{}/sync/receipts", connector.fixture.mount))
            .bearer_auth(&connector.token)
            .json(body)
            .send()
            .await?;
        let status = response.status();
        let body: Value = response.json().await?;
        assert_eq!(status, StatusCode::OK, "receipt response: {body}");
        Ok(body)
    };
    assert_eq!(send(&receipt).await?, json!({"ok":true,"attached":true}));
    assert_eq!(send(&receipt).await?, json!({"ok":true,"attached":false}));
    let external = json!({"thread":format!("{target}:new-thread"),"message":"copy/root"});
    send(&json!({"kind":"failed","message":root,"target":target,"error":"temporary refusal"})).await?;
    send(&json!({"kind":"message","message":root,"target":target,"external":external})).await?;
    let copies = connector.read(&format!("/sync/copies?message={root}")).await?;
    assert_eq!(copies["copies"][root][&target], external);
    send(&json!({"kind":"files","message":root,"target":target,"files":null})).await?;
    let copies = connector.read(&format!("/sync/copies?message={root}")).await?;
    assert_eq!(copies["copies"][root][&target]["files"], Value::Null);
    assert!(copies["copies"][root][&target].get("files").is_some());
    send(&json!({"kind":"files","message":root,"target":target,"files":["ignored/replay"]})).await?;
    let file_target = format!("{KEY}:files-destination");
    send(&json!({"kind":"thread","message":root,"target":file_target,"targetKind":"channel","cause":"config"})).await?;
    let file_copy = json!({"thread":format!("{file_target}:copy"),"message":"copied/root"});
    send(&json!({"kind":"message","message":root,"target":file_target,"external":file_copy,"files":null})).await?;
    send(&json!({"kind":"files","message":root,"target":file_target,"files":["external/file"]})).await?;
    send(&json!({"kind":"files","message":root,"target":file_target,"files":["ignored/replay"]})).await?;
    send(&json!({"kind":"message","message":root,"target":file_target,"external":file_copy,"files":["ignored/message-replay"]})).await?;
    assert_eq!(
        connector.read(&format!("/sync/copies?message={root}")).await?["copies"][root][&target]["files"],
        Value::Null
    );
    assert_eq!(connector.read(&path).await?["external"][&target], external["thread"]);
    assert_eq!(
        connector.read(&format!("/sync/copies?message={root}")).await?["copies"][root][&file_target]["files"],
        json!(["external/file"])
    );
    let found = connector
        .read(&format!(
            "/sync/find?thread={}&message=copy%2Froot",
            external["thread"].as_str().unwrap()
        ))
        .await?;
    assert_eq!(found, json!({"thread":root,"message":root}));
    connector.opt_in(false).await?;
    let denied = connector
        .http
        .post(format!("{}/sync/receipts", connector.fixture.mount))
        .bearer_auth(&connector.token)
        .json(&receipt)
        .send()
        .await?;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn generic_sync_status_reports_retained_targets_copies_and_delivery_errors() -> anyhow::Result<()> {
    let connector = Connector::start().await?;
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
    let root = imported["message"].as_str().context("imported root")?;
    let source = format!("{KEY}:workspace/project:discussion");
    let copied_target = format!("{KEY}:copied-destination");
    let failed_target = format!("{KEY}:failed-destination");
    let send = async |body: &Value| -> anyhow::Result<()> {
        connector
            .http
            .post(format!("{}/sync/receipts", connector.fixture.mount))
            .bearer_auth(&connector.token)
            .json(body)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    };
    send(&json!({"kind":"thread","message":root,"target":copied_target,"targetKind":"thread","cause":"request"}))
        .await?;
    let external = json!({"thread":format!("{copied_target}:new-thread"),"message":"copy/root"});
    send(&json!({"kind":"message","message":root,"target":copied_target,"external":external})).await?;
    send(&json!({"kind":"thread","message":root,"target":failed_target,"targetKind":"channel","cause":"request"}))
        .await?;
    send(&json!({"kind":"failed","message":root,"target":failed_target,"error":"temporary refusal"})).await?;

    let response = connector
        .http
        .get(format!("{}/messages/{root}/sync", connector.fixture.mount))
        .bearer_auth(&connector.token)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let status: Value = response.json().await?;
    let targets = status["targets"].as_array().context("sync targets")?;
    let target = |id: &str| {
        targets
            .iter()
            .find(|row| row["target"] == id)
            .unwrap_or_else(|| panic!("missing sync target {id}: {status}"))
    };
    assert_eq!(
        target(&source),
        &json!({
            "target": source,
            "key": KEY,
            "thread": format!("{KEY}:workspace/project:discussion:review"),
            "message": "comment/one",
            "url": Value::Null,
            "undelivered": Value::Null,
        })
    );
    assert_eq!(
        target(&copied_target),
        &json!({
            "target": copied_target,
            "key": KEY,
            "thread": external["thread"],
            "message": "copy/root",
            "url": Value::Null,
            "undelivered": Value::Null,
        })
    );
    assert_eq!(
        target(&failed_target),
        &json!({
            "target": failed_target,
            "key": KEY,
            "thread": Value::Null,
            "message": Value::Null,
            "url": Value::Null,
            "undelivered": "temporary refusal",
        })
    );

    let missing = connector
        .http
        .get(format!("{}/messages/thr-missing/sync", connector.fixture.mount))
        .bearer_auth(&connector.token)
        .send()
        .await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let unreadable = connector
        .http
        .get(format!("{}/messages/{root}/sync", connector.fixture.mount))
        .bearer_auth(&connector.fixture.auth.observer)
        .send()
        .await?;
    assert_eq!(unreadable.status(), StatusCode::NOT_FOUND);
    let linked = connector
        .http
        .get(format!("{}/links", connector.fixture.mount))
        .bearer_auth(&connector.token)
        .query(&[("url", "https://conformance.invalid/unknown")])
        .send()
        .await?;
    assert_eq!(linked.status(), StatusCode::NOT_FOUND);
    assert_eq!(linked.json::<Value>().await?["error"]["code"], "message_not_found");
    Ok(())
}
