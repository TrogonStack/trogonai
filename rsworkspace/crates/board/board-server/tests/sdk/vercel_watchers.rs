use super::{api, vercel_schemas_tests::Fixture};
use anyhow::{Context, ensure};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::path::PathBuf;
use trogon_std::env::{ReadEnv, SystemEnv};

#[tokio::test]
async fn vercel_watcher_registration_and_claim_reject_scope_and_wakeups() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let http = Client::new();
    let watchers = format!("{}/watchers", fixture.mount);
    let matches = format!("{watchers}/matches");
    let auth = &fixture.auth.owner;
    assert_eq!(http.get(&watchers).send().await?.status(), StatusCode::UNAUTHORIZED);
    let missing = http.get(&matches).bearer_auth(auth).send().await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(missing.json::<Value>().await?["error"]["code"], "no_registration");
    for request in [
        http.post(&watchers)
            .json(&json!({"watch":{"review":{"tail":"releases"}}})),
        http.get(&matches),
        http.post(format!("{matches}/example/ack"))
            .json(&json!({"lease":"test"})),
    ] {
        let scoped = request
            .header("x-board-can", "releases=read,post")
            .bearer_auth(auth)
            .send()
            .await?;
        assert_eq!(scoped.status(), StatusCode::FORBIDDEN);
        assert_eq!(scoped.json::<Value>().await?["error"]["code"], "forbidden");
    }
    let register = |body: Value| http.post(&watchers).bearer_auth(auth).json(&body).send();
    for registration in [
        json!({"watch":{},"path":"relative"}),
        json!({"watch":{},"path":"/wake?query"}),
        json!({"watch":{},"path":"/wake#fragment"}),
        json!({"watch":{},"path":format!("/{}", "🦀".repeat(150))}),
        json!({"watch":{},"path":"/wake","url":"https://example.invalid"}),
        json!({"watch":{},"branch":"preview"}),
        json!({"watch":{},"path":"/wake","branch":""}),
        json!({"watch":{},"path":"/wake","branch":"🦀".repeat(128)}),
        json!({"watch":{},"path":"/wake","branch":true}),
        json!({"watch":{},"url":"http://example.invalid"}),
        json!({"watch":{},"url":"https://"}),
        json!({"watch":{},"url":format!("https://example.invalid/{}", "a".repeat(500))}),
    ] {
        let rejected = register(registration.clone()).await?;
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST, "{registration}");
        assert_eq!(rejected.json::<Value>().await?["error"]["code"], "invalid_request");
    }
    for (registration, code) in [
        (
            json!({"watch":{},"url":"https://example.invalid","path":null,"branch":null}),
            "no_wake_by_url",
        ),
        (
            json!({"watch":{},"path":"/wake","branch":"preview","url":null}),
            "no_wake_by_path",
        ),
    ] {
        let rejected = register(registration).await?;
        assert_eq!(rejected.status(), StatusCode::NOT_IMPLEMENTED);
        assert_eq!(rejected.json::<Value>().await?["error"]["code"], code);
    }
    let invalid = http
        .post(&watchers)
        .bearer_auth(auth)
        .json(&json!({"watch":{"review":{"tail":"releases --unknown=true"}}}))
        .send()
        .await?;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    assert_eq!(invalid.json::<Value>().await?["error"]["code"], "bad_watcher");
    Ok(())
}

#[tokio::test]
#[ignore = "requires BOARD_TEST_VERCEL_PACKAGE pointing to an installed @vercel/board package"]
async fn stock_vercel_sdk_registers_and_pulls_fenced_watch_matches() -> anyhow::Result<()> {
    let package = PathBuf::from(
        SystemEnv
            .var_os("BOARD_TEST_VERCEL_PACKAGE")
            .context("set BOARD_TEST_VERCEL_PACKAGE to the installed @vercel/board directory")?,
    )
    .canonicalize()?;
    let fixture = Fixture::start().await?;
    let mount = fixture.mount.clone();
    let auth = fixture.auth.clone();
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new("node")
            .args(["--input-type=module", "--eval", include_str!("vercel_watchers.mjs")])
            .arg(package)
            .env("BOARD_URL", mount)
            .env("BOARD_TOKEN", &auth.owner)
            .output()
    })
    .await??;
    ensure!(
        output.status.success(),
        "stock Vercel SDK watcher checks failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).replace(&fixture.auth.owner, "[credential]")
    );
    Ok(())
}

#[tokio::test]
async fn watcher_withholds_queued_matches_after_read_revocation() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    fixture
        .mutate(api::mutate_board_request::Action::Grant(Box::new(api::Grant {
            id: "owner-releases".into(),
            pattern: "releases".into(),
            grantee: buffa::MessageField::some(api::Grantee {
                target: Some(api::grantee::Target::Person("owner".into())),
                ..Default::default()
            }),
            permissions: vec![api::Permission::Read.into(), api::Permission::Post.into()],
            ..Default::default()
        })))
        .await?;
    let grant = || {
        api::mutate_board_request::Action::Grant(Box::new(api::Grant {
            id: "observer-releases".into(),
            pattern: "releases".into(),
            grantee: buffa::MessageField::some(api::Grantee {
                target: Some(api::grantee::Target::Person("observer".into())),
                ..Default::default()
            }),
            permissions: vec![api::Permission::Read.into()],
            ..Default::default()
        }))
    };
    fixture.mutate(grant()).await?;

    let http = Client::new();
    let watchers = format!("{}/watchers", fixture.mount);
    let observer = &fixture.auth.observer;
    let owner = &fixture.auth.owner;
    http.post(&watchers)
        .bearer_auth(observer)
        .json(&json!({"watch":{"review":{"tail":"releases"}}}))
        .send()
        .await?
        .error_for_status()?;

    let messages = format!("{}/messages", fixture.mount);
    for text in ["first match", "match queued under the old grant"] {
        http.post(&messages)
            .bearer_auth(owner)
            .json(&json!({"channel":"releases","text":text}))
            .send()
            .await?
            .error_for_status()?;
    }

    let pull = |limit: usize| {
        http.get(format!("{watchers}/matches?limit={limit}"))
            .bearer_auth(observer)
    };
    let first: Value = pull(1).send().await?.error_for_status()?.json().await?;
    assert_eq!(first["matches"].as_array().context("matches array")?.len(), 1);
    fixture
        .mutate(api::mutate_board_request::Action::RevokeGrantId(
            "observer-releases".into(),
        ))
        .await?;
    let revoked: Value = pull(10).send().await?.error_for_status()?.json().await?;
    assert_eq!(revoked["matches"], json!([]));

    fixture.mutate(grant()).await?;
    let restored: Value = pull(10).send().await?.error_for_status()?.json().await?;
    assert_eq!(restored["matches"], json!([]));
    Ok(())
}
