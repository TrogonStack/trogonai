use super::{Gateway, Store, TestAuthority, common};
use anyhow::{Context, Result, ensure};
use board_domain::identifiers::{valid_definition_id, valid_option_id};
use board_domain::tenant_definitions::constants::{BUG_ID, EFFORT_ID};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};
use tokio::process::Command;
use trogon_std::env::{ReadEnv, SystemEnv};
use ulid::Ulid;

struct Cli {
    path: PathBuf,
    endpoint: String,
    board: String,
    owner: String,
}

impl Cli {
    async fn run(&self, args: &[&str]) -> Result<Value> {
        Ok(serde_json::from_slice(&self.stdout(args).await?)?)
    }
    async fn stdout(&self, args: &[&str]) -> Result<Vec<u8>> {
        let mut process = Command::new(&self.path);
        if args.contains(&"discover") || args == ["issues", "definitions", "initialize"] {
            process.env_remove("BOARD_ID");
        } else {
            process.env("BOARD_ID", &self.board);
        }
        let result = process
            .env("BOARD_ENDPOINT", &self.endpoint)
            .env("BOARD_TOKEN", &self.owner)
            .arg("--json")
            .args(args)
            .output()
            .await
            .context("launch the compiled board CLI")?;
        ensure!(
            result.status.success(),
            "board {args:?} failed: {}",
            String::from_utf8_lossy(&result.stderr).replace(&self.owner, "[credential]")
        );
        Ok(result.stdout)
    }
}

async fn fixture() -> Result<(Cli, common::Server, tokio::task::JoinHandle<std::io::Result<()>>)> {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let gateway = Gateway {
        store: Store::open(broker.jetstream().await).await?,
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
    let cli = Cli {
        path: SystemEnv
            .var_os("BOARD_TEST_CLI")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../target/debug")
                    .join(format!("board{}", std::env::consts::EXE_SUFFIX))
            }),
        endpoint,
        board: format!("brd_{}", Ulid::generate().to_string().to_lowercase()),
        owner: auth.owner.clone(),
    };
    Ok((cli, broker, server))
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "build board-client --bin board first or set BOARD_TEST_CLI"]
async fn worker_outputs_complete_a_linked_issue_task() -> Result<()> {
    let (cli, _broker, server) = fixture().await?;
    cli.run(&["create", "Outputs"]).await?;
    cli.run(&["issues", "create", "work", "Produce plan"]).await?;
    let task = cli.run(&["tasks", "create", "work", "Write plan"]).await?;
    let thread = task["threadId"].as_str().context("task thread")?;
    let task = task["taskId"].as_str().context("task id")?;
    cli.run(&["tasks", "assign", task, "owner"]).await?;
    cli.run(&["issues", "link-work", "1", task, "execution", "--if-revision", "1"])
        .await?;
    let folder = tempfile::tempdir()?;
    let file = folder.path().join("plan.md");
    let file = file.to_str().context("output path")?;
    let sdk = board_client::connect(&cli.endpoint, connectrpc::Protocol::Connect, Some(&cli.owner), None)?;
    let mut request = super::api::CompleteTaskWithArtifactsRequest {
        board_id: cli.board.clone(),
        issue_id: "1".into(),
        task_id: task.into(),
        epoch: 1,
        outputs: vec![super::api::TaskArtifactOutput {
            name: "claim.md".into(),
            body: "body".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(sdk.complete_task_with_artifacts(request.clone()).await.is_err());
    cli.run(&[
        "--idempotency-key",
        "worker-output",
        "tasks",
        "claim",
        task,
        "--lease-ms",
        "60000",
    ])
    .await?;
    request.epoch = 2;
    assert!(sdk.complete_task_with_artifacts(request.clone()).await.is_err());
    request.epoch = 1;
    request.outputs.push(super::api::TaskArtifactOutput {
        name: "empty.md".into(),
        ..Default::default()
    });
    assert!(sdk.complete_task_with_artifacts(request.clone()).await.is_err());
    assert!(cli.run(&["issues", "artifacts", "get", "1", "1"]).await.is_err());
    assert_eq!(cli.run(&["thread", thread]).await?["task"]["state"], "claimed");
    let run = [
        "--idempotency-key",
        "worker-output",
        "tasks",
        "run",
        task,
        "--artifact-issue",
        "1",
        "--artifact-output",
        file,
        "--",
        "sh",
        "-c",
        "test -z \"${BOARD_TOKEN+x}\" && test -n \"$BOARD_TASK\" && printf '# Published' > \"$1\"",
        "worker",
        file,
    ];
    cli.stdout(&run).await?;
    assert_eq!(
        cli.run(&["issues", "artifacts", "get", "1", "1"]).await?["body"],
        "# Published"
    );
    assert_eq!(cli.run(&["thread", thread]).await?["task"]["state"], "completed");
    cli.stdout(&run).await?;
    assert_eq!(
        cli.run(&["issues", "artifacts", "list", "1"]).await?["artifacts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    std::fs::write(file, "Different artifact")?;
    assert!(cli.stdout(&run).await.is_err());
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "build board-client --bin board first or set BOARD_TEST_CLI"]
async fn compiled_cli_reacts_to_a_message_reference() -> Result<()> {
    let (cli, _broker, server) = fixture().await?;
    cli.run(&["create", "CLI reactions"]).await?;
    let post = cli.run(&["post", "general", "Root"]).await?;
    let thread = post["threadId"].as_str().context("thread id")?;
    let reply = cli.run(&["reply", thread, "Reply"]).await?;
    let message = reply["messageId"].as_str().context("reply id")?;
    let added = cli.run(&["react", message, "-1"]).await?;
    assert_eq!(added["reactions"][0]["emoji"], "thumbs_down");
    assert_eq!(added["reactions"][0]["viewerReacted"], true);
    let removed = cli.run(&["--grpc", "react", message, "👎", "--remove"]).await?;
    assert!(removed["reactions"].is_null());
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "build board-client --bin board first or set BOARD_TEST_CLI"]
async fn compiled_cli_lists_the_boards_the_caller_can_read() -> Result<()> {
    let (cli, _broker, server) = fixture().await?;
    assert_eq!(cli.run(&["boards"]).await?["boards"], serde_json::json!(null));
    cli.run(&["create", "Listed"]).await?;
    assert_eq!(
        cli.run(&["boards"]).await?["boards"],
        serde_json::json!([{"id": cli.board, "name": "Listed"}])
    );
    assert_eq!(
        cli.run(&["--grpc", "boards"]).await?["boards"][0]["id"],
        cli.board.as_str()
    );
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "build board-client --bin board first or set BOARD_TEST_CLI"]
async fn compiled_cli_drives_issue_workflow() -> Result<()> {
    let (cli, _broker, server) = fixture().await?;
    assert_eq!(cli.run(&["create", "CLI board"]).await?["boardId"], cli.board);
    let issue = cli
        .run(&["issues", "create", "triage", "Investigate retry", "--label", "bug"])
        .await?;
    assert_eq!(issue["number"], "1");
    let suggestion = cli
        .run(&["issues", "suggestions", "propose", "1", "add-label", "priority"])
        .await?;
    let suggestion_id = suggestion["id"].as_str().context("expected a suggestion ID")?;
    let pending = cli.run(&["issues", "suggestions", "list", "1"]).await?;
    assert_eq!(pending["suggestions"][0]["id"], suggestion_id);
    let approved = cli
        .run(&["--grpc", "issues", "suggestions", "approve", "1", suggestion_id])
        .await?;
    assert_eq!(approved["state"], "approved");
    assert_eq!(approved["issueEventRevision"], "2");
    assert_eq!(cli.run(&["issues", "pin", "1"]).await?["pinned"], true);
    let results = cli
        .run(&[
            "--grpc",
            "issues",
            "search",
            "is:pinned AND (label:bug OR label:performance)",
        ])
        .await?;
    assert_eq!(results["issues"][0]["id"], issue["id"]);
    let view = cli.run(&["issues", "board", "label:bug"]).await?;
    assert_eq!(view["columns"].as_array().unwrap().len(), 7);
    assert_eq!(
        cli.run(&["issues", "collaboration", "lock", "1", "--reason", "resolved"])
            .await?["locked"],
        true
    );
    cli.run(&["issues", "collaboration", "unlock", "1"]).await?;
    let artifact = cli
        .run(&[
            "issues",
            "artifacts",
            "create",
            "1",
            "Plan",
            "Describe the retry",
            "--kind",
            "plan",
        ])
        .await?;
    assert_eq!(artifact["number"], "1");
    let output = tempfile::tempdir()?;
    let folder = output.path().to_str().context("download directory")?;
    cli.run(&[
        "issues",
        "artifacts",
        "update",
        "1",
        "1",
        "--body",
        "Publish the retry",
        "--if-revision",
        "1",
    ])
    .await?;
    cli.run(&["issues", "artifacts", "download", "1", "--dir", folder])
        .await?;
    assert_eq!(std::fs::read(output.path().join("1-Plan.md"))?, b"Publish the retry");
    assert!(
        cli.run(&["issues", "artifacts", "download", "1", "1", "--dir", folder])
            .await
            .is_err()
    );
    cli.run(&[
        "issues",
        "artifacts",
        "download",
        "1",
        "1",
        "--version",
        "1",
        "--dir",
        folder,
        "--skip-existing",
    ])
    .await?;
    assert_eq!(std::fs::read(output.path().join("1-Plan.md"))?, b"Publish the retry");
    assert_eq!(
        cli.stdout(&[
            "issues",
            "artifacts",
            "download",
            "1",
            "1",
            "--version",
            "1",
            "--output",
            "-"
        ])
        .await?,
        b"Describe the retry"
    );
    let image = output.path().join("release.gif");
    std::fs::write(&image, b"GIF89a")?;
    let attached = cli
        .run(&[
            "issues",
            "artifacts",
            "update",
            "1",
            "1",
            "--attach",
            image.to_str().context("media path")?,
            "--if-revision",
            "2",
        ])
        .await?;
    let id = attached["attachments"][0]["id"].as_str().context("media id")?;
    assert_eq!(attached["attachments"][0]["contentType"], "image/gif");
    assert!(attached["attachments"][0].get("content").is_none());
    assert_eq!(
        attached["body"],
        format!("Publish the retry\n\n![release.gif](board-media:{id})")
    );
    assert_eq!(
        cli.stdout(&[
            "issues",
            "artifacts",
            "download",
            "1",
            "1",
            "--media",
            id,
            "--output",
            "-"
        ])
        .await?,
        b"GIF89a"
    );
    let restored = cli
        .run(&["issues", "artifacts", "restore", "1", "1", "1", "--if-revision", "3"])
        .await?;
    assert!(
        restored
            .get("attachments")
            .is_none_or(|a| a.as_array().is_some_and(Vec::is_empty))
    );
    assert!(
        cli.stdout(&[
            "issues",
            "artifacts",
            "download",
            "1",
            "1",
            "--media",
            id,
            "--output",
            "-"
        ])
        .await
        .is_err()
    );
    assert_eq!(
        cli.stdout(&[
            "issues",
            "artifacts",
            "download",
            "1",
            "1",
            "--media",
            id,
            "--version",
            "3",
            "--output",
            "-"
        ])
        .await?,
        b"GIF89a"
    );
    let closed = cli.run(&["issues", "close", "1", "--reason", "completed"]).await?;
    assert_eq!(closed["state"], "ISSUE_STATE_CLOSED");
    let reopened = cli.run(&["issues", "reopen", "1"]).await?;
    assert_eq!(reopened["stateReason"], "reopened");
    assert_eq!(
        cli.run(&["issues", "assignees", "triage", "owner"]).await?["kind"],
        "ISSUE_ASSIGNEE_KIND_PERSON"
    );
    let assigned = cli.run(&["issues", "assign", "1", "owner"]).await?;
    assert_eq!(assigned["status"], "ISSUE_STATUS_TODO");
    let discovered = cli
        .run(&["issues", "discover", "is:open", "--inbox", "assigned"])
        .await?;
    assert_eq!(discovered["issues"][0]["boardId"], cli.board);
    let definition = tempfile::NamedTempFile::new()?;
    std::fs::write(
        definition.path(),
        br#"{"name":"Effort","field":{"number":{},"pinUntyped":true}}"#,
    )?;
    let file = definition.path().to_str().context("definition path")?;
    let effort = format!(r#"{EFFORT_ID}={{"number":3}}"#);
    cli.run(&["issues", "definitions", "save", EFFORT_ID, file]).await?;
    let assigned = cli.run(&["issues", "update", "1", "--tenant-field", &effort]).await?;
    assert_eq!(assigned["tenantFieldNames"][EFFORT_ID], "Effort");
    let hits = cli.run(&["issues", "discover", "--tenant-field", &effort]).await?;
    assert_eq!(hits["issues"][0]["boardId"], cli.board);
    cli.run(&["issues", "definitions", "delete", EFFORT_ID, "--if-revision", "1"])
        .await?;
    let cleared = cli.run(&["issues", "get", "1"]).await?;
    assert!(cleared["tenantFields"].get(EFFORT_ID).is_none());
    std::fs::write(definition.path(), br#"{"name":"Platforms","field":{"multiSelect":{"options":[{"name":"macOS","color":"aaaaaa"},{"name":"Linux","color":"bbbbbb"}]}}}"#)?;
    let platforms = cli.run(&["issues", "definitions", "create", file]).await?;
    let platforms_id = platforms["id"].as_str().context("created definition ID")?;
    assert!(valid_definition_id(platforms_id));
    let options = &platforms["field"]["multiSelect"]["options"];
    let mac = options[0]["id"].as_str().context("macOS option ID")?;
    let linux = options[1]["id"].as_str().context("Linux option ID")?;
    assert!(valid_option_id(mac) && valid_option_id(linux));
    assert_ne!(mac, linux);
    let select = |values: &[&str]| format!("{platforms_id}={}", json!({"multiSelect":{"values":values}}));
    let multi = cli
        .run(&["issues", "update", "1", "--tenant-field", &select(&[mac, linux])])
        .await?;
    assert_eq!(
        multi["tenantSelectedOptions"][platforms_id]["options"][0]["name"],
        "macOS"
    );
    let hits = cli
        .run(&["issues", "discover", "--tenant-field", &select(&[mac])])
        .await?;
    assert_eq!(hits["issues"][0]["boardId"], cli.board);
    let empty = cli
        .run(&["issues", "update", "1", "--clear-tenant-field", platforms_id])
        .await?;
    assert!(empty["tenantFields"].get(platforms_id).is_none());
    cli.run(&[
        "issues",
        "metadata",
        "save",
        "surfaces",
        "Surfaces",
        "single-select",
        "browser",
        "mobile",
    ])
    .await?;
    cli.run(&[
        "issues",
        "update",
        "1",
        "--field",
        r#"Surfaces={"singleSelect":"browser"}"#,
    ])
    .await?;
    cli.run(&[
        "issues",
        "metadata",
        "save",
        "surfaces",
        "Surfaces",
        "--if-revision",
        "1",
        "multi-select",
        "browser",
        "mobile",
    ])
    .await?;
    let migrated = cli.run(&["issues", "get", "1"]).await?;
    assert_eq!(
        migrated["fields"]["Surfaces"]["multiSelect"]["values"],
        serde_json::json!(["browser"])
    );
    cli.run(&[
        "issues",
        "update",
        "1",
        "--field",
        r#"Surfaces={"multiSelect":{"values":["mobile","browser"]}}"#,
    ])
    .await?;
    let found = cli
        .run(&[
            "issues",
            "search",
            "--field",
            r#"Surfaces={"multiSelect":{"values":["mobile"]}}"#,
        ])
        .await?;
    assert_eq!(found["issues"][0]["id"], issue["id"]);
    let saved = cli
        .run(&[
            "views",
            "--dashboard",
            "save",
            "assigned",
            "Assigned bugs",
            "--description",
            "Triage assigned bugs",
            "--icon",
            "★",
            "--inbox",
            "assigned",
            "--query",
            "label:bug",
            "--layout",
            "list",
        ])
        .await?;
    let dashboard = cli.run(&["views", "--dashboard", "list"]).await?;
    assert_eq!(dashboard["views"][0], saved);
    assert_eq!(saved["inbox"], "ISSUE_INBOX_SCOPE_ASSIGNED");
    let duplicate = cli
        .run(&[
            "views",
            "--dashboard",
            "duplicate",
            "assigned",
            "second",
            "--name",
            "Backup",
            "--if-revision",
            saved["revision"].as_str().context("saved view revision")?,
        ])
        .await?;
    assert_eq!(duplicate["name"], "Backup");
    assert_eq!(duplicate["viewId"], "second");
    for key in ["query", "inbox", "description", "icon", "layout"] {
        assert_eq!(duplicate[key], saved[key]);
    }
    let thread = issue["threadId"].as_str().context("CLI issue thread")?;
    let reply = cli.run(&["reply", thread, "Review the retry"]).await?;
    let id = reply["messageId"].as_str().context("CLI reply ID")?;
    let cursor = reply["cursor"].as_str().context("CLI reply cursor")?;
    assert_eq!(cli.run(&["issues", "comments", "get", id]).await?["message"]["id"], id);
    assert_eq!(
        cli.run(&["issues", "comments", "list"]).await?["comments"][0]["message"]["id"],
        id
    );
    assert_eq!(cli.run(&["event", cursor]).await?["cursor"], cursor);
    cli.run(&["issues", "comments", "edit", id, "Reviewed", "--if-revision", "1"])
        .await?;
    cli.run(&["issues", "comments", "delete", id, "--if-revision", "2"])
        .await?;
    cli.run(&["issues", "milestone-labels", "v1"]).await?;
    let review_issue = cli.run(&["issues", "create", "triage", "Review the change"]).await?;
    let review_id = review_issue["id"].as_str().context("expected review issue")?;
    let task = cli.run(&["tasks", "create", "triage", "Review the change"]).await?;
    let task_id = task["taskId"].as_str().context("expected review task")?;
    cli.run(&["tasks", "assign", task_id, "owner"]).await?;
    let linked = cli
        .run(&[
            "issues",
            "link-work",
            review_id,
            task_id,
            "review",
            "--if-revision",
            "1",
            "--closes-issue",
        ])
        .await?;
    assert_eq!(linked["state"], "active");
    assert_eq!(
        cli.run(&["issues", "get", review_id]).await?["status"],
        "ISSUE_STATUS_IN_REVIEW"
    );
    let claimed = cli.run(&["tasks", "claim", task_id]).await?;
    let epoch = claimed["lease"]["epoch"]
        .as_str()
        .context("expected live review lease")?;
    cli.run(&["--grpc", "tasks", "accept-review", task_id, epoch]).await?;
    let work = cli.run(&["issues", "work", review_id]).await?;
    assert_eq!(work["items"][0]["state"], "accepted");
    assert_eq!(
        cli.run(&["issues", "get", review_id]).await?["status"],
        "ISSUE_STATUS_DONE"
    );
    #[cfg(unix)]
    for (program, code, outcome, status) in [
        ("/usr/bin/true", 0, "completed", "ISSUE_STATUS_DONE"),
        ("/usr/bin/false", 1, "failed", "ISSUE_STATUS_BACKLOG"),
    ] {
        let issue = cli.run(&["issues", "create", "triage", "Run verification"]).await?;
        let issue_id = issue["id"].as_str().context("expected execution issue")?;
        let task = cli.run(&["tasks", "create", "triage", "Run verification"]).await?;
        let task_id = task["taskId"].as_str().context("expected execution task")?;
        cli.run(&["tasks", "assign", task_id, "owner"]).await?;
        cli.run(&[
            "issues",
            "link-work",
            issue_id,
            task_id,
            "execution",
            "--if-revision",
            "1",
            "--closes-issue",
        ])
        .await?;
        let output = Command::new(&cli.path)
            .env("BOARD_ID", &cli.board)
            .env("BOARD_ENDPOINT", &cli.endpoint)
            .env("BOARD_TOKEN", &cli.owner)
            .args(["tasks", "run", task_id, "--", program])
            .output()
            .await?;
        assert_eq!(output.status.code(), Some(code));
        assert_eq!(
            cli.run(&["issues", "work", issue_id]).await?["items"][0]["state"],
            outcome
        );
        assert_eq!(cli.run(&["issues", "get", issue_id]).await?["status"], status);
    }
    let source = cli.run(&["issues", "create", "triage", "Clone from CLI"]).await?;
    let id = source["id"].as_str().context("expected source ID")?;
    let mut prepared = cli.run(&["issues", "prepare-clone", id, &cli.board]).await?;
    prepared["draft"]["title"] = "Edited CLI clone".into();
    let file = tempfile::NamedTempFile::new()?;
    std::fs::write(file.path(), serde_json::to_vec(&prepared)?)?;
    let args = [
        "--idempotency-key",
        "clone-cli",
        "issues",
        "clone",
        file.path().to_str().context("clone file path")?,
    ];
    let copy = cli.run(&args).await?;
    assert_eq!(copy["title"], "Edited CLI clone");
    assert_ne!(copy["id"], source["id"]);
    assert_eq!(cli.run(&args).await?, copy);
    let starter = cli.run(&["issues", "definitions", "initialize"]).await?;
    let entries = starter["entries"]
        .as_array()
        .context("initialized tenant definitions")?;
    assert!(entries.iter().any(|d| d["id"] == BUG_ID && d["name"] == "Bug"));
    assert!(entries.iter().all(|d| d["id"] != EFFORT_ID));
    assert_eq!(cli.run(&["issues", "definitions", "initialize"]).await?, starter);
    server.abort();
    Ok(())
}
