mod support;

use std::time::Duration;

use serde_json::json;
use support::*;
use trogon_sandbox_daytona_worker::{
    DaytonaApi, DaytonaApiError, DaytonaApiKey, DaytonaConfig, DaytonaEndpoint, ExecuteRequest, GitCloneRequest,
    NewSandbox, SandboxState,
};

fn sandbox_route(suffix: &str) -> String {
    format!("/sandboxes/{SANDBOX}{suffix}")
}

fn box_route(suffix: &str) -> String {
    format!("/box/{SANDBOX}/{suffix}")
}

#[tokio::test]
async fn a_v2_create_accepts_a_pending_operation_and_reads_the_running_sandbox() -> TestResult {
    let fake = Fake::start().await?;
    let route = format!("/sandboxes/{SANDBOX}");
    fake.json(
        "POST",
        "/sandboxes",
        202,
        json!({
            "id": SANDBOX, "name": "test", "status": "pending", "region_id": "eu",
            "wait_cap_seconds": 0, "toolbox_proxy_url": format!("{}/box", fake.url),
        }),
    );
    fake.json(
        "GET",
        &route,
        200,
        json!({
            "id": SANDBOX, "status": "running", "region_id": "eu", "labels": null,
        }),
    );

    let api = fake.api()?;
    let created = api.create_sandbox(&NewSandbox::new("base")).await?;
    assert_eq!(created.id, SANDBOX);
    assert_eq!(created.state, Some(SandboxState::Pending));
    let ready = api.get_sandbox(&created.id).await?;
    assert_eq!(ready.state, Some(SandboxState::Running));
    assert_eq!(ready.region_id.as_deref(), Some("eu"));
    Ok(())
}

#[tokio::test]
async fn an_accepted_deletion_is_confirmed_before_releasing_capacity() -> TestResult {
    let fake = Fake::start().await?;
    let route = format!("/sandboxes/{SANDBOX}");
    fake.json("DELETE", &route, 202, json!({"id": SANDBOX, "status": "deleting"}));
    fake.script(
        "GET",
        &route,
        vec![
            Reply::json(200, json!({"id": SANDBOX, "status": "deleting"})),
            Reply::json(404, json!({"message": "gone"})),
        ],
    );
    assert!(fake.api()?.delete_sandbox(SANDBOX).await?);
    assert_eq!(fake.count("GET", &route), 2);
    Ok(())
}

#[tokio::test]
async fn a_create_uses_the_project_key_and_v2_image() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    let new = NewSandbox::new("base-1");
    let record = fake.api()?.create_sandbox(&new).await?;
    assert_eq!(record.id, SANDBOX);
    assert_eq!(record.state, Some(SandboxState::Pending));
    let calls = fake.calls("POST", "/sandboxes");
    let call = calls.first().ok_or("no create call")?;
    assert!(
        call.headers
            .get("authorization")
            .is_some_and(|value| value.starts_with("Bearer key-"))
    );
    assert!(!call.headers.contains_key("x-daytona-organization-id"));
    assert_eq!(call.json(), json!({"image": "base-1", "persistent": true}));
    Ok(())
}

#[tokio::test]
async fn a_client_without_an_organization_sends_no_scope() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    let config = DaytonaConfig::new(fake.endpoint()?, DaytonaApiKey::new(&key())?, None);
    let api = DaytonaApi::new(config, Duration::from_secs(10))?;
    assert!(api.config().organization().is_none());
    api.get_sandbox(SANDBOX).await?;
    let calls = fake.calls("GET", &sandbox_route(""));
    assert!(
        !calls
            .first()
            .ok_or("no call")?
            .headers
            .contains_key("x-daytona-organization-id")
    );
    Ok(())
}

#[tokio::test]
async fn lifecycle_calls_hit_their_routes() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    fake.json("POST", &sandbox_route("/start"), 200, json!({}));
    fake.json("POST", &sandbox_route("/stop"), 200, json!({}));
    let api = fake.api()?;
    api.start_sandbox(SANDBOX).await?;
    api.stop_sandbox(SANDBOX).await?;
    assert!(api.delete_sandbox(SANDBOX).await?);
    let deletes = fake.calls("DELETE", &sandbox_route(""));
    assert!(deletes.first().ok_or("no delete")?.query.is_empty());
    assert_eq!(fake.count("POST", &sandbox_route("/start")), 1);
    assert_eq!(fake.count("POST", &sandbox_route("/stop")), 1);
    Ok(())
}

#[tokio::test]
async fn deleting_a_gone_sandbox_reports_it_and_other_failures_stay_errors() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    fake.json("DELETE", &sandbox_route(""), 404, json!({"message": "gone"}));
    assert!(!fake.api()?.delete_sandbox(SANDBOX).await?);
    fake.json("DELETE", &sandbox_route(""), 500, json!({"message": "down"}));
    assert!(matches!(
        fake.api()?.delete_sandbox(SANDBOX).await,
        Err(DaytonaApiError::Unavailable { status: 500, .. })
    ));
    Ok(())
}

#[tokio::test]
async fn status_codes_map_to_their_errors() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    let api = fake.api()?;
    let route = sandbox_route("");
    fake.json("GET", &route, 401, json!({"message": "bad key"}));
    assert!(matches!(
        api.get_sandbox(SANDBOX).await,
        Err(DaytonaApiError::Unauthorized(_))
    ));
    fake.json("GET", &route, 404, json!({}));
    assert!(matches!(
        api.get_sandbox(SANDBOX).await,
        Err(DaytonaApiError::NotFound(_))
    ));
    fake.json("GET", &route, 409, json!({}));
    assert!(matches!(
        api.get_sandbox(SANDBOX).await,
        Err(DaytonaApiError::Conflict(_))
    ));
    fake.script("GET", &route, vec![Reply::RetryAfter(429, 3, b"{}".to_vec())]);
    assert!(matches!(
        api.get_sandbox(SANDBOX).await,
        Err(DaytonaApiError::RateLimited {
            retry_after_secs: Some(3),
            ..
        })
    ));
    fake.json("GET", &route, 400, json!({"message": "bad"}));
    assert!(matches!(
        api.get_sandbox(SANDBOX).await,
        Err(DaytonaApiError::Rejected { status: 400, .. })
    ));
    fake.raw("GET", &route, 200, b"not json");
    assert!(matches!(
        api.get_sandbox(SANDBOX).await,
        Err(DaytonaApiError::Transport(_))
    ));
    Ok(())
}

#[tokio::test]
async fn a_silent_server_times_out_as_a_transport_error() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    fake.script("GET", &sandbox_route(""), vec![Reply::Silent]);
    let api = DaytonaApi::new(fake.config()?, Duration::from_millis(300))?;
    assert!(matches!(
        api.get_sandbox(SANDBOX).await,
        Err(DaytonaApiError::Transport(_))
    ));
    Ok(())
}

#[tokio::test]
async fn an_unreachable_server_is_a_transport_error() -> TestResult {
    let config = DaytonaConfig::new(
        DaytonaEndpoint::parse("http://127.0.0.1:9")?,
        DaytonaApiKey::new(&key())?,
        None,
    );
    let api = DaytonaApi::new(config, Duration::from_secs(5))?;
    assert!(matches!(
        api.get_sandbox(SANDBOX).await,
        Err(DaytonaApiError::Transport(_))
    ));
    Ok(())
}

#[tokio::test]
async fn unsafe_ids_never_reach_the_network() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    let api = fake.api()?;
    assert!(api.get_sandbox("a/b").await.is_err());
    assert!(api.start_sandbox("").await.is_err());
    assert!(api.stop_sandbox("../x").await.is_err());
    assert!(api.delete_sandbox("a b").await.is_err());
    assert!(api.port_preview("a?b", 80).await.is_err());
    assert!(api.download("a/b", "/x").await.is_err());
    assert_eq!(fake.total(), 0);
    Ok(())
}

#[tokio::test]
async fn a_port_preview_returns_the_url_and_token() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    fake.json(
        "POST",
        &sandbox_route("/ports/3000/preview-url"),
        201,
        json!({"url": "https://3000-x.proxy.example", "token": "t"}),
    );
    let preview = fake.api()?.port_preview(SANDBOX, 3000).await?;
    assert_eq!(preview.url, "https://3000-x.proxy.example");
    assert_eq!(preview.token.as_deref(), Some("t"));
    Ok(())
}

#[tokio::test]
async fn the_toolbox_proxy_is_looked_up_once_per_sandbox() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    fake.json("GET", &box_route("files/download"), 200, json!({}));
    let api = fake.api()?;
    api.download(SANDBOX, "/a").await?;
    api.download(SANDBOX, "/b").await?;
    assert_eq!(fake.count("GET", &sandbox_route("")), 1);
    api.delete_sandbox(SANDBOX).await?;
    api.download(SANDBOX, "/c").await?;
    assert_eq!(fake.count("GET", &sandbox_route("")), 2);
    Ok(())
}

#[tokio::test]
async fn a_failed_proxy_lookup_is_an_error() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    fake.json("GET", &sandbox_route(""), 500, json!({}));
    assert!(fake.api()?.download(SANDBOX, "/a").await.is_err());
    Ok(())
}

#[tokio::test]
async fn execute_posts_the_command_and_reads_the_reply() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    fake.executes(&[(3, "out".to_owned())]);
    let reply = fake
        .api()?
        .execute(
            SANDBOX,
            &ExecuteRequest {
                command: "echo hi".to_owned(),
                cwd: Some("/workspace".to_owned()),
                timeout: Some(5),
            },
        )
        .await?;
    assert_eq!((reply.exit_code, reply.result.as_str()), (3, "out"));
    let calls = fake.calls("POST", &box_route("processes"));
    assert_eq!(
        calls.first().ok_or("no call")?.json(),
        json!({"kind":"exec", "shellCommand": "echo hi", "cwd": "/workspace", "timeoutMs": 5000, "stdin":"closed", "keepLogs":"on_exit_ttl"})
    );
    let plain = fake
        .api()?
        .execute(
            SANDBOX,
            &ExecuteRequest {
                command: "true".to_owned(),
                cwd: None,
                timeout: None,
            },
        )
        .await?;
    assert_eq!(plain.exit_code, 3);
    Ok(())
}

#[tokio::test]
async fn files_download_upload_delete_and_permissions() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    fake.raw("GET", &box_route("files/download"), 200, b"content");
    fake.json(
        "POST",
        &box_route("files/bulk-upload"),
        200,
        json!({"files":[{"path":"/workspace/a","bytes":7}],"errors":[]}),
    );
    fake.json("DELETE", &box_route("files"), 200, json!({}));
    fake.json("POST", &box_route("files/permissions"), 200, json!({}));
    let api = fake.api()?;
    assert_eq!(api.download(SANDBOX, "/workspace/a").await?.as_ref(), b"content");
    assert_eq!(
        fake.calls("GET", &box_route("files/download"))[0].query,
        "path=%2Fworkspace%2Fa"
    );
    api.upload(SANDBOX, "/workspace/a", b"payload").await?;
    let uploads = fake.calls("POST", &box_route("files/bulk-upload"));
    let upload = uploads.first().ok_or("no upload")?;
    assert!(
        upload
            .headers
            .get("content-type")
            .is_some_and(|v| v.starts_with("multipart/form-data; boundary="))
    );
    assert!(upload.text().contains("payload"));
    api.delete_file(SANDBOX, "/workspace/a").await?;
    fake.json("DELETE", &box_route("files"), 404, json!({}));
    api.delete_file(SANDBOX, "/workspace/a").await?;
    fake.json("DELETE", &box_route("files"), 500, json!({}));
    assert!(api.delete_file(SANDBOX, "/workspace/a").await.is_err());
    api.set_permissions(SANDBOX, "/workspace/a", 0o750).await?;
    assert_eq!(
        fake.calls("POST", &box_route("files/permissions"))[0].query,
        "path=%2Fworkspace%2Fa&mode=750"
    );
    fake.json("GET", &box_route("files/download"), 404, json!({}));
    assert!(matches!(
        api.download(SANDBOX, "/x").await,
        Err(DaytonaApiError::NotFound(_))
    ));
    Ok(())
}

#[tokio::test]
async fn folders_and_clones_use_the_toolbox() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    fake.json("POST", &box_route("git/clone"), 200, json!({}));
    let api = fake.api()?;
    api.create_folder(SANDBOX, "/workspace", 0o755).await?;
    assert_eq!(
        fake.calls("POST", &box_route("files/folder"))[0].query,
        "path=%2Fworkspace&mode=755"
    );
    api.git_clone(
        SANDBOX,
        &GitCloneRequest {
            url: "https://example.com/r.git".to_owned(),
            path: "/workspace".to_owned(),
            commit_id: Some("abcdef0".to_owned()),
            username: None,
            password: None,
        },
    )
    .await?;
    assert_eq!(
        fake.calls("POST", &box_route("git/clone"))[0].json(),
        json!({"url": "https://example.com/r.git", "path": "/workspace", "commit_id": "abcdef0"})
    );
    Ok(())
}

#[tokio::test]
async fn the_proxy_cache_is_bounded() -> TestResult {
    let fake = Fake::start().await?;
    let api = fake.api()?;
    let total = 1025;
    for index in 0..total {
        fake.json(
            "GET",
            &format!("/sandboxes/s{index}"),
            200,
            json!({"id":format!("s{index}"), "status":"running", "toolbox_proxy_url": format!("{}/box", fake.url)}),
        );
        fake.json(
            "POST",
            &format!("/sandboxes/s{index}/access-token"),
            201,
            toolbox_token(),
        );
        fake.json("GET", &format!("/box/s{index}/files/download"), 200, json!({}));
    }
    for index in 0..total {
        api.download(&format!("s{index}"), "/a").await?;
    }
    // The cache emptied at its limit, so the first sandbox is looked up again.
    api.download("s0", "/a").await?;
    assert_eq!(fake.count("GET", "/sandboxes/s0"), 2);
    Ok(())
}

#[test]
fn a_key_and_an_endpoint_describe_themselves_safely() -> TestResult {
    let secret = key();
    let parsed: DaytonaApiKey = secret.parse()?;
    let shown = format!("{parsed:?}");
    assert!(!shown.contains(&secret), "{shown}");
    assert!(DaytonaEndpoint::parse("https://user:pw@example.com/api").is_err());
    assert!(DaytonaEndpoint::parse("https://example.com/api?x=1").is_err());
    Ok(())
}

#[tokio::test]
async fn an_execute_reply_without_an_exit_code_is_refused() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    let mut invalid = terminal_reply(0, "out");
    invalid["exitCode"] = serde_json::Value::Null;
    fake.json("POST", &box_route("processes"), 201, invalid);
    let refused = fake
        .api()?
        .execute(
            SANDBOX,
            &ExecuteRequest {
                command: "true".to_owned(),
                cwd: None,
                timeout: None,
            },
        )
        .await;
    assert!(refused.is_err());
    Ok(())
}
