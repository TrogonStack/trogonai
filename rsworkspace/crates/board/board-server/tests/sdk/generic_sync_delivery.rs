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
