//! The v2 toolbox uses a sandbox token, a process handle and cursor-based logs.

mod support;

use serde_json::json;
use support::{Fake, Reply, SANDBOX, TestResult, key};
use trogon_sandbox_daytona_worker::ExecuteRequest;

fn request() -> ExecuteRequest {
    ExecuteRequest {
        command: "echo hello".to_owned(),
        cwd: None,
        timeout: Some(5),
    }
}

#[tokio::test]
async fn the_toolbox_gets_only_a_sandbox_token_even_on_another_origin() -> TestResult {
    let control = Fake::start().await?;
    let toolbox = Fake::start().await?;
    let token = key();
    let detail = format!("/sandboxes/{SANDBOX}");
    let mint = format!("{detail}/access-token");
    control.json(
        "GET",
        &detail,
        200,
        json!({"id": SANDBOX, "status": "running", "toolbox_proxy_url": format!("{}/box/{{sandbox_id}}/", toolbox.url)}),
    );
    control.json(
        "POST",
        &mint,
        201,
        json!({"access_token": token, "expires_at":"2099-01-01T00:00:00Z",
               "token_type":"Bearer", "operations":["toolbox"], "ports":[]}),
    );
    let path = format!("/box/{SANDBOX}/files/download");
    toolbox.raw("GET", &path, 200, b"hello");
    let api = control.api()?;
    api.download(SANDBOX, "/a").await?;
    api.download(SANDBOX, "/b").await?;

    let minted = control.calls("POST", &mint);
    assert_eq!(minted.len(), 1);
    assert_eq!(minted[0].json(), json!({"operations":["toolbox"],"ports":[]}));
    let calls = toolbox.calls("GET", &path);
    assert_eq!(calls.len(), 2);
    for call in calls {
        assert!(call.headers["authorization"] == format!("Bearer {token}"));
        assert!(call.headers["authorization"] != minted[0].headers["authorization"]);
        assert!(!call.headers.contains_key("x-daytona-organization-id"));
    }
    assert!(!format!("{api:?}").contains(&token));
    Ok(())
}

#[tokio::test]
async fn an_invalid_proxy_is_refused_before_minting_a_token() -> TestResult {
    let control = Fake::start().await?;
    let detail = format!("/sandboxes/{SANDBOX}");
    for url in [
        "http://insecure.example",
        "https://",
        "https://{sandbox_id}.example",
        "https://user@host.example",
        "https://host.example/path?query",
    ] {
        control.json(
            "GET",
            &detail,
            200,
            json!({"id": SANDBOX, "status": "running", "toolbox_proxy_url": url}),
        );
        assert!(control.api()?.download(SANDBOX, "/a").await.is_err());
    }
    assert_eq!(control.count("POST", &format!("{detail}/access-token")), 0);
    Ok(())
}

#[tokio::test]
async fn a_running_process_is_waited_for_and_its_pages_keep_frame_order() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    let processes = format!("/box/{SANDBOX}/processes");
    let logs = format!("{processes}/p1/logs");
    fake.json("POST", &processes, 201, json!({"id": "p1", "state": "running"}));
    fake.json(
        "GET",
        &format!("{processes}/p1/wait"),
        200,
        json!({"reason":"exited", "exitCode": 3}),
    );
    fake.script(
        "GET",
        &logs,
        vec![
            Reply::json(
                200,
                json!({"eof":false, "nextCursor":"x y", "truncatedHead":false,
                               "frames":[{"channel":"stdout","data":"first "},{"channel":"stderr","data":"second"}]}),
            ),
            Reply::json(
                200,
                json!({"eof":true, "nextCursor":"end", "truncatedHead":false,
                               "frames":[{"channel":"stdout","data":"!"}]}),
            ),
        ],
    );
    let result = fake.api()?.execute(SANDBOX, &request()).await?;
    assert_eq!(result.exit_code, 3);
    assert_eq!(result.result, "first second!");
    assert_eq!(fake.count("POST", &processes), 1);
    assert!(fake.calls("GET", &logs)[1].query.contains("cursor=x+y"));
    Ok(())
}

#[tokio::test]
async fn a_missing_exit_or_incomplete_log_is_an_error() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    let processes = format!("/box/{SANDBOX}/processes");
    let api = fake.api()?;
    for reply in [
        json!({"id":"p1", "state":"terminal"}),
        json!({"id":"p1", "state":"terminal", "exitCode":0,
               "logs":{"eof":true, "nextCursor":"1", "truncatedHead":true, "frames":[]}}),
        json!({"id":"p1", "state":"terminal", "exitCode":0,
               "logs":{"eof":false, "nextCursor":"", "truncatedHead":false, "frames":[]}}),
    ] {
        fake.json("POST", &processes, 201, reply);
        assert!(api.execute(SANDBOX, &request()).await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn a_partial_upload_is_an_error_even_when_the_toolbox_returns_success() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    let route = format!("/box/{SANDBOX}/files/bulk-upload");
    let api = fake.api()?;
    for reply in [
        json!({"files":[], "errors":["upload failed"]}),
        json!({"files":[{"path":"/other","bytes":3}], "errors":[]}),
        json!({"files":[{"path":"/file","bytes":1}], "errors":[]}),
    ] {
        fake.json("POST", &route, 200, reply);
        assert!(api.upload(SANDBOX, "/file", b"abc").await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn an_expiring_proxy_token_is_replaced_before_the_next_request() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    let mut soon = support::toolbox_token();
    soon["expires_at"] = json!((chrono::Utc::now() + chrono::Duration::seconds(45)).to_rfc3339());
    let mint = format!("/sandboxes/{SANDBOX}/access-token");
    fake.script(
        "POST",
        &mint,
        vec![Reply::json(201, soon), Reply::json(201, support::toolbox_token())],
    );
    let route = format!("/box/{SANDBOX}/files/download");
    fake.raw("GET", &route, 200, b"x");
    let api = fake.api()?;
    api.download(SANDBOX, "/a").await?;
    api.download(SANDBOX, "/b").await?;
    api.download(SANDBOX, "/c").await?;
    assert_eq!(fake.count("POST", &mint), 2);
    let calls = fake.calls("GET", &route);
    assert!(calls[0].headers["authorization"] != calls[1].headers["authorization"]);
    assert!(calls[1].headers["authorization"] == calls[2].headers["authorization"]);
    Ok(())
}

#[tokio::test]
async fn an_expired_wait_rechecks_the_process_without_rerunning_it() -> TestResult {
    let fake = Fake::with_sandbox().await?;
    let processes = format!("/box/{SANDBOX}/processes");
    let wait = format!("{processes}/p1/wait");
    let detail = format!("{processes}/p1");
    fake.json("POST", &processes, 201, json!({"id": "p1", "state": "running"}));
    fake.json("GET", &wait, 200, json!({"reason": "timed_out"}));
    fake.script(
        "GET",
        &detail,
        vec![
            Reply::json(200, json!({"id": "p1", "state": "running"})),
            Reply::json(200, json!({"id": "p1", "state": "terminal", "exitCode": 2})),
        ],
    );
    fake.json(
        "GET",
        &format!("{detail}/logs"),
        200,
        json!({"eof":true, "nextCursor":"end", "truncatedHead":false, "frames":[]}),
    );
    let result = fake.api()?.execute(SANDBOX, &request()).await?;
    assert_eq!(result.exit_code, 2);
    assert_eq!(fake.count("POST", &processes), 1);
    assert_eq!(fake.count("GET", &wait), 2);
    Ok(())
}
