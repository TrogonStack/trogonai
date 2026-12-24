use super::{api, vercel_schemas_tests::Fixture};
use anyhow::{Context, ensure};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::path::PathBuf;
use trogon_std::env::{ReadEnv, SystemEnv};

#[tokio::test]
async fn vercel_upload_download_enforce_scope_and_sandbox_bytes() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let http = Client::new();
    let upload = format!("{}/attachments", fixture.mount);
    let post = |name: &'static str, mime: &'static str, bytes: Vec<u8>| {
        http.post(&upload)
            .bearer_auth(&fixture.auth.owner)
            .header("x-board-filename", name)
            .header("content-type", mime)
            .body(bytes)
    };
    assert_eq!(
        http.post(&upload).body("x").send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        http.post(&upload)
            .bearer_auth(&fixture.auth.observer)
            .body("x")
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN,
    );
    let response = post("folder%2F.env", "text/plain", b"sample".to_vec()).send().await?;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.json::<Value>().await?["error"]["code"], "invalid_attachment");
    let response = post("bad%ff", "text/plain", b"sample".to_vec()).send().await?;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.json::<Value>().await?["error"]["code"], "invalid_request");
    let response = post("large", "application/octet-stream", vec![0; 4 * 1024 * 1024 + 1])
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(response.json::<Value>().await?["error"]["code"], "too_large");

    let data = b"<svg><!-- test fixture --></svg>".to_vec();
    let receipt = post(
        "reports%2Fafter%20fix.svg",
        "Image/SVG+XML; charset=utf-8",
        data.clone(),
    )
    .send()
    .await?;
    assert_eq!(receipt.status(), StatusCode::CREATED);
    let receipt = receipt.json::<Value>().await?;
    let attachment = &receipt["attachment"];
    assert_eq!(attachment["name"], "after fix.svg");
    assert_eq!(attachment["type"], "image/svg+xml");
    assert_eq!(attachment["size"], data.len());
    let id = attachment["id"].as_str().context("attachment ID")?;
    let download = format!("{upload}/{id}");
    assert_eq!(http.get(&download).send().await?.status(), StatusCode::UNAUTHORIZED);
    let response = http.get(&download).bearer_auth(&fixture.auth.observer).send().await?;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(response.json::<Value>().await?["error"]["code"], "attachment_not_found");

    let response = http
        .get(&download)
        .bearer_auth(&fixture.auth.owner)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(response.headers()["content-type"], "image/svg+xml");
    assert_eq!(
        response.headers()["content-disposition"],
        "attachment; filename*=UTF-8''after%20fix.svg"
    );
    assert_eq!(
        response.headers()["content-security-policy"],
        "sandbox; default-src 'none'"
    );
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert!(response.headers()["cache-control"].to_str()?.contains("no-store"));
    assert_eq!(response.bytes().await?.as_ref(), data);
    Ok(())
}

#[tokio::test]
async fn vercel_files_follow_live_message_and_channel_access() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let http = Client::new();
    let file_url = format!("{}/attachments", fixture.mount);
    let messages = format!("{}/messages", fixture.mount);
    for (principal, permissions) in [
        (
            "owner",
            vec![api::Permission::Read.into(), api::Permission::Post.into()],
        ),
        ("observer", vec![api::Permission::Read.into()]),
    ] {
        fixture
            .mutate(api::mutate_board_request::Action::Grant(Box::new(api::Grant {
                id: format!("folder-{principal}"),
                pattern: "secure/files".into(),
                grantee: buffa::MessageField::some(api::Grantee {
                    target: Some(api::grantee::Target::Person(principal.into())),
                    ..Default::default()
                }),
                permissions,
                ..Default::default()
            })))
            .await?;
    }
    let uploaded: Value = http
        .post(&file_url)
        .bearer_auth(&fixture.auth.owner)
        .header("x-board-filename", "receipt.txt")
        .header("content-type", "text/plain")
        .body("Attachment from a disposable fixture")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let saved = &uploaded["attachment"];
    let id = saved["id"].as_str().context("attachment ID")?;
    let download = || http.get(format!("{file_url}/{id}")).bearer_auth(&fixture.auth.observer);
    assert_eq!(download().send().await?.status(), StatusCode::NOT_FOUND);

    let post = |body: Value| http.post(&messages).bearer_auth(&fixture.auth.owner).json(&body);
    let unprefixed = id.strip_prefix("att_").context("prefixed attachment ID")?;
    let invalid = post(json!({"channel":"secure/files","attachments":[unprefixed]}))
        .send()
        .await?;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    let missing_id = format!("att_{}", trogon_std::NowV7::now_v7(&trogon_std::UuidV7Generator));
    let missing = post(json!({"channel":"secure/files","attachments":[missing_id]}))
        .send()
        .await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(missing.json::<Value>().await?["error"]["code"], "attachment_not_found");
    let too_many = post(json!({"channel":"secure/files","attachments":[id,id,id,id,id,id,id,id,id,id,id]}))
        .send()
        .await?;
    assert_eq!(too_many.status(), StatusCode::BAD_REQUEST);
    assert_eq!(too_many.json::<Value>().await?["error"]["code"], "invalid_request");

    let posted = post(json!({"channel":"secure/files","attachments":[id,id]}))
        .send()
        .await?;
    assert_eq!(posted.status(), StatusCode::CREATED);
    let posted = posted.json::<Value>().await?;
    assert_eq!(posted["message"]["text"], "");
    assert_eq!(posted["message"]["attachments"], json!([saved]));
    let message = posted["message"]["id"].as_str().context("message ID")?;
    assert_eq!(
        download().send().await?.error_for_status()?.text().await?,
        "Attachment from a disposable fixture"
    );

    fixture
        .mutate(api::mutate_board_request::Action::Grant(Box::new(api::Grant {
            id: "outside-observer".into(),
            pattern: "outside".into(),
            grantee: buffa::MessageField::some(api::Grantee {
                target: Some(api::grantee::Target::Person("observer".into())),
                ..Default::default()
            }),
            permissions: vec![api::Permission::Read.into(), api::Permission::Post.into()],
            ..Default::default()
        })))
        .await?;
    let scoped = http
        .post(&messages)
        .bearer_auth(&fixture.auth.observer)
        .header("x-board-can", "outside=read,post")
        .json(&json!({"channel":"outside","attachments":[id]}))
        .send()
        .await?;
    assert_eq!(scoped.status(), StatusCode::NOT_FOUND);
    assert_eq!(scoped.json::<Value>().await?["error"]["code"], "attachment_not_found");

    http.post(format!("{messages}/{message}/edit"))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"text":"Add caption"}))
        .send()
        .await?
        .error_for_status()?;
    let view = || {
        http.get(format!("{messages}/{message}"))
            .bearer_auth(&fixture.auth.observer)
    };
    let edited: Value = view().send().await?.error_for_status()?.json().await?;
    assert_eq!(edited["message"]["attachments"], json!([saved]));
    assert_eq!(edited["message"]["text"], "Add caption");

    fixture
        .mutate(api::mutate_board_request::Action::RevokeGrantId(
            "folder-observer".into(),
        ))
        .await?;
    assert_eq!(download().send().await?.status(), StatusCode::NOT_FOUND);
    fixture
        .mutate(api::mutate_board_request::Action::Grant(Box::new(api::Grant {
            id: "observer-restored".into(),
            pattern: "secure/files".into(),
            grantee: buffa::MessageField::some(api::Grantee {
                target: Some(api::grantee::Target::Person("observer".into())),
                ..Default::default()
            }),
            permissions: vec![api::Permission::Read.into()],
            ..Default::default()
        })))
        .await?;
    assert_eq!(download().send().await?.status(), StatusCode::OK);
    http.post(format!("{messages}/{message}/delete"))
        .bearer_auth(&fixture.auth.owner)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(download().send().await?.status(), StatusCode::NOT_FOUND);
    let deleted: Value = view().send().await?.error_for_status()?.json().await?;
    assert_eq!(deleted["message"]["attachments"], json!([]));
    Ok(())
}

#[tokio::test]
async fn vercel_scoped_attachments_intersect_live_native_permissions() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let http = Client::new();
    let files = format!("{}/attachments", fixture.mount);
    let channel = "secure/files";
    for (id, principal, pattern, permissions) in [
        (
            "scoped-uploader",
            "owner",
            channel,
            vec![api::Permission::Read.into(), api::Permission::Post.into()],
        ),
        ("scoped-reader", "observer", channel, vec![api::Permission::Read.into()]),
        (
            "scoped-outside",
            "observer",
            "outside",
            vec![api::Permission::Read.into()],
        ),
    ] {
        fixture
            .mutate(api::mutate_board_request::Action::Grant(Box::new(api::Grant {
                id: id.into(),
                pattern: pattern.into(),
                grantee: buffa::MessageField::some(api::Grantee {
                    target: Some(api::grantee::Target::Person(principal.into())),
                    ..Default::default()
                }),
                permissions,
                ..Default::default()
            })))
            .await?;
    }
    let upload = |token: &str, scope: &str| {
        http.post(&files)
            .bearer_auth(token)
            .header("x-board-can", scope)
            .body("scoped fixture")
    };
    for (token, scope) in [
        (&fixture.auth.owner, "secure/files=read"),
        (&fixture.auth.observer, "secure/files=read,post"),
    ] {
        assert_eq!(upload(token, scope).send().await?.status(), StatusCode::FORBIDDEN);
    }
    let receipt = upload(&fixture.auth.owner, "secure/=read,post").send().await?;
    assert_eq!(receipt.status(), StatusCode::CREATED);
    let receipt: Value = receipt.json().await?;
    let id = receipt["attachment"]["id"].as_str().context("attachment ID")?;
    let download = |token: &str, scope: &str| {
        http.get(format!("{files}/{id}"))
            .bearer_auth(token)
            .header("x-board-can", scope)
    };
    assert_eq!(
        download(&fixture.auth.owner, "secure/files=post")
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?,
        "scoped fixture"
    );
    assert_eq!(
        download(&fixture.auth.observer, "secure/files=read")
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    http.post(format!("{}/messages", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .header("x-board-can", "secure/files=read,post")
        .json(&json!({"channel":channel,"attachments":[id]}))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        download(&fixture.auth.observer, "secure/=read")
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?,
        "scoped fixture"
    );
    for scope in ["outside=read", "*=read;secure/files=", "secure/files=post"] {
        assert_eq!(
            download(&fixture.auth.observer, scope).send().await?.status(),
            StatusCode::NOT_FOUND
        );
    }
    fixture
        .mutate(api::mutate_board_request::Action::RevokeGrantId("scoped-reader".into()))
        .await?;
    assert_eq!(
        download(&fixture.auth.observer, "secure/files=read")
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires BOARD_TEST_VERCEL_PACKAGE pointing to an installed @vercel/board package"]
async fn stock_vercel_sdk_uploads_and_downloads_a_file() -> anyhow::Result<()> {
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
            .args(["--input-type=module", "--eval", include_str!("vercel_attachments.mjs")])
            .arg(package)
            .env("BOARD_URL", mount)
            .env("BOARD_TOKEN", &auth.owner)
            .output()
    })
    .await??;
    ensure!(
        output.status.success(),
        "stock Vercel SDK attachment checks failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).replace(&fixture.auth.owner, "[credential]")
    );
    Ok(())
}

#[tokio::test]
async fn direct_upload_capability_is_bounded_and_requires_the_original_uploader_to_finish() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let files = format!("{}/attachments", fixture.mount);
    let starts = format!("{files}/uploads");
    let http = Client::new();

    let start = |body: Value| http.post(&starts).bearer_auth(&fixture.auth.owner).json(&body);
    let denied = start(json!({"name":"denied","size":8}))
        .header("x-board-can", "logs=read")
        .send()
        .await?;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    let oversized = start(json!({"name":"huge","size":100 * 1024 * 1024 + 1}))
        .send()
        .await?;
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let ticket: Value = start(json!({"name":"drive/report.txt","type":"Text/Plain; charset=UTF-8","size":8}))
        .header("x-board-can", "logs=post")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = ticket["id"].as_str().context("ticket ID")?;
    let url = ticket["url"].as_str().context("upload URL")?;
    assert!(url.starts_with(&fixture.mount));
    assert!(ticket["expiresAt"].as_str().is_some_and(|at| at.ends_with('Z')));
    let mut headers = reqwest::header::HeaderMap::new();
    for (key, value) in ticket["headers"].as_object().context("upload headers")? {
        headers.insert(
            reqwest::header::HeaderName::from_bytes(key.as_bytes())?,
            reqwest::header::HeaderValue::from_str(value.as_str().context("header value")?)?,
        );
    }
    assert_eq!(headers["content-type"], "text/plain");
    assert!(!headers.contains_key("authorization"));

    let finish = |token| http.post(format!("{starts}/{id}")).bearer_auth(token).json(&json!({}));
    let get = || http.get(format!("{files}/{id}")).bearer_auth(&fixture.auth.owner);
    assert_eq!(get().send().await?.status(), StatusCode::NOT_FOUND);
    let early = finish(&fixture.auth.owner).send().await?;
    assert_eq!(early.status(), StatusCode::CONFLICT);
    assert_eq!(early.json::<Value>().await?["error"]["code"], "not_uploaded");
    let stranger = finish(&fixture.auth.observer).send().await?;
    assert_eq!(stranger.status(), StatusCode::NOT_FOUND);
    assert_eq!(stranger.json::<Value>().await?["error"]["code"], "upload_not_found");
    assert_eq!(
        http.put(url)
            .header("content-type", "text/plain")
            .body("bad key!")
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    let mut wrong_headers = headers.clone();
    wrong_headers.insert(
        reqwest::header::CONTENT_TYPE,
        reqwest::header::HeaderValue::from_static("image/png"),
    );
    let wrong_type = http.put(url).headers(wrong_headers).body("bad type").send().await?;
    assert_eq!(wrong_type.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        http.put(url)
            .headers(headers.clone())
            .body("too long!")
            .send()
            .await?
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE,
    );
    let blocked = http
        .post(format!("{}/messages", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"channel":"logs","attachments":[id]}))
        .send()
        .await?;
    assert_eq!(blocked.status(), StatusCode::NOT_FOUND);

    let (first, raced) = tokio::join!(
        http.put(url).headers(headers.clone()).body("samefile").send(),
        http.put(url).headers(headers.clone()).body("samefile").send(),
    );
    let mut statuses = [first?.status(), raced?.status()];
    statuses.sort_unstable();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    assert_eq!(get().send().await?.status(), StatusCode::NOT_FOUND);

    let denied = finish(&fixture.auth.owner)
        .header("x-board-can", "logs=")
        .send()
        .await?;
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);
    let (made, repeat) = tokio::join!(
        finish(&fixture.auth.owner).header("x-board-can", "logs=read").send(),
        finish(&fixture.auth.owner).send(),
    );
    let made = made?;
    let repeat = repeat?;
    assert_eq!(made.status(), StatusCode::CREATED);
    assert_eq!(repeat.status(), StatusCode::CREATED);
    let made: Value = made.json().await?;
    assert_eq!(repeat.json::<Value>().await?, made);
    assert_eq!(
        made["attachment"],
        json!({"id":id,"name":"report.txt","type":"text/plain","size":8})
    );
    assert_eq!(get().send().await?.error_for_status()?.text().await?, "samefile");
    assert_eq!(
        http.put(url).headers(headers).body("nochange").send().await?.status(),
        StatusCode::CONFLICT
    );
    let short: Value = start(json!({"name":"short", "size":8}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut short_headers = reqwest::header::HeaderMap::new();
    for (key, value) in short["headers"].as_object().context("upload headers")? {
        short_headers.insert(
            reqwest::header::HeaderName::from_bytes(key.as_bytes())?,
            reqwest::header::HeaderValue::from_str(value.as_str().context("header value")?)?,
        );
    }
    let url = short["url"].as_str().context("short upload URL")?;
    http.put(url)
        .headers(short_headers)
        .body("short")
        .send()
        .await?
        .error_for_status()?;
    let id = short["id"].as_str().context("short upload ID")?;
    let mismatch = http
        .post(format!("{starts}/{id}"))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({}))
        .send()
        .await?;
    assert_eq!(mismatch.status(), StatusCode::BAD_REQUEST);
    assert_eq!(mismatch.json::<Value>().await?["error"]["code"], "size_mismatch");
    Ok(())
}
