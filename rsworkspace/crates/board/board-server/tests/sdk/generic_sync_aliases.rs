use anyhow::Context;
use board_server::{VercelBindings, VercelProjectBinding, VercelUserBinding};
use serde_json::{Value, json};

use super::{CHANNEL, Connector, KEY, generic_post};

const PROJECT: &str = "vercel:project:prj_importalias:production";

async fn fixture() -> anyhow::Result<Connector> {
    let connector = Connector::start_with_bindings(VercelBindings {
        projects: vec![VercelProjectBinding {
            project_id: "prj_importalias".into(),
            name: Some("import-host".into()),
            environment: "production".into(),
            workload_id: "machine".into(),
        }],
        users: vec![VercelUserBinding {
            user_id: "separate-person".into(),
            email: None,
            principal_id: "machine".into(),
        }],
        ..Default::default()
    })
    .await?;
    connector
        .register(&connector.token, KEY, "another-provider")
        .send()
        .await?
        .error_for_status()?;
    Ok(connector)
}

#[tokio::test]
async fn imported_project_host_refs_keep_external_actor_display_and_native_storage() -> anyhow::Result<()> {
    let connector = fixture().await?;
    let input = generic_post();
    let imported: Value = connector
        .import(&input)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let root = imported["message"].as_str().context("imported root")?;
    let read = connector.read(&format!("/messages/{root}")).await?;
    let message = &read["message"];
    assert_eq!(message["by"]["principal"], PROJECT);
    assert_eq!(message["by"]["actor"], format!("{PROJECT}+{KEY}:user:author-person"));
    assert_eq!(message["by"]["profile"], format!("{KEY}:user:author-person"));
    assert_eq!(message["author"]["kind"], "external");
    assert_eq!(message["author"]["name"], "External author");
    assert_eq!(message["author"]["handle"], "import-host/author-person");
    assert_eq!(message["author"]["via"]["name"], "import-host");
    assert_eq!(message["author"]["via"]["environment"], "production");
    assert_eq!(message["origin"], input["origin"]);
    let actors = connector.read("/actors").await?;
    for (id, name) in [
        ("author-person", "External author"),
        ("mentioned-person", "Mentioned person"),
    ] {
        let actor = actors["actors"]
            .as_array()
            .context("actors")?
            .iter()
            .find(|actor| actor["id"] == format!("{PROJECT}+{KEY}:user:{id}"))
            .context("canonical imported actor")?;
        assert_eq!(actor["kind"], "external");
        assert_eq!(actor["name"], name);
        assert_eq!(actor["via"]["name"], "import-host");
    }
    let state = connector
        .fixture
        .store
        .thread_state(&connector.fixture.board, root)
        .await?;
    let message = state.root().context("native imported root")?;
    assert_eq!(message.author, format!("machine+{KEY}:user:author-person"));
    assert!(
        message
            .sync_import
            .as_option()
            .context("native provenance")?
            .mentioned
            .contains_key(&format!("machine+{KEY}:user:mentioned-person"))
    );
    Ok(())
}

#[tokio::test]
async fn imported_project_exact_mentions_project_only_recorded_tokens_and_keep_code_and_text_native()
-> anyhow::Result<()> {
    let connector = fixture().await?;
    let native = format!("machine+{KEY}:user:mentioned-person");
    let mut input = generic_post();
    let tail = format!(
        " Literal {native}; code `@[{native}]`; unknown @[machine+{KEY}:user:unknown]; escaped \\@[{native}]\n```text\n@[{native}]\n```"
    );
    input["text"] = json!(format!("Hello @[{KEY}:user:mentioned-person]{tail}"));
    let imported: Value = connector
        .import(&input)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let root = imported["message"].as_str().context("imported root")?;
    let read = connector.read(&format!("/messages/{root}")).await?;
    assert_eq!(
        read["message"]["text"],
        format!("Hello @[{PROJECT}+{KEY}:user:mentioned-person]{tail}")
    );
    let state = connector
        .fixture
        .store
        .thread_state(&connector.fixture.board, root)
        .await?;
    assert_eq!(
        state
            .root()
            .context("native root")?
            .content
            .as_option()
            .context("native content")?
            .markdown,
        format!("Hello @[{native}]{tail}")
    );
    let listed: Value = connector
        .http
        .get(format!("{}/threads", connector.fixture.mount))
        .bearer_auth(&connector.token)
        .query(&[
            ("channel", CHANNEL),
            ("mentions", &format!("{PROJECT}+{KEY}:user:mentioned-person")),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(
        listed["threads"]
            .as_array()
            .context("filtered threads")?
            .iter()
            .any(|thread| thread["message"]["id"] == root)
    );
    Ok(())
}

#[tokio::test]
async fn imported_project_event_actor_keeps_its_external_display_and_host_reference() -> anyhow::Result<()> {
    let connector = fixture().await?;
    let imported: Value = connector
        .import(&generic_post())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let root = imported["message"].as_str().context("imported root")?;
    let feed = connector.read(&format!("/events?re={root}&last=10")).await?;
    let event = feed["events"]
        .as_array()
        .context("import events")?
        .iter()
        .find(|event| event["type"] == "message.posted" && event["message"]["id"] == root)
        .context("import event")?;
    assert_eq!(event["actor"]["id"], format!("{PROJECT}+{KEY}:user:author-person"));
    assert_eq!(event["actor"]["kind"], "external");
    assert_eq!(event["actor"]["name"], "External author");
    assert_eq!(event["actor"]["handle"], "import-host/author-person");
    assert_eq!(event["actor"]["via"]["name"], "import-host");
    assert_eq!(event["message"]["author"]["kind"], "external");
    Ok(())
}
