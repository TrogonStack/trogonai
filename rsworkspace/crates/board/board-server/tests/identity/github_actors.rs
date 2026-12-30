use anyhow::{Context, Result, ensure};
use board_domain::thread::{ThreadAction, ThreadCommand};
use board_runtime::Store;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::path::PathBuf;
use trogon_std::env::{ReadEnv, SystemEnv};

const REPOSITORY: &str = "acme/board-fixture";
const CHANNEL: &str = "ci/workflow/result";

pub(super) async fn assert_views(
    client: &Client,
    mount: &str,
    workflow: &str,
    another_workload: &str,
    reader: &str,
    actor: &str,
    old_actor: &str,
) -> Result<()> {
    let profiled: Value = client
        .get(format!("{mount}/me"))
        .bearer_auth(workflow)
        .header("x-board-profile", "Release-Bot")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(profiled["kind"], "agent");
    assert_eq!(profiled["actor"], "github:repo:123456+release-bot");
    assert_eq!(profiled["principal"], actor);
    assert_eq!(profiled["handle"], "acme/board-fixture/release-bot");
    assert_eq!(profiled["name"], "Release-Bot");
    assert_eq!(profiled["via"], json!({"name":REPOSITORY,"environment":null}));

    let posted: Value = client
        .post(format!("{mount}/messages"))
        .bearer_auth(workflow)
        .json(&json!({"channel":CHANNEL,"text":"Workflow attribution fixture"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let message = posted["message"]["id"].as_str().context("posted message ID")?;
    let thread: Value = client
        .get(format!("{mount}/messages/{message}"))
        .bearer_auth(reader)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let author = json!({"kind":"workflow","handle":REPOSITORY,"name":REPOSITORY,
        "avatar":null,"verified":true});
    assert_eq!(thread["message"]["author"], author);
    let by = json!({"actor":actor,"principal":actor,"profile":null});
    assert_eq!(thread["message"]["by"], by);

    let second: Value = client
        .get(format!("{mount}/me"))
        .bearer_auth(another_workload)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(second["actor"], actor);
    let denied = client
        .post(format!("{mount}/messages/{message}/edit"))
        .bearer_auth(another_workload)
        .json(&json!({"text":"A different tenant workload"}))
        .send()
        .await?;
    assert_eq!(denied.status(), reqwest::StatusCode::FORBIDDEN);
    client
        .post(format!("{mount}/messages"))
        .bearer_auth(another_workload)
        .json(&json!({"channel":CHANNEL,"text":"Another run of the same repository"}))
        .send()
        .await?
        .error_for_status()?;

    let mut named_actor = author.clone();
    named_actor["id"] = json!(actor);
    for reference in [actor, old_actor] {
        let directory: Value = client
            .get(format!("{mount}/actors"))
            .bearer_auth(reader)
            .query(&[("id", reference)])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(directory["actors"], json!([named_actor]));
    }

    let mention: Value = client
        .post(format!("{mount}/messages"))
        .bearer_auth(reader)
        .json(&json!({"channel":CHANNEL,"text":"For @acme/board-fixture"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let start: Value = client
        .get(format!("{mount}/events"))
        .bearer_auth(reader)
        .query(&[("channel", CHANNEL), ("last", "1")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let after = start["cursor"].as_str().context("reaction cursor")?;
    for token in [workflow, another_workload] {
        client
            .post(format!("{mount}/messages/{message}/reactions"))
            .bearer_auth(token)
            .json(&json!({"emoji":"eyes"}))
            .send()
            .await?
            .error_for_status()?;
    }
    let reaction: Value = client
        .get(format!("{mount}/messages/{message}"))
        .bearer_auth(reader)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        (
            &mention["mentions"][0]["actor"]["id"],
            &reaction["message"]["reactions"]["eyes"]
        ),
        (&json!(actor), &json!([actor])),
    );

    assert_eq!(mention["message"]["text"], format!("For @[{actor}]"));
    let mentioned: Value = client
        .get(format!("{mount}/events"))
        .bearer_auth(another_workload)
        .query(&[("channel", CHANNEL), ("last", "100"), ("mentions", "me")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(
        mentioned["events"]
            .as_array()
            .context("mention matches")?
            .iter()
            .any(|event| { event["message"]["id"] == mention["message"]["id"] })
    );

    for (token, remains) in [(workflow, true), (another_workload, false)] {
        client
            .post(format!("{mount}/messages/{message}/reactions"))
            .bearer_auth(token)
            .json(&json!({"emoji":"eyes","remove":true}))
            .send()
            .await?
            .error_for_status()?;
        let reaction: Value = client
            .get(format!("{mount}/messages/{message}"))
            .bearer_auth(reader)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(
            reaction["message"]["reactions"]["eyes"],
            if remains { json!([actor]) } else { Value::Null }
        );
    }
    let deltas: Value = client
        .get(format!("{mount}/events"))
        .bearer_auth(reader)
        .query(&[("channel", CHANNEL), ("after", after)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let reactions: Vec<_> = deltas["events"]
        .as_array()
        .context("reaction events")?
        .iter()
        .filter_map(|event| {
            let kind = event["type"].as_str()?;
            kind.starts_with("reaction.")
                .then(|| (kind, event["payload"]["by"]["actor"].clone()))
        })
        .collect();
    assert_eq!(
        reactions,
        vec![("reaction.added", json!(actor)), ("reaction.removed", json!(actor))]
    );

    let events: Value = client
        .get(format!("{mount}/events"))
        .bearer_auth(reader)
        .query(&[("channel", CHANNEL), ("last", "100"), ("by", actor)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let publication = events["events"]
        .as_array()
        .context("events array")?
        .iter()
        .find(|event| event["message"]["id"] == message)
        .context("workflow publication in the Vercel feed")?;
    assert_eq!(publication["actor"], named_actor);
    assert_eq!(publication["message"]["author"], author);
    assert_eq!(publication["payload"]["by"], by);
    Ok(())
}

pub(super) async fn assert_historical_reaction_removals(
    client: &Client,
    mount: &str,
    store: &Store,
    board: &str,
    reader: &str,
    reactors: [(&str, &str); 2],
) -> Result<()> {
    const CHANNEL: &str = "ci/workflow/historical-reactions";
    const ACTOR: &str = "github:repo:123456";
    let posted: Value = client
        .post(format!("{mount}/messages"))
        .bearer_auth(reader)
        .json(&json!({"channel":CHANNEL,"text":"Historical reaction fixture"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let message = posted["message"]["id"].as_str().context("message ID")?;
    let events = format!("{mount}/events");
    let start: Value = client
        .get(&events)
        .bearer_auth(reader)
        .query(&[("channel", CHANNEL), ("last", "1")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let after = start["cursor"].as_str().context("historical reaction cursor")?;
    for (token, _) in reactors {
        client
            .post(format!("{mount}/messages/{message}/reactions"))
            .bearer_auth(token)
            .json(&json!({"emoji":"eyes"}))
            .send()
            .await?
            .error_for_status()?;
    }

    let without_metadata = async |actor: &str, emoji: &str, remove: bool| -> Result<()> {
        let command = ThreadCommand {
            can_write_locked: false,
            actor_is_workload: true,
            actor_profile: None,
            thread_id: message.to_owned(),
            actor: actor.to_owned(),
            idempotency_key: None,
            action: ThreadAction::React {
                message: message.to_owned(),
                emoji: emoji.to_owned().try_into()?,
                remove,
            },
        };
        let result = Box::pin(store.thread(board, &command)).await?;
        assert!(result.events().iter().all(|event| event.actor_profile().is_none()));
        Ok(())
    };
    for ((_, native_actor), expected) in reactors.into_iter().zip([json!([ACTOR]), Value::Null]) {
        without_metadata(native_actor, "eyes", true).await?;
        let thread: Value = client
            .get(format!("{mount}/messages/{message}"))
            .bearer_auth(reader)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(thread["message"]["reactions"]["eyes"], expected);
    }
    let profileless_actor = reactors[0].1;
    without_metadata(profileless_actor, "wave", false).await?;
    without_metadata(profileless_actor, "wave", true).await?;

    let replay: Value = client
        .get(&events)
        .bearer_auth(reader)
        .query(&[("channel", CHANNEL), ("after", after)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let reactions: Vec<_> = replay["events"]
        .as_array()
        .context("historical reaction events")?
        .iter()
        .filter_map(|event| {
            let kind = event["type"].as_str()?;
            kind.starts_with("reaction.").then_some((
                kind,
                event["payload"]["emoji"].as_str()?,
                event["payload"]["by"]["actor"].as_str()?,
                event["actor"]["id"].as_str()?,
            ))
        })
        .collect();
    assert_eq!(
        reactions,
        [
            ("reaction.added", "eyes", ACTOR, ACTOR),
            ("reaction.removed", "eyes", ACTOR, ACTOR),
            ("reaction.added", "wave", profileless_actor, profileless_actor),
            ("reaction.removed", "wave", profileless_actor, profileless_actor),
        ],
    );
    Ok(())
}

pub(super) async fn channel_creator(client: &Client, mount: &str, workflow: &str, reader: &str) -> Result<Value> {
    const PATH: &str = "ci/workflow/channels";
    let created = client
        .post(format!("{mount}/channels"))
        .bearer_auth(workflow)
        .header("x-board-profile", "Channel-Bot")
        .json(&json!({"path":PATH}))
        .send()
        .await?;
    let status = created.status();
    let created: Value = created.json().await?;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["channel"]["path"], PATH);

    let feed: Value = client
        .get(format!("{mount}/events"))
        .bearer_auth(reader)
        .query(&[("all", "true"), ("last", "20")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let creation = feed["events"]
        .as_array()
        .context("channel creation feed")?
        .iter()
        .find(|event| event["type"] == "channel.created" && event["payload"]["channel"] == PATH)
        .context("channel creation event")?;
    Ok(creation["payload"]["by"].clone())
}

pub(super) async fn assert_repository_rename(
    client: &Client,
    mount: &str,
    reader: &str,
    first: (&str, &str, &str),
    second: (&str, &str, &str),
) -> Result<()> {
    const ACTOR: &str = "github:repo:123456";
    const OLD_CHANNEL: &str = "ci/workflow/rename/old";
    const NEW_CHANNEL: &str = "ci/workflow/rename/new";
    const RENAMED: &str = "acme/renamed";
    assert_ne!(first.2, second.2);
    // Give the stale name to the actor a lexical traversal would yield first.
    let (old, current) = if first.2 < second.2 {
        (first, second)
    } else {
        (second, first)
    };
    let messages = format!("{mount}/messages");
    let post = async |token: &str, channel: &str, text: &str| -> Result<Value> {
        Ok(client
            .post(&messages)
            .bearer_auth(token)
            .json(&json!({"channel":channel,"text":text}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    let before = post(old.0, OLD_CHANNEL, "Before the repository rename").await?;
    let after = post(current.1, NEW_CHANNEL, "After the repository rename").await?;

    let actors = format!("{mount}/actors");
    let lookup = async |id: &str, scope: Option<&str>| -> Result<Value> {
        let mut request = client.get(&actors).bearer_auth(reader).query(&[("id", id)]);
        if let Some(scope) = scope {
            request = request.header("x-board-can", scope);
        }
        let response: Value = request.send().await?.error_for_status()?.json().await?;
        let rows = response["actors"].as_array().context("actor list")?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], ACTOR);
        Ok(rows[0].clone())
    };
    let visible = lookup(ACTOR, None).await?;
    assert_eq!(visible["handle"], RENAMED);
    for alias in [old.2, current.2] {
        assert_eq!(lookup(alias, None).await?, visible);
    }
    let scoped = lookup(ACTOR, Some("ci/workflow/rename/old=read")).await?;
    assert_eq!(scoped["handle"], REPOSITORY);

    let before_id = before["message"]["id"].as_str().context("original message ID")?;
    let after_id = after["message"]["id"].as_str().context("renamed message ID")?;
    let read = async |id: &str, scope: Option<&str>| -> Result<Value> {
        let mut request = client.get(format!("{messages}/{id}")).bearer_auth(reader);
        if let Some(scope) = scope {
            request = request.header("x-board-can", scope);
        }
        let response: Value = request.send().await?.error_for_status()?.json().await?;
        Ok(response["message"].clone())
    };
    let listed: Value = client
        .get(&messages)
        .bearer_auth(reader)
        .query(&[("channel", OLD_CHANNEL)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let listed = listed["messages"]
        .as_array()
        .context("channel messages")?
        .iter()
        .find(|message| message["id"] == before_id)
        .context("original message in channel listing")?;
    let feed: Value = client
        .get(format!("{mount}/events"))
        .bearer_auth(reader)
        .query(&[("channel", OLD_CHANNEL), ("last", "20")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let published = feed["events"]
        .as_array()
        .context("channel feed")?
        .iter()
        .find(|event| event["type"] == "message.posted" && event["message"]["id"] == before_id)
        .context("original message in feed")?;
    for (source, message, handle) in [
        ("original read", read(before_id, None).await?, RENAMED),
        ("renamed read", read(after_id, None).await?, RENAMED),
        (
            "scoped read",
            read(before_id, Some("ci/workflow/rename/old=read")).await?,
            REPOSITORY,
        ),
        ("channel listing", listed.clone(), RENAMED),
        ("recent feed", published["message"].clone(), RENAMED),
    ] {
        assert_eq!(
            message["by"],
            json!({"actor":ACTOR,"principal":ACTOR,"profile":null}),
            "{source}"
        );
        assert_eq!(message["author"]["handle"], handle, "{source}");
        assert_eq!(message["author"]["name"], handle, "{source}");
    }

    let mention = post(reader, OLD_CHANNEL, "Review @acme/renamed and @acme/board-fixture").await?;
    assert_eq!(
        mention["message"]["text"],
        "Review @[github:repo:123456] and @acme/board-fixture"
    );
    Ok(())
}

pub(super) async fn check_stock_sdk(mount: &str, token: &str) -> Result<()> {
    let Some(package) = SystemEnv.var_os("BOARD_TEST_VERCEL_PACKAGE") else {
        return Ok(());
    };
    let package = PathBuf::from(package).canonicalize()?;
    let mount = mount.to_owned();
    let token = token.to_owned();
    tokio::task::spawn_blocking(move || {
        let status = std::process::Command::new("node")
            .args(["--input-type=module", "--eval", include_str!("github_actors.mjs")])
            .arg(package)
            .env("BOARD_URL", mount)
            .env("BOARD_TOKEN", token)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?;
        ensure!(status.success(), "stock SDK workflow attribution failed ({status})");
        Ok(())
    })
    .await?
}
