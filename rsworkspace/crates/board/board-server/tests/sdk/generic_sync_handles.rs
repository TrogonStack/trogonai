use anyhow::Context;
use serde_json::{Value, json};

use super::{CHANNEL, Connector, KEY, author};

#[tokio::test]
async fn generic_actor_handles_match_the_stock_typable_imported_handle_contract() -> anyhow::Result<()> {
    let connector = Connector::start().await?;
    connector
        .register(&connector.token, KEY, "another-provider")
        .send()
        .await?
        .error_for_status()?;
    let cases = [
        ("U1", "Jürgen Ubl".into(), "machine/jurgen-ubl".into()),
        ("U0MALTE", "---🦜___".into(), "machine/user-u0malte".into()),
        ("U3", "Ｆｕｌｌ Width ①".into(), "machine/full-width-1".into()),
        ("U4", "a".repeat(200), format!("machine/{}", "a".repeat(120))),
    ];
    for (index, (id, handle, expected)) in cases.into_iter().enumerate() {
        let mut who = author(id, "External actor");
        who["handle"] = Value::String(handle);
        let body = json!({"op":"post","from":KEY,"channel":CHANNEL,
            "id":format!("generic-handle-{index}"),"author":who,
            "text":"Imported handle","noSync":true,
            "origin":{"thread":format!("{KEY}:room:handle-{index}"),"message":"one","subthread":null,"context":null}});
        let imported: Value = connector.import(&body).send().await?.error_for_status()?.json().await?;
        let root = imported["message"].as_str().context("handle import")?;
        let read = connector.read(&format!("/messages/{root}")).await?;
        assert_eq!(read["message"]["author"]["handle"], expected);
        let actors = connector.read("/actors").await?;
        let actor = actors["actors"]
            .as_array()
            .context("actor directory")?
            .iter()
            .find(|actor| actor["id"] == format!("machine+{KEY}:user:{id}"))
            .context("imported actor")?;
        assert_eq!(actor["handle"], expected);
    }
    Ok(())
}
