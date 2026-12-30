use async_nats::jetstream::{self, kv};
use trogon_nats::{NatsToken, test_support::TlsJetStreamCluster};

use super::*;

fn owner() -> serde_json::Value {
    let key = ["shop", "checkout", "sol", "quinn"].map(hex::encode).join(".");
    json!({
        "publish": [
            "$JS.API.STREAM.INFO.KV_TEAM_INPUT_GRANTS",
            "$JS.API.STREAM.MSG.GET.KV_TEAM_INPUT_GRANTS",
            format!("$KV.TEAM_INPUT_GRANTS.{key}")
        ],
        "subscribe": ["_INBOX.teams.review-grant.>"]
    })
}

fn reader() -> serde_json::Value {
    json!({
        "publish": [
            "$JS.API.STREAM.INFO.KV_TEAM_INPUT_GRANTS",
            "$JS.API.STREAM.MSG.GET.KV_TEAM_INPUT_GRANTS"
        ],
        "subscribe": ["_INBOX.teams.review-grant.>"]
    })
}

#[tokio::test]
async fn owners_issue_check_replace_and_revoke_over_tls() -> Result<()> {
    let setup = NatsToken::new("grant-setup")?;
    let publisher = NatsToken::new("grant-owner")?;
    let checker = NatsToken::new("grant-reader")?;
    let cluster = TlsJetStreamCluster::start(&[
        (setup.clone(), json!({"publish":["$JS.API.>"],"subscribe":["_INBOX.>"]})),
        (publisher.clone(), owner()),
        (checker.clone(), reader()),
    ])
    .await;
    let config = cluster.config(&setup).context("setup")?;
    let admin = jetstream::new(trogon_nats::connect_once(&config, config.auth.clone(), NATS_CONNECT_TIMEOUT).await?);
    admin
        .create_key_value(kv::Config {
            bucket: "TEAM_INPUT_GRANTS".into(),
            num_replicas: 3,
            history: 5,
            ..Default::default()
        })
        .await?;

    let owner_js = connect(&cluster.config(&publisher).context("publisher")?).await?;
    let reader_js = connect(&cluster.config(&checker).context("reader")?).await?;
    let expires_at = now_ms()? + 300_000;

    // Broker-level permission denials can surface as an unconfirmed
    // publication. The owner must still see a virgin key afterwards.
    let input = issue_json(expires_at).to_string();
    let attempt = prepare("demo", Command::Issue, input.as_bytes())?;
    assert!(matches!(
        dispatch(&reader_js, "demo", attempt).await,
        Err(GrantError::Unavailable | GrantError::Denied)
    ));
    let read = prepare("demo", Command::Check, input.as_bytes())?;
    assert!(matches!(
        dispatch(&owner_js, "demo", read).await,
        Err(GrantError::NotFound)
    ));

    let Outcome::Receipt(issued) = dispatch(
        &owner_js,
        "demo",
        prepare("demo", Command::Issue, issue_json(expires_at).to_string().as_bytes())?,
    )
    .await?
    else {
        anyhow::bail!("expected issue receipt");
    };
    assert!(issued.revision() > 0);
    assert_eq!(issued.person_id(), "quinn");

    let conflict = dispatch(
        &owner_js,
        "demo",
        prepare(
            "demo",
            Command::Issue,
            issue_json(expires_at + 1).to_string().as_bytes(),
        )?,
    )
    .await
    .err()
    .context("expected conflict")?;
    assert!(matches!(conflict, GrantError::Conflict));
    assert!(conflict.to_string().contains("do not retry"));
    assert!(!format!("{conflict:?}").contains("quinn"));

    let Outcome::Receipt(checked) = dispatch(
        &reader_js,
        "demo",
        prepare("demo", Command::Check, issue_json(expires_at).to_string().as_bytes())?,
    )
    .await?
    else {
        anyhow::bail!("expected check receipt");
    };
    assert_eq!(checked, issued);

    let renewal = json!({"receipt": checked, "expires_at": expires_at + 60_000});
    let revocation = json!({"receipt": checked});
    for (verb, body) in [(Command::Replace, renewal), (Command::Revoke, revocation)] {
        let attempted = prepare("demo", verb, body.to_string().as_bytes())?;
        assert!(matches!(
            dispatch(&reader_js, "demo", attempted).await,
            Err(GrantError::Unavailable | GrantError::Denied)
        ));
        let read = prepare("demo", Command::Check, input.as_bytes())?;
        let Outcome::Receipt(unchanged) = dispatch(&owner_js, "demo", read).await? else {
            anyhow::bail!("expected unchanged grant");
        };
        assert_eq!(unchanged, issued);
    }

    let mut issued_json = Vec::new();
    write_receipt(&mut issued_json, &issued)?;
    let Outcome::Receipt(renewed) = dispatch(
        &owner_js,
        "demo",
        prepare(
            "demo",
            Command::Replace,
            json!({
                "receipt": serde_json::from_slice::<serde_json::Value>(issued_json.trim_ascii())?,
                "expires_at": expires_at + 60_000,
            })
            .to_string()
            .as_bytes(),
        )?,
    )
    .await?
    else {
        anyhow::bail!("expected replace receipt");
    };
    assert!(renewed.revision() > issued.revision());
    assert_eq!(renewed.expires_at(), expires_at + 60_000);

    let stale = dispatch(
        &owner_js,
        "demo",
        prepare(
            "demo",
            Command::Revoke,
            json!({
                "receipt": serde_json::from_slice::<serde_json::Value>(issued_json.trim_ascii())?,
            })
            .to_string()
            .as_bytes(),
        )?,
    )
    .await
    .err()
    .context("expected stale revoke conflict")?;
    assert!(matches!(stale, GrantError::Conflict));

    let mut renewed_json = Vec::new();
    write_receipt(&mut renewed_json, &renewed)?;
    assert!(matches!(
        dispatch(
            &owner_js,
            "demo",
            prepare(
                "demo",
                Command::Revoke,
                json!({
                    "receipt": serde_json::from_slice::<serde_json::Value>(renewed_json.trim_ascii())?,
                })
                .to_string()
                .as_bytes(),
            )?,
        )
        .await?,
        Outcome::Revoked
    ));

    let missing = dispatch(
        &reader_js,
        "demo",
        prepare(
            "demo",
            Command::Check,
            issue_json(expires_at + 60_000).to_string().as_bytes(),
        )?,
    )
    .await
    .err()
    .context("expected missing grant")?;
    assert!(matches!(missing, GrantError::NotFound));
    Ok(())
}
